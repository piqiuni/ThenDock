use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

use thendock_core::{CoreError, CoreResult, RecordingState};
use thendock_privacy::{
    EncryptedRecordingConsentStore, RecordingConsentState as StoredConsentState,
    RecordingController,
};
use thendock_ui::{
    platform_hotkey_registrar, GlobalHotkeyRegistrar, RecordingConsentState, TrayControl,
};
use tokio::sync::watch;

pub(crate) const DEFAULT_TIMED_PAUSE: Duration = Duration::from_secs(15 * 60);

pub(crate) const MENU_OPEN: u16 = 100;
pub(crate) const MENU_PAUSE: u16 = 101;
pub(crate) const MENU_PAUSE_TIMED: u16 = 102;
pub(crate) const MENU_RESUME: u16 = 103;
pub(crate) const MENU_EXIT: u16 = 104;

pub(crate) struct RecordingTrayControl {
    recording: Arc<RecordingController>,
    consent_store: Arc<EncryptedRecordingConsentStore>,
}

impl RecordingTrayControl {
    pub(crate) fn new(
        recording: Arc<RecordingController>,
        consent_store: Arc<EncryptedRecordingConsentStore>,
    ) -> Self {
        Self {
            recording,
            consent_store,
        }
    }

    pub(crate) fn recording_state(&self) -> CoreResult<RecordingState> {
        self.recording.state()
    }
}

impl TrayControl for RecordingTrayControl {
    fn paused(&self) -> CoreResult<bool> {
        Ok(self.recording.state()? == RecordingState::Paused)
    }

    fn set_paused(&self, paused: bool) -> CoreResult<()> {
        if paused {
            self.recording.pause_manual()?;
        } else if self.recording.state()? == RecordingState::Paused {
            if !self.consent_store.status().allows_capture() {
                let _ = self.recording.revoke_capture_consent();
                return Err(CoreError::PermissionDenied(
                    "recording_consent_required".into(),
                ));
            }
            self.recording.resume_manual()?;
        }
        Ok(())
    }

    fn pause_for(&self, duration: Duration) -> CoreResult<()> {
        if !self.consent_store.status().allows_capture() {
            return Err(CoreError::PermissionDenied(
                "recording_consent_required".into(),
            ));
        }
        let duration = chrono::Duration::from_std(duration)
            .map_err(|_| CoreError::InvalidInput("pause_duration_out_of_range".into()))?;
        self.recording.pause_for(duration)?;
        Ok(())
    }

    fn consent(&self) -> CoreResult<RecordingConsentState> {
        Ok(ui_consent(self.consent_store.status()))
    }

    fn grant_consent(&self) -> CoreResult<RecordingConsentState> {
        self.consent_store.save(StoredConsentState::Granted)?;
        self.recording.grant_capture_consent()?;
        self.consent()
    }

    fn decline_consent(&self) -> CoreResult<RecordingConsentState> {
        self.recording.revoke_capture_consent()?;
        self.consent_store.save(StoredConsentState::Denied)?;
        self.consent()
    }
}

pub(crate) fn ui_consent(state: StoredConsentState) -> RecordingConsentState {
    match state {
        StoredConsentState::Undecided => RecordingConsentState::Undecided,
        StoredConsentState::Granted => RecordingConsentState::Granted,
        StoredConsentState::Denied => RecordingConsentState::Denied,
        StoredConsentState::Unknown => RecordingConsentState::Unknown,
    }
}

pub(crate) trait TrayHostActions: Send + Sync {
    fn open_ui(&self) -> CoreResult<()>;
    fn request_exit(&self) -> CoreResult<()>;
}

pub(crate) trait TraySession: Send {
    fn request_exit(&self);
    fn join(self: Box<Self>) -> Result<(), String>;
}

pub(crate) trait TrayDriver: Send + Sync {
    fn make_host(
        &self,
        ui_entry: Arc<dyn TrayUiEntry>,
        shutdown: watch::Sender<bool>,
    ) -> Arc<dyn TrayHostActions>;
    fn spawn(
        &self,
        controller: Arc<NativeTrayController>,
        shutdown: watch::Sender<bool>,
    ) -> Result<Box<dyn TraySession>, String>;

    fn hotkey_registrar(&self) -> Option<Arc<dyn GlobalHotkeyRegistrar>> {
        None
    }
}

