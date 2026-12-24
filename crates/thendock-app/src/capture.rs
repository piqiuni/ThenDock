use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use thendock_capture::{
    CaptureEngine, CapturePolicy, DisplayPolicy, DisplayPrivacy, EvidenceRemovalReason,
    EvidenceSink, PrivacyGate, PrivacyPolicyGate,
};
use thendock_core::{
    BlobStore, Clock, ContextStore, CoreResult, DisplayInfo, Gap, Timestamp, VisualEvidence,
    WindowSnapshot,
};
use thendock_privacy::{ExclusionPolicy, RecordingController};

use crate::encrypted_store::EncryptedSqliteContextStore;
use crate::ocr::ProductionOcrService;

pub struct RuntimeEvidenceSink {
    store: Arc<EncryptedSqliteContextStore>,
    blobs: Arc<dyn BlobStore>,
    ocr: Arc<ProductionOcrService>,
}

impl RuntimeEvidenceSink {
    pub fn new(
        store: Arc<EncryptedSqliteContextStore>,
        blobs: Arc<dyn BlobStore>,
        ocr: Arc<ProductionOcrService>,
    ) -> Self {
        Self { store, blobs, ocr }
    }
}

impl EvidenceSink for RuntimeEvidenceSink {
    fn save_evidence(&self, evidence: &VisualEvidence) -> CoreResult<()> {
        let inserted = self.store.insert_captured_visual_evidence(evidence)?;
        if inserted && evidence.duplicate_of.is_none() {
            self.ocr.evidence_captured(&evidence.id);
        }
        Ok(())
    }

    fn update_evidence(&self, evidence: &VisualEvidence) -> CoreResult<()> {
        self.store.upsert_visual_evidence(evidence)
    }

    fn delete_evidence_record(
        &self,
        evidence: &VisualEvidence,
        _reason: EvidenceRemovalReason,
    ) -> CoreResult<()> {
        self.store
            .delete_visual_evidence_by_id(&evidence.id)
            .map(|_| ())
    }

    fn save_gap(&self, gap: &Gap) -> CoreResult<()> {
        self.store.insert_gap(gap).map(|_| ())
    }

    fn update_gap(&self, gap: &Gap) -> CoreResult<()> {
        self.store.upsert_gap(gap)
    }

    fn evidence(&self, evidence_id: &str) -> CoreResult<Option<VisualEvidence>> {
        Ok(self
            .store
            .all_visual_evidence()?
            .into_iter()
            .find(|evidence| evidence.id == evidence_id))
    }

    fn evidence_for_blob(&self, blob_id: &str) -> CoreResult<Vec<VisualEvidence>> {
        Ok(self
            .store
            .all_visual_evidence()?
            .into_iter()
            .filter(|evidence| evidence.blob_id == blob_id)
            .collect())
    }

    fn expired_evidence(&self, cutoff: Timestamp) -> CoreResult<Vec<VisualEvidence>> {
        Ok(self
            .store
            .all_visual_evidence()?
            .into_iter()
            .filter(|evidence| evidence.captured_at <= cutoff)
            .collect())
    }

    fn on_evidence_removed(
        &self,
        evidence: &VisualEvidence,
        _reason: EvidenceRemovalReason,
    ) -> CoreResult<()> {
        if self.evidence_for_blob(&evidence.blob_id)?.is_empty() {
            self.blobs.delete(&evidence.blob_id)?;
        }
        Ok(())
    }
}

pub struct RuntimePrivacyGate {
    recording: Arc<RecordingController>,
    policy: Arc<RwLock<ExclusionPolicy>>,
}

impl RuntimePrivacyGate {
    pub fn new(recording: Arc<RecordingController>, policy: Arc<RwLock<ExclusionPolicy>>) -> Self {
        Self { recording, policy }
    }
}

impl PrivacyGate for RuntimePrivacyGate {
    fn evaluate(&self, display: &DisplayInfo, windows: &[WindowSnapshot]) -> DisplayPrivacy {
        if !self.recording.can_capture().unwrap_or(false) {
            return DisplayPrivacy::Excluded;
        }
        let policy = self
            .policy
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        PrivacyPolicyGate::new(policy).evaluate(display, windows)
    }
}

pub fn capture_backend_name() -> &'static str {
    if cfg!(windows) {
        "windows-gdi"
    } else {
        "unavailable-on-this-platform"
    }
}

