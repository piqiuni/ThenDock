use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use thendock_core::{Clock, RecordingState};

use crate::{
    ActivityEngine, ActivityError, ActivityEvent, ActivityProvider, ActivityResult, ActivitySink,
    CollectorConfig, ProviderEvent, ProviderEventSender, RunMarkerStore,
};

#[allow(clippy::large_enum_variant)]
enum CollectorCommand {
    Stop,
    SetPaused {
        paused: bool,
        completion: Sender<ActivityResult<()>>,
    },
    ProviderEvent(ProviderEvent),
}

/// Owns the collector worker thread and exposes synchronous control commands.
pub struct ActivityCollector {
    commands: Sender<CollectorCommand>,
    worker: Option<JoinHandle<ActivityResult<()>>>,
}

impl ActivityCollector {
    pub fn start<P>(
        config: CollectorConfig,
        device_id: impl Into<String>,
        clock: Arc<dyn Clock>,
        sink: Arc<dyn ActivitySink>,
        markers: Arc<dyn RunMarkerStore>,
        provider: P,
    ) -> ActivityResult<Self>
    where
        P: ActivityProvider + 'static,
    {
        config.validate()?;
        let engine = ActivityEngine::new(config.activity.clone(), device_id, clock, sink, markers)?;
        let (command_tx, command_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let event_sender = {
            let command_tx = command_tx.clone();
            ProviderEventSender::new(move |event| {
                command_tx
                    .send(CollectorCommand::ProviderEvent(event))
                    .is_ok()
            })
        };
        let poll_interval = config.poll_interval();
        let worker = thread::Builder::new()
            .name("thendock-activity".to_owned())
            .spawn(move || {
                run_worker(
                    engine,
                    provider,
                    command_rx,
                    event_sender,
                    ready_tx,
                    poll_interval,
                )
            })
            .map_err(|error| ActivityError::provider(error.to_string()))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                commands: command_tx,
                worker: Some(worker),
            }),
            Ok(Err(error)) => {
                let _ = worker.join();
                Err(error)
            }
            Err(error) => {
                let _ = worker.join();
                Err(ActivityError::Worker(error.to_string()))
            }
        }
    }

    pub fn set_paused(&self, paused: bool) -> ActivityResult<()> {
        let (completion_tx, completion_rx) = mpsc::channel();
        self.commands
            .send(CollectorCommand::SetPaused {
                paused,
                completion: completion_tx,
            })
            .map_err(|_| ActivityError::CollectorClosed)?;
        completion_rx
            .recv()
            .map_err(|_| ActivityError::CollectorClosed)?
    }

    pub fn stop(mut self) -> ActivityResult<()> {
        self.stop_inner()
    }

    fn stop_inner(&mut self) -> ActivityResult<()> {
        let Some(worker) = self.worker.take() else {
            return Ok(());
        };
        let _ = self.commands.send(CollectorCommand::Stop);
        match worker.join() {
            Ok(result) => result,
            Err(_) => Err(ActivityError::Worker(
                "collector worker panicked".to_owned(),
            )),
        }
    }
}

impl Drop for ActivityCollector {
    fn drop(&mut self) {
        let _ = self.stop_inner();
    }
}

fn run_worker<P>(
    mut engine: ActivityEngine,
    mut provider: P,
    commands: mpsc::Receiver<CollectorCommand>,
    events: ProviderEventSender,
    ready: Sender<ActivityResult<()>>,
    poll_interval: std::time::Duration,
) -> ActivityResult<()>
where
    P: ActivityProvider,
{
    let setup_result = (|| -> ActivityResult<()> {
        let start_at = engine.clock.now();
        engine.start(start_at)?;
        provider.start(events)?;
        Ok(())
    })();
    if let Err(error) = setup_result {
        let now = engine.clock.now();
        let _ = provider.stop();
        let _ = engine.stop(now);
        let _ = ready.send(Err(error));
        return Ok(());
    }
    if ready.send(Ok(())).is_err() {
        let now = engine.clock.now();
        let _ = provider.stop();
        let _ = engine.stop(now);
        return Ok(());
    }
    let run_result = run_loop(&mut engine, &mut provider, &commands, poll_interval);
    let now = engine.clock.now();
    let provider_stop = provider.stop();
    let engine_stop = engine.stop(now);
    run_result?;
    provider_stop?;
    engine_stop?;
    Ok(())
}

fn run_loop<P>(
    engine: &mut ActivityEngine,
    provider: &mut P,
    commands: &mpsc::Receiver<CollectorCommand>,
    poll_interval: std::time::Duration,
) -> ActivityResult<()>
where
    P: ActivityProvider,
{
    loop {
        match commands.recv_timeout(poll_interval) {
            Ok(CollectorCommand::Stop) => return Ok(()),
            Ok(CollectorCommand::SetPaused { paused, completion }) => {
                let result = engine.set_paused(engine.clock.now(), paused);
                let _ = completion.send(result);
            }
            Ok(CollectorCommand::ProviderEvent(event)) => {
                handle_provider_event(engine, event)?;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }

        let now = engine.clock.now();
        if engine.state() != RecordingState::Paused {
            let sample = provider.poll(now)?;
            if let Some(last_input_at) = sample.last_input_at {
                engine.handle_event(now, ActivityEvent::InputActivity { last_input_at })?;
            }
            if let Some(locked) = sample.locked {
                engine.handle_event(now, ActivityEvent::LockChanged(locked))?;
            }
            engine.handle_event(now, ActivityEvent::ForegroundChanged(sample.foreground))?;
        }

        let workspace = if engine.snapshot_due(now) && engine.state() == RecordingState::Active {
            provider.capture_workspace(now)?
        } else {
            None
        };
        engine.observe_tick(now, workspace)?;
    }
}

fn handle_provider_event(engine: &mut ActivityEngine, event: ProviderEvent) -> ActivityResult<()> {
    match event {
        ProviderEvent::ForegroundChanged(window) => engine.handle_event(
            engine.clock.now(),
            ActivityEvent::ForegroundChanged(Some(window)),
        ),
        ProviderEvent::ForegroundInvalidated => Ok(()),
    }
}
