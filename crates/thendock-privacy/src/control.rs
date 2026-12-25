use std::collections::BTreeMap;
use std::sync::{mpsc, Arc, Mutex};

use chrono::Duration;
use serde::{Deserialize, Serialize};
use thendock_core::{Clock, CoreError, CoreResult, RecordingState, SystemClock, Timestamp};

pub type SubscriptionId = u64;
type Callback = Arc<dyn Fn(&RecordingStatus) + Send + Sync + 'static>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseMode {
    None,
    Manual,
    Timed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingStatus {
    pub state: RecordingState,
    pub pause_mode: PauseMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_until: Option<Timestamp>,
}

impl RecordingStatus {
    fn new(state: RecordingState, pause_mode: PauseMode, pause_until: Option<Timestamp>) -> Self {
        Self {
            state,
            pause_mode,
            pause_until,
        }
    }
}

struct Inner {
    status: RecordingStatus,
    capture_consent_granted: bool,
    next_subscription: SubscriptionId,
    callbacks: BTreeMap<SubscriptionId, Callback>,
}

pub struct RecordingController {
    clock: Arc<dyn Clock>,
    inner: Mutex<Inner>,
}

impl RecordingController {
    pub fn new() -> Self {
        Self::with_clock(Arc::new(SystemClock))
    }

    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self::with_initial_state(clock, RecordingState::Active)
    }

    pub fn with_initial_state(clock: Arc<dyn Clock>, state: RecordingState) -> Self {
        Self::with_capture_consent(clock, state, true)
    }

    /// Production constructor for an unrecorded or refused privacy decision.
    /// The controller starts paused and rejects every resume, including timed
    /// pause expiry, until `grant_capture_consent` is called explicitly.
    pub fn with_clock_and_capture_consent(
        clock: Arc<dyn Clock>,
        capture_consent_granted: bool,
    ) -> Self {
        let state = if capture_consent_granted {
            RecordingState::Active
        } else {
            RecordingState::Paused
        };
        Self::with_capture_consent(clock, state, capture_consent_granted)
    }

    fn with_capture_consent(
        clock: Arc<dyn Clock>,
        state: RecordingState,
        capture_consent_granted: bool,
    ) -> Self {
        let pause_mode = if state == RecordingState::Paused {
            PauseMode::Manual
        } else {
            PauseMode::None
        };
        Self {
            clock,
            inner: Mutex::new(Inner {
                status: RecordingStatus::new(state, pause_mode, None),
                capture_consent_granted,
                next_subscription: 1,
                callbacks: BTreeMap::new(),
            }),
        }
    }

    fn inner_guard(&self) -> CoreResult<std::sync::MutexGuard<'_, Inner>> {
        self.inner
            .lock()
            .map_err(|_| CoreError::Unavailable("recording_state_unavailable".into()))
    }

    fn notify(callbacks: Vec<Callback>, status: &RecordingStatus) {
        for callback in callbacks {
            callback(status);
        }
    }

    fn refresh_due(&self) -> CoreResult<RecordingStatus> {
        let now = self.clock.now();
        let (status, callbacks) = {
            let mut inner = self.inner_guard()?;
            let expired = inner.status.pause_mode == PauseMode::Timed
                && inner.status.pause_until.is_some_and(|until| until <= now);
            if expired {
                inner.status = if inner.capture_consent_granted {
                    RecordingStatus::new(RecordingState::Active, PauseMode::None, None)
                } else {
                    RecordingStatus::new(RecordingState::Paused, PauseMode::Manual, None)
                };
                let status = inner.status.clone();
                let callbacks: Vec<Callback> = inner.callbacks.values().cloned().collect();
                (status, Some(callbacks))
            } else {
                (inner.status.clone(), None)
            }
        };
        if let Some(callbacks) = callbacks {
            Self::notify(callbacks, &status);
        }
        Ok(status)
    }

    pub fn status(&self) -> CoreResult<RecordingStatus> {
        self.refresh_due()
    }

    pub fn state(&self) -> CoreResult<RecordingState> {
        Ok(self.status()?.state)
    }

    pub fn can_capture(&self) -> CoreResult<bool> {
        Ok(self.status()?.state == RecordingState::Active)
    }

    pub fn capture_consent_granted(&self) -> CoreResult<bool> {
        Ok(self.inner_guard()?.capture_consent_granted)
    }

    pub fn ensure_capture_allowed(&self) -> CoreResult<()> {
        if self.can_capture()? {
            Ok(())
        } else {
            Err(CoreError::PermissionDenied("recording_not_active".into()))
        }
    }

    pub fn poll(&self) -> CoreResult<RecordingStatus> {
        self.refresh_due()
    }

    fn transition(&self, next: RecordingStatus) -> CoreResult<RecordingStatus> {
        self.refresh_due()?;
        let (changed, callbacks) = {
            let mut inner = self.inner_guard()?;
            if inner.status == next {
                return Ok(inner.status.clone());
            }
            inner.status = next;
            let status = inner.status.clone();
            let callbacks: Vec<Callback> = inner.callbacks.values().cloned().collect();
            (status, callbacks)
        };
        Self::notify(callbacks, &changed);
        Ok(changed)
    }

    pub fn pause_manual(&self) -> CoreResult<RecordingStatus> {
        self.transition(RecordingStatus::new(
            RecordingState::Paused,
            PauseMode::Manual,
            None,
        ))
    }

    pub fn pause_for(&self, duration: Duration) -> CoreResult<RecordingStatus> {
        if duration <= Duration::zero() {
            return Err(CoreError::InvalidInput(
                "pause_duration_must_be_positive".into(),
            ));
        }
        let until = self
            .clock
            .now()
            .checked_add_signed(duration)
            .ok_or_else(|| CoreError::InvalidInput("pause_duration_overflow".into()))?;
        self.transition(RecordingStatus::new(
            RecordingState::Paused,
            PauseMode::Timed,
            Some(until),
        ))
    }

    pub fn resume_manual(&self) -> CoreResult<RecordingStatus> {
        self.refresh_due()?;
        let (changed, callbacks) = {
            let mut inner = self.inner_guard()?;
            if !inner.capture_consent_granted {
                return Err(CoreError::PermissionDenied(
                    "recording_consent_required".into(),
                ));
            }
            let next = RecordingStatus::new(RecordingState::Active, PauseMode::None, None);
            if inner.status == next {
                return Ok(inner.status.clone());
            }
            inner.status = next;
            let status = inner.status.clone();
            let callbacks: Vec<Callback> = inner.callbacks.values().cloned().collect();
            (status, callbacks)
        };
        Self::notify(callbacks, &changed);
        Ok(changed)
    }

    pub fn resume(&self) -> CoreResult<RecordingStatus> {
        self.resume_manual()
    }

    pub fn grant_capture_consent(&self) -> CoreResult<RecordingStatus> {
        self.refresh_due()?;
        let (changed, callbacks) = {
            let mut inner = self.inner_guard()?;
            if inner.capture_consent_granted {
                return Ok(inner.status.clone());
            }
            inner.capture_consent_granted = true;
            if inner.status.state != RecordingState::Paused {
                return Ok(inner.status.clone());
            }
            let next = RecordingStatus::new(RecordingState::Active, PauseMode::None, None);
            if inner.status == next {
                return Ok(inner.status.clone());
            }
            inner.status = next;
            let status = inner.status.clone();
            let callbacks: Vec<Callback> = inner.callbacks.values().cloned().collect();
            (status, callbacks)
        };
        Self::notify(callbacks, &changed);
        Ok(changed)
    }

    pub fn revoke_capture_consent(&self) -> CoreResult<RecordingStatus> {
        self.refresh_due()?;
        let (changed, callbacks) = {
            let mut inner = self.inner_guard()?;
            inner.capture_consent_granted = false;
            let next = RecordingStatus::new(RecordingState::Paused, PauseMode::Manual, None);
            if inner.status == next {
                return Ok(inner.status.clone());
            }
            inner.status = next;
            let status = inner.status.clone();
            let callbacks: Vec<Callback> = inner.callbacks.values().cloned().collect();
            (status, callbacks)
        };
        Self::notify(callbacks, &changed);
        Ok(changed)
    }

    pub fn mark_locked(&self) -> CoreResult<RecordingStatus> {
        self.transition(RecordingStatus::new(
            RecordingState::Locked,
            PauseMode::None,
            None,
        ))
    }

    pub fn mark_idle(&self) -> CoreResult<RecordingStatus> {
        self.transition(RecordingStatus::new(
            RecordingState::Idle,
            PauseMode::None,
            None,
        ))
    }

    pub fn subscribe<F>(&self, callback: F) -> CoreResult<SubscriptionId>
    where
        F: Fn(&RecordingStatus) + Send + Sync + 'static,
    {
        let mut inner = self.inner_guard()?;
        let id = inner.next_subscription;
        inner.next_subscription += 1;
        inner.callbacks.insert(id, Arc::new(callback));
        Ok(id)
    }

    pub fn subscribe_channel(
        &self,
    ) -> CoreResult<(SubscriptionId, mpsc::Receiver<RecordingStatus>)> {
        let (sender, receiver) = mpsc::channel();
        let id = self.subscribe(move |status| {
            let _ = sender.send(status.clone());
        })?;
        Ok((id, receiver))
    }

    pub fn unsubscribe(&self, id: SubscriptionId) -> CoreResult<bool> {
        Ok(self.inner_guard()?.callbacks.remove(&id).is_some())
    }
}

impl Default for RecordingController {
    fn default() -> Self {
        Self::new()
    }
}