/// Shared runtime per-display capture policy overrides with a monotonic
/// revision so active `CaptureEngine` instances can hot-apply updates on tick.
pub(crate) struct DisplayPolicyStore {
    overrides: RwLock<BTreeMap<String, DisplayPolicy>>,
    revision: AtomicU64,
}

impl DisplayPolicyStore {
    pub(crate) fn new(initial: BTreeMap<String, DisplayPolicy>) -> Self {
        Self {
            overrides: RwLock::new(initial),
            revision: AtomicU64::new(1),
        }
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub(crate) fn snapshot(&self) -> BTreeMap<String, DisplayPolicy> {
        self.overrides
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(crate) fn set(&self, display_id: String, policy: DisplayPolicy) {
        let mut guard = self
            .overrides
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(display_id, policy);
        self.revision.fetch_add(1, Ordering::AcqRel);
    }
}

pub(crate) fn apply_display_policy_overrides(
    engine: &mut CaptureEngine,
    overrides: &BTreeMap<String, DisplayPolicy>,
) -> CoreResult<()> {
    for (display_id, policy) in overrides {
        engine.set_display_cadence(display_id, policy.cadence)?;
        engine.set_display_enabled(display_id, policy.enabled)?;
    }
    Ok(())
}

pub fn build_capture_engine(
    device_id: String,
    clock: Arc<dyn Clock>,
    store: Arc<EncryptedSqliteContextStore>,
    blobs: Arc<dyn BlobStore>,
    recording: Arc<RecordingController>,
    policy: Arc<RwLock<ExclusionPolicy>>,
    ocr: Arc<ProductionOcrService>,
) -> CoreResult<CaptureEngine> {
    let privacy_gate: Arc<dyn PrivacyGate> = Arc::new(RuntimePrivacyGate::new(recording, policy));
    let sink: Arc<dyn EvidenceSink> = Arc::new(RuntimeEvidenceSink::new(store, blobs.clone(), ocr));
    #[cfg(windows)]
    {
        let source: Arc<dyn thendock_capture::ScreenSource> =
            Arc::new(thendock_capture::WindowsScreenSource::new());
        CaptureEngine::new(
            device_id,
            CapturePolicy::production(),
            clock,
            source,
            privacy_gate,
            blobs,
            sink,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (device_id, clock, privacy_gate, blobs, sink);
        Err(thendock_core::CoreError::Unavailable(
            "screen capture is unavailable on this platform".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::RwLock;
    use thendock_capture::MaskRegion;
    use thendock_core::WindowBounds;

    #[test]
    fn runtime_gate_returns_executable_mask_for_sensitive_window() {
        let display = DisplayInfo {
            id: "display-synthetic".into(),
            bounds: Some(WindowBounds {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            }),
            scale_factor: Some(1.0),
            primary: true,
        };
        let window = WindowSnapshot {
            app: "KeePassXC".into(),
            title: Some("Synthetic vault".into()),
            stable_id: Some("exe:c:/synthetic/keepassxc.exe".into()),
            pid: Some(42),
            focused: false,
            minimized: false,
            visible: true,
            bounds: Some(WindowBounds {
                x: 100,
                y: 50,
                width: 300,
                height: 200,
            }),
            virtual_desktop: None,
            restore: None,
        };
        let gate = RuntimePrivacyGate::new(
            Arc::new(RecordingController::new()),
            Arc::new(RwLock::new(ExclusionPolicy::with_defaults())),
        );

        assert_eq!(
            gate.evaluate(&display, &[window]),
            DisplayPrivacy::Mask(vec![MaskRegion::new(100, 50, 300, 200)])
        );
    }

    #[test]
    fn display_policy_store_bumps_revision_and_hot_applies_disable_and_cadence() {
        use std::sync::Mutex;
        use thendock_capture::{
            CaptureContext, DisplayCadence, DisplaySession, RawFrame, ScreenSource,
        };
        use thendock_core::{GapReason, RecordingState};

        struct FakeSession;
        impl DisplaySession for FakeSession {
            fn capture(&mut self) -> CoreResult<RawFrame> {
                RawFrame::solid(4, 4, [10, 20, 30, 255])
            }
        }
        struct FakeSource(DisplayInfo);
        impl ScreenSource for FakeSource {
            fn enumerate_displays(&self) -> CoreResult<Vec<DisplayInfo>> {
                Ok(vec![self.0.clone()])
            }
            fn open_display(&self, _display_id: &str) -> CoreResult<Box<dyn DisplaySession>> {
                Ok(Box::new(FakeSession))
            }
        }
        struct AllowAllGate;
        impl PrivacyGate for AllowAllGate {
            fn evaluate(
                &self,
                _display: &DisplayInfo,
                _windows: &[WindowSnapshot],
            ) -> DisplayPrivacy {
                DisplayPrivacy::Allowed
            }
        }
        #[derive(Default)]
        struct MemBlobs(Mutex<BTreeMap<String, Vec<u8>>>);
        impl BlobStore for MemBlobs {
            fn put(&self, id: &str, bytes: &[u8]) -> CoreResult<()> {
                self.0.lock().unwrap().insert(id.to_owned(), bytes.to_vec());
                Ok(())
            }
            fn get(&self, id: &str) -> CoreResult<Vec<u8>> {
                self.0
                    .lock()
                    .unwrap()
                    .get(id)
                    .cloned()
                    .ok_or_else(|| thendock_core::CoreError::NotFound(id.to_owned()))
            }
            fn exists(&self, id: &str) -> CoreResult<bool> {
                Ok(self.0.lock().unwrap().contains_key(id))
            }
            fn delete(&self, id: &str) -> CoreResult<()> {
                self.0.lock().unwrap().remove(id);
                Ok(())
            }
        }
        #[derive(Default)]
        struct RecordingSink(Mutex<Vec<Gap>>);
        impl EvidenceSink for RecordingSink {
            fn save_evidence(&self, _evidence: &VisualEvidence) -> CoreResult<()> {
                Ok(())
            }
            fn update_evidence(&self, _evidence: &VisualEvidence) -> CoreResult<()> {
                Ok(())
            }
            fn delete_evidence_record(
                &self,
                _evidence: &VisualEvidence,
                _reason: EvidenceRemovalReason,
            ) -> CoreResult<()> {
                Ok(())
            }
            fn save_gap(&self, gap: &Gap) -> CoreResult<()> {
                self.0.lock().unwrap().push(gap.clone());
                Ok(())
            }
            fn update_gap(&self, _gap: &Gap) -> CoreResult<()> {
                Ok(())
            }
            fn evidence(&self, _evidence_id: &str) -> CoreResult<Option<VisualEvidence>> {
                Ok(None)
            }
            fn evidence_for_blob(&self, _blob_id: &str) -> CoreResult<Vec<VisualEvidence>> {
                Ok(Vec::new())
            }
            fn expired_evidence(&self, _cutoff: Timestamp) -> CoreResult<Vec<VisualEvidence>> {
                Ok(Vec::new())
            }
            fn on_evidence_removed(
                &self,
                _evidence: &VisualEvidence,
                _reason: EvidenceRemovalReason,
            ) -> CoreResult<()> {
                Ok(())
            }
        }

        let display = DisplayInfo {
            id: "DISPLAY-A".into(),
            bounds: Some(WindowBounds {
                x: 0,
                y: 0,
                width: 4,
                height: 4,
            }),
            scale_factor: Some(1.0),
            primary: true,
        };
        let sink = Arc::new(RecordingSink::default());
        let mut engine = CaptureEngine::new(
            "dev",
            CapturePolicy::default(),
            Arc::new(thendock_core::SystemClock),
            Arc::new(FakeSource(display)),
            Arc::new(AllowAllGate),
            Arc::new(MemBlobs::default()),
            sink.clone(),
        )
        .expect("capture engine");
        engine
            .tick(&CaptureContext {
                recording_state: RecordingState::Active,
                ..CaptureContext::default()
            })
            .expect("initial tick");
        assert_eq!(engine.status().open_sessions, 1);

        let store = DisplayPolicyStore::new(BTreeMap::new());
        let rev0 = store.revision();
        store.set(
            "DISPLAY-A".to_owned(),
            DisplayPolicy {
                enabled: false,
                cadence: DisplayCadence::Interval { seconds: 90 },
            },
        );
        assert!(store.revision() > rev0);
        apply_display_policy_overrides(&mut engine, &store.snapshot()).expect("apply overrides");
        assert_eq!(engine.status().open_sessions, 0);
        assert_eq!(
            engine.policy().display("DISPLAY-A").cadence,
            DisplayCadence::Interval { seconds: 90 }
        );
        assert!(sink
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|g| g.reason == GapReason::Disabled));
    }
}
