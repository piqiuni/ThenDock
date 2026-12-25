use std::sync::{Arc, Mutex};

use chrono::{Duration, TimeZone, Utc};
use tempfile::tempdir;
use thendock_core::{Clock, CoreError, RecordingState, Timestamp};
use thendock_privacy::{
    EncryptedJsonStore, EncryptedRecordingConsentStore, KeyProvider, PassphraseConfig,
    PassphraseKeyProvider, PauseMode, RecordingConsentState, RecordingController,
};

struct FakeClock {
    now: Mutex<Timestamp>,
}

impl FakeClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            now: Mutex::new(Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).unwrap()),
        })
    }

    fn advance(&self, duration: Duration) {
        *self.now.lock().unwrap() += duration;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        *self.now.lock().unwrap()
    }
}

fn unlocked_provider(passphrase: &str) -> Arc<PassphraseKeyProvider> {
    let provider = Arc::new(
        PassphraseKeyProvider::create_with_config(passphrase, PassphraseConfig::fast_for_tests())
            .unwrap(),
    );
    provider.unlock(passphrase).unwrap();
    provider
}

#[test]
fn unconsented_controller_cannot_resume_or_expire_into_active() {
    let clock = FakeClock::new();
    let controller =
        RecordingController::with_clock_and_capture_consent(clock.clone() as Arc<dyn Clock>, false);

    assert_eq!(controller.state().unwrap(), RecordingState::Paused);
    assert!(matches!(
        controller.resume_manual(),
        Err(CoreError::PermissionDenied(reason)) if reason == "recording_consent_required"
    ));
    let timed = controller.pause_for(Duration::minutes(1)).unwrap();
    assert_eq!(timed.pause_mode, PauseMode::Timed);
    clock.advance(Duration::minutes(2));
    let expired = controller.status().unwrap();
    assert_eq!(expired.state, RecordingState::Paused);
    assert_eq!(expired.pause_mode, PauseMode::Manual);
    assert!(matches!(
        controller.resume_manual(),
        Err(CoreError::PermissionDenied(_))
    ));

    let granted = controller.grant_capture_consent().unwrap();
    assert_eq!(granted.state, RecordingState::Active);
    controller.pause_manual().unwrap();
    assert_eq!(
        controller.grant_capture_consent().unwrap().state,
        RecordingState::Paused,
        "repeating grant must not undo a manual pause"
    );
    assert_eq!(
        controller.resume_manual().unwrap().state,
        RecordingState::Active
    );

    let revoked = controller.revoke_capture_consent().unwrap();
    assert_eq!(revoked.state, RecordingState::Paused);
    assert!(matches!(
        controller.resume_manual(),
        Err(CoreError::PermissionDenied(_))
    ));
}

#[test]
fn consent_is_encrypted_persistent_and_corruption_is_unknown() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("policy");
    let passphrase = "synthetic-recording-consent-passphrase";
    let provider = unlocked_provider(passphrase);
    let store =
        EncryptedRecordingConsentStore::new(&root, provider.clone() as Arc<dyn KeyProvider>);

    assert_eq!(store.status(), RecordingConsentState::Undecided);
    assert_eq!(store.snapshot().transition_id, "missing-v1");
    store.save(RecordingConsentState::Granted).unwrap();
    let first_grant = store.snapshot();
    assert_eq!(first_grant.state, RecordingConsentState::Granted);
    assert!(!first_grant.transition_id.is_empty());
    let record_path = root.join(format!(
        "{}.tdj",
        hex::encode("recording-consent-v1".as_bytes())
    ));
    let ciphertext = std::fs::read(&record_path).unwrap();
    assert!(!String::from_utf8_lossy(&ciphertext).contains("granted"));
    assert_eq!(store.status(), RecordingConsentState::Granted);
    store.save(RecordingConsentState::Granted).unwrap();
    let repeated_grant = store.snapshot();
    assert_eq!(repeated_grant.state, RecordingConsentState::Granted);
    assert_ne!(
        first_grant.transition_id, repeated_grant.transition_id,
        "every explicit save must produce a new reconcilable transition"
    );

    let reopened =
        EncryptedRecordingConsentStore::new(&root, provider.clone() as Arc<dyn KeyProvider>);
    assert_eq!(reopened.status(), RecordingConsentState::Granted);
    reopened.save(RecordingConsentState::Denied).unwrap();
    assert_eq!(reopened.status(), RecordingConsentState::Denied);
    assert!(matches!(
        reopened.save(RecordingConsentState::Unknown),
        Err(CoreError::InvalidInput(_))
    ));

    let raw_store = EncryptedJsonStore::new(&root, provider.clone() as Arc<dyn KeyProvider>);
    raw_store
        .put(
            "recording-consent-v1",
            &serde_json::json!({"schema_version": 1, "state": "granted"}),
        )
        .unwrap();
    let legacy = reopened.snapshot();
    assert_eq!(legacy.state, RecordingConsentState::Granted);
    assert_eq!(legacy.transition_id, "legacy-v1:granted");
    reopened.save(RecordingConsentState::Denied).unwrap();

    raw_store
        .put(
            "recording-consent-v1",
            &serde_json::json!({"schema_version": 99, "state": "granted"}),
        )
        .unwrap();
    assert_eq!(
        reopened.status(),
        RecordingConsentState::Unknown,
        "an unknown saved schema must fail closed"
    );
    reopened.save(RecordingConsentState::Denied).unwrap();

    let mut tampered = std::fs::read(&record_path).unwrap();
    *tampered.last_mut().unwrap() ^= 0x01;
    std::fs::write(&record_path, tampered).unwrap();
    assert_eq!(reopened.status(), RecordingConsentState::Unknown);
    assert!(!RecordingConsentState::Unknown.allows_capture());
    assert!(!RecordingConsentState::Undecided.allows_capture());
    assert!(!RecordingConsentState::Denied.allows_capture());
    assert!(RecordingConsentState::Granted.allows_capture());
}
