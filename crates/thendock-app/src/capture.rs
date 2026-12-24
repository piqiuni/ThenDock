use std::sync::{Arc, RwLock};

use thendock_capture::{
    CaptureEngine, CapturePolicy, DisplayPrivacy, EvidenceRemovalReason, EvidenceSink, PrivacyGate,
    PrivacyPolicyGate,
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
}