pub(crate) trait TrayUiEntry: Send + Sync {
    fn open(&self) -> CoreResult<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeTrayCommand {
    Open,
    Pause,
    PauseFor(Duration),
    Resume,
    Exit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeTrayStatus {
    pub running: bool,
    pub state: RecordingState,
    pub paused: bool,
    pub consent: RecordingConsentState,
}

impl NativeTrayStatus {
    pub(crate) fn summary(&self) -> &'static str {
        if !self.running {
            return "ThenDock - Stopped";
        }
        match self.consent {
            RecordingConsentState::Granted if self.paused => "ThenDock - Paused",
            RecordingConsentState::Granted => match self.state {
                RecordingState::Active => "ThenDock - Recording",
                RecordingState::Locked => "ThenDock - Locked",
                RecordingState::Idle => "ThenDock - Idle",
                RecordingState::Paused => "ThenDock - Paused",
            },
            RecordingConsentState::Denied => "ThenDock - Recording denied",
            RecordingConsentState::Unknown => "ThenDock - Consent unknown",
            RecordingConsentState::Undecided => "ThenDock - Consent required",
        }
    }

    fn can_pause(&self) -> bool {
        self.running
            && self.consent == RecordingConsentState::Granted
            && self.state == RecordingState::Active
    }

    fn can_resume(&self) -> bool {
        self.running && self.consent == RecordingConsentState::Granted && self.paused
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NativeTrayMenuItem {
    Separator,
    Status(String),
    Action {
        id: u16,
        label: &'static str,
        enabled: bool,
    },
}

pub(crate) fn native_tray_menu(status: &NativeTrayStatus) -> Vec<NativeTrayMenuItem> {
    vec![
        NativeTrayMenuItem::Status(status.summary().to_owned()),
        NativeTrayMenuItem::Separator,
        NativeTrayMenuItem::Action {
            id: MENU_OPEN,
            label: "Open ThenDock",
            enabled: status.running,
        },
        NativeTrayMenuItem::Separator,
        NativeTrayMenuItem::Action {
            id: MENU_PAUSE,
            label: "Pause recording",
            enabled: status.can_pause(),
        },
        NativeTrayMenuItem::Action {
            id: MENU_PAUSE_TIMED,
            label: "Pause for 15 minutes",
            enabled: status.can_pause(),
        },
        NativeTrayMenuItem::Action {
            id: MENU_RESUME,
            label: "Resume recording",
            enabled: status.can_resume(),
        },
        NativeTrayMenuItem::Separator,
        NativeTrayMenuItem::Action {
            id: MENU_EXIT,
            label: "Exit ThenDock",
            enabled: status.running,
        },
    ]
}

pub(crate) struct NativeTrayController {
    control: Arc<RecordingTrayControl>,
    host: Arc<dyn TrayHostActions>,
    timed_pause: Duration,
    running: AtomicBool,
}

impl NativeTrayController {
    pub(crate) fn new(
        control: Arc<RecordingTrayControl>,
        host: Arc<dyn TrayHostActions>,
        timed_pause: Duration,
    ) -> Self {
        if timed_pause.is_zero() {
            panic!("native tray timed pause must be positive");
        }
        Self {
            control,
            host,
            timed_pause,
            running: AtomicBool::new(true),
        }
    }

    pub(crate) fn status(&self) -> NativeTrayStatus {
        let state = self
            .control
            .recording_state()
            .unwrap_or(RecordingState::Paused);
        NativeTrayStatus {
            running: self.running.load(Ordering::SeqCst),
            state,
            paused: state == RecordingState::Paused,
            consent: self
                .control
                .consent()
                .unwrap_or(RecordingConsentState::Unknown),
        }
    }

    pub(crate) fn execute(&self, command: NativeTrayCommand) -> CoreResult<NativeTrayStatus> {
        if !self.running.load(Ordering::SeqCst) {
            return Err(CoreError::Unavailable("native_tray_stopped".into()));
        }
        match command {
            NativeTrayCommand::Open => self.host.open_ui()?,
            NativeTrayCommand::Pause => self.control.set_paused(true)?,
            NativeTrayCommand::PauseFor(duration) => {
                if self.control.consent()? != RecordingConsentState::Granted {
                    return Err(CoreError::PermissionDenied(
                        "recording_consent_required".into(),
                    ));
                }
                self.control.pause_for(duration)?;
            }
            NativeTrayCommand::Resume => self.control.set_paused(false)?,
            NativeTrayCommand::Exit => {
                if self
                    .running
                    .compare_exchange(true, false, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                    && self.host.request_exit().is_err()
                {
                    self.running.store(true, Ordering::SeqCst);
                }
                if self.running.load(Ordering::SeqCst) {
                    return Err(CoreError::Unavailable("native_tray_exit_failed".into()));
                }
            }
        }
        Ok(self.status())
    }

    pub(crate) fn timed_pause(&self) -> Duration {
        self.timed_pause
    }
}

pub(crate) fn native_tray_command(id: u16, timed_pause: Duration) -> Option<NativeTrayCommand> {
    match id {
        MENU_OPEN => Some(NativeTrayCommand::Open),
        MENU_PAUSE => Some(NativeTrayCommand::Pause),
        MENU_PAUSE_TIMED => Some(NativeTrayCommand::PauseFor(timed_pause)),
        MENU_RESUME => Some(NativeTrayCommand::Resume),
        MENU_EXIT => Some(NativeTrayCommand::Exit),
        _ => None,
    }
}

pub(crate) struct NativeTrayDriver;

impl TrayDriver for NativeTrayDriver {
    fn make_host(
        &self,
        ui_entry: Arc<dyn TrayUiEntry>,
        shutdown: watch::Sender<bool>,
    ) -> Arc<dyn TrayHostActions> {
        Arc::new(platform::NativeTrayHost::new(ui_entry, shutdown))
    }

    fn spawn(
        &self,
        controller: Arc<NativeTrayController>,
        shutdown: watch::Sender<bool>,
    ) -> Result<Box<dyn TraySession>, String> {
        Ok(Box::new(platform::NativeTrayHandle::spawn(
            controller, shutdown,
        )?))
    }

    fn hotkey_registrar(&self) -> Option<Arc<dyn GlobalHotkeyRegistrar>> {
        Some(platform_hotkey_registrar())
    }
}

pub(crate) use platform::TrayInstanceGuard;

#[cfg(not(windows))]
mod platform;
#[cfg(windows)]
mod platform;

#[cfg(test)]
mod tests {
    use std::sync::{atomic::AtomicUsize, Barrier, Mutex};

    use chrono::{Duration as ChronoDuration, TimeZone, Utc};
    use tempfile::TempDir;
    use thendock_core::Clock;

    use super::*;

    struct FakeClock {
        now: Mutex<chrono::DateTime<Utc>>,
    }

    impl FakeClock {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                now: Mutex::new(
                    Utc.with_ymd_and_hms(2026, 12, 21, 0, 0, 0)
                        .single()
                        .expect("valid synthetic timestamp"),
                ),
            })
        }

        fn advance(&self, by: ChronoDuration) {
            *self.now.lock().expect("clock lock") += by;
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> thendock_core::Timestamp {
            *self.now.lock().expect("clock lock")
        }
    }

    #[derive(Default)]
    struct FakeHost {
        opens: AtomicUsize,
        exits: AtomicUsize,
    }

    impl TrayHostActions for FakeHost {
        fn open_ui(&self) -> CoreResult<()> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn request_exit(&self) -> CoreResult<()> {
            self.exits.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct Fixture {
        _temp: TempDir,
        clock: Arc<FakeClock>,
        control: Arc<RecordingTrayControl>,
    }

    fn fixture() -> Fixture {
        let temp = TempDir::new().expect("temp dir");
        let provider = Arc::new(
            thendock_privacy::PassphraseKeyProvider::create_with_config(
                "synthetic-tray-key",
                thendock_privacy::PassphraseConfig::fast_for_tests(),
            )
            .expect("create synthetic key"),
        );
        provider.unlock("synthetic-tray-key").expect("unlock key");
        let consent = Arc::new(EncryptedRecordingConsentStore::new(
            temp.path().join("policy"),
            provider,
        ));
        let clock = FakeClock::new();
        let recording = Arc::new(RecordingController::with_clock_and_capture_consent(
            clock.clone(),
            false,
        ));
        let control = Arc::new(RecordingTrayControl::new(recording, consent));
        Fixture {
            _temp: temp,
            clock,
            control,
        }
    }

    fn controller(fixture: &Fixture, host: Arc<FakeHost>) -> NativeTrayController {
        NativeTrayController::new(fixture.control.clone(), host, DEFAULT_TIMED_PAUSE)
    }

    fn action_enabled(status: &NativeTrayStatus, id: u16) -> bool {
        native_tray_menu(status)
            .into_iter()
            .find_map(|item| match item {
                NativeTrayMenuItem::Action {
                    id: item_id,
                    enabled,
                    ..
                } if item_id == id => Some(enabled),
                _ => None,
            })
            .expect("menu action")
    }

    #[test]
    fn pause_for_requires_persistent_consent_and_times_out_through_same_controller() {
        let fixture = fixture();
        let host = Arc::new(FakeHost::default());
        let controller = controller(&fixture, host.clone());
        assert!(matches!(
            controller.execute(NativeTrayCommand::Resume),
            Err(CoreError::PermissionDenied(_))
        ));
        assert!(matches!(
            controller.execute(NativeTrayCommand::PauseFor(DEFAULT_TIMED_PAUSE)),
            Err(CoreError::PermissionDenied(_))
        ));
        assert_eq!(
            controller.status().consent,
            RecordingConsentState::Undecided
        );
        assert!(!action_enabled(&controller.status(), MENU_PAUSE));
        assert!(!action_enabled(&controller.status(), MENU_PAUSE_TIMED));
        assert!(!action_enabled(&controller.status(), MENU_RESUME));

        fixture
            .control
            .grant_consent()
            .expect("explicit recording consent");
        assert!(!controller.status().paused);
        assert!(action_enabled(&controller.status(), MENU_PAUSE));
        assert!(action_enabled(&controller.status(), MENU_PAUSE_TIMED));
        assert!(!action_enabled(&controller.status(), MENU_RESUME));

        let timed = controller
            .execute(NativeTrayCommand::PauseFor(DEFAULT_TIMED_PAUSE))
            .expect("timed pause");
        assert!(timed.paused);
        assert!(action_enabled(&timed, MENU_RESUME));
        assert!(!action_enabled(&timed, MENU_PAUSE));
        fixture.clock.advance(
            ChronoDuration::from_std(DEFAULT_TIMED_PAUSE).expect("pause duration")
                + ChronoDuration::seconds(1),
        );
        let resumed = controller.status();
        assert!(
            !resumed.paused,
            "the recorder must resume after the timed pause expires"
        );
        assert_eq!(host.opens.load(Ordering::SeqCst), 0);

        controller
            .execute(NativeTrayCommand::Pause)
            .expect("manual pause");
        assert!(controller.status().paused);
        controller
            .execute(NativeTrayCommand::Resume)
            .expect("manual resume");
        assert!(!controller.status().paused);

        fixture
            .control
            .recording
            .mark_locked()
            .expect("locked recording state");
        let locked = controller.status();
        assert_eq!(locked.state, RecordingState::Locked);
        assert_eq!(locked.summary(), "ThenDock - Locked");
        assert!(!action_enabled(&locked, MENU_PAUSE));
        assert!(!action_enabled(&locked, MENU_PAUSE_TIMED));
        assert!(!action_enabled(&locked, MENU_RESUME));
    }

    #[test]
    fn repeated_open_does_not_change_recording_and_concurrent_exit_runs_once() {
        let fixture = fixture();
        let host = Arc::new(FakeHost::default());
        let controller = Arc::new(controller(&fixture, host.clone()));
        assert!(fixture.control.paused().expect("initial recording state"));
        controller
            .execute(NativeTrayCommand::Open)
            .expect("first open");
        controller
            .execute(NativeTrayCommand::Open)
            .expect("second open");
        assert_eq!(host.opens.load(Ordering::SeqCst), 2);
        assert!(fixture
            .control
            .paused()
            .expect("recording state after open"));

        let workers = 8;
        let barrier = Arc::new(Barrier::new(workers));
        let mut joins = Vec::new();
        for _ in 0..workers {
            let controller = controller.clone();
            let barrier = barrier.clone();
            joins.push(std::thread::spawn(move || {
                barrier.wait();
                controller.execute(NativeTrayCommand::Exit)
            }));
        }
        for join in joins {
            let _ = join.join().expect("exit worker");
        }
        assert_eq!(host.exits.load(Ordering::SeqCst), 1);
        assert!(!controller.status().running);
        assert!(!action_enabled(&controller.status(), MENU_OPEN));
    }

    #[cfg(windows)]
    #[test]
    fn native_tray_instance_guard_allows_one_host_per_data_directory() {
        let temp = TempDir::new().expect("temp dir");
        let first = TrayInstanceGuard::acquire(temp.path()).expect("first tray host");
        let second = TrayInstanceGuard::acquire(temp.path()).expect_err("second tray host");
        assert!(second.to_string().contains("already_running"), "{second}");
        drop(first);
        let restarted = TrayInstanceGuard::acquire(temp.path()).expect("tray after clean exit");
        drop(restarted);
    }
}
