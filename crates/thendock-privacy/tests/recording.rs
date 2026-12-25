use std::sync::{Arc, Mutex};

use chrono::{Duration, TimeZone, Utc};
use thendock_core::{Clock, RecordingState, Timestamp};
use thendock_privacy::{PauseMode, RecordingController};

struct FakeClock {
    now: Mutex<Timestamp>,
}

impl FakeClock {
    fn new() -> Self {
        Self {
            now: Mutex::new(Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).unwrap()),
        }
    }

    fn advance(&self, duration: Duration) {
        let mut now = self.now.lock().unwrap();
        *now += duration;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        *self.now.lock().unwrap()
    }
}

#[test]
fn manual_pause_and_resume_drive_real_status_and_callbacks() {
    let clock = Arc::new(FakeClock::new());
    let controller = RecordingController::with_clock(Arc::clone(&clock) as Arc<dyn Clock>);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    let subscription = controller
        .subscribe(move |status| seen_clone.lock().unwrap().push(status.state))
        .unwrap();
    assert!(controller.can_capture().unwrap());
    let paused = controller.pause_manual().unwrap();
    assert_eq!(paused.state, RecordingState::Paused);
    assert_eq!(paused.pause_mode, PauseMode::Manual);
    assert!(!controller.can_capture().unwrap());
    assert!(controller.ensure_capture_allowed().is_err());
    controller.resume_manual().unwrap();
    assert!(controller.can_capture().unwrap());
    assert_eq!(
        *seen.lock().unwrap(),
        vec![RecordingState::Paused, RecordingState::Active]
    );
    assert!(controller.unsubscribe(subscription).unwrap());
    controller.pause_manual().unwrap();
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[test]
fn timed_pause_auto_resumes_at_expiry_using_injected_clock() {
    let clock = Arc::new(FakeClock::new());
    let controller = RecordingController::with_clock(Arc::clone(&clock) as Arc<dyn Clock>);
    let (_subscription, receiver) = controller.subscribe_channel().unwrap();
    let paused = controller.pause_for(Duration::minutes(10)).unwrap();
    assert_eq!(paused.state, RecordingState::Paused);
    assert_eq!(paused.pause_mode, PauseMode::Timed);
    assert!(paused.pause_until.is_some());
    clock.advance(Duration::minutes(9));
    assert_eq!(controller.status().unwrap().state, RecordingState::Paused);
    clock.advance(Duration::minutes(2));
    let resumed = controller.status().unwrap();
    assert_eq!(resumed.state, RecordingState::Active);
    assert_eq!(resumed.pause_mode, PauseMode::None);
    assert!(resumed.pause_until.is_none());
    let states: Vec<RecordingState> = receiver.try_iter().map(|status| status.state).collect();
    assert_eq!(states, vec![RecordingState::Paused, RecordingState::Active]);
}

#[test]
fn invalid_timers_and_blocked_system_states_cannot_capture() {
    let clock = Arc::new(FakeClock::new());
    let controller = RecordingController::with_clock(Arc::clone(&clock) as Arc<dyn Clock>);
    assert!(controller.pause_for(Duration::zero()).is_err());
    controller.mark_locked().unwrap();
    assert_eq!(controller.state().unwrap(), RecordingState::Locked);
    assert!(!controller.can_capture().unwrap());
    controller.mark_idle().unwrap();
    assert_eq!(controller.state().unwrap(), RecordingState::Idle);
    assert!(!controller.can_capture().unwrap());
    controller.resume().unwrap();
    assert!(controller.can_capture().unwrap());
}

#[test]
fn manual_resume_ends_a_timed_pause_early() {
    let clock = Arc::new(FakeClock::new());
    let controller = RecordingController::with_clock(Arc::clone(&clock) as Arc<dyn Clock>);
    controller.pause_for(Duration::minutes(10)).unwrap();
    clock.advance(Duration::minutes(5));
    let resumed = controller.resume_manual().unwrap();
    assert_eq!(resumed.state, RecordingState::Active);
    assert_eq!(resumed.pause_mode, PauseMode::None);
    assert!(resumed.pause_until.is_none());
    clock.advance(Duration::minutes(10));
    let still_active = controller.status().unwrap();
    assert_eq!(still_active.state, RecordingState::Active);
    assert_eq!(still_active.pause_mode, PauseMode::None);
}
