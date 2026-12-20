use std::sync::{Arc, Mutex, RwLock};

use thendock_capture::{
    CaptureEngine, CapturePolicy, DisplayPrivacy, EvidenceRemovalReason, EvidenceSink, PrivacyGate,
};
use thendock_core::{
    BlobStore, Clock, ContextStore, CoreResult, DisplayInfo, Gap, GapReason, Timestamp,
    VisualEvidence, WindowBounds, WindowSnapshot,
};
use thendock_privacy::{
    ExclusionPolicy, PrivacyWindow, RecordingController, ScreenPrivacyDecision, WindowContext,
    WindowVisibility,
};

use crate::encrypted_store::EncryptedSqliteContextStore;

pub struct RuntimeEvidenceSink {
    store: Arc<EncryptedSqliteContextStore>,
    blobs: Arc<dyn BlobStore>,
}

impl RuntimeEvidenceSink {
    pub fn new(store: Arc<EncryptedSqliteContextStore>, blobs: Arc<dyn BlobStore>) -> Self {
        Self { store, blobs }
    }
}

impl EvidenceSink for RuntimeEvidenceSink {
    fn save_evidence(&self, evidence: &VisualEvidence) -> CoreResult<()> {
        self.store.insert_visual_evidence(evidence).map(|_| ())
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
        let privacy_windows = windows
            .iter()
            .filter(|window| {
                window.bounds.is_none()
                    || display.bounds.is_none()
                    || window
                        .bounds
                        .zip(display.bounds)
                        .is_some_and(|(window, display)| intersects(window, display))
            })
            .map(|window| privacy_window(display, window))
            .collect::<Vec<_>>();
        let policy = self
            .policy
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match policy.evaluate_screen(&display.id, &privacy_windows) {
            ScreenPrivacyDecision {
                allowed: true,
                must_mask: false,
                ..
            } => DisplayPrivacy::Allowed,
            ScreenPrivacyDecision { allowed: true, .. } => DisplayPrivacy::Uncertain,
            ScreenPrivacyDecision {
                gap_reason: Some(GapReason::PrivacyExcluded),
                ..
            } => DisplayPrivacy::Excluded,
            _ => DisplayPrivacy::Uncertain,
        }
    }
}

fn intersects(left: WindowBounds, right: WindowBounds) -> bool {
    let left_right = i64::from(left.x) + i64::from(left.width);
    let left_bottom = i64::from(left.y) + i64::from(left.height);
    let right_right = i64::from(right.x) + i64::from(right.width);
    let right_bottom = i64::from(right.y) + i64::from(right.height);
    i64::from(left.x) < right_right
        && left_right > i64::from(right.x)
        && i64::from(left.y) < right_bottom
        && left_bottom > i64::from(right.y)
}

fn privacy_window(display: &DisplayInfo, window: &WindowSnapshot) -> PrivacyWindow {
    let website = window
        .restore
        .as_ref()
        .map(|target| target.value.as_str())
        .filter(|value| value.starts_with("http://") || value.starts_with("https://"))
        .map(str::to_owned);
    let visibility = if window.minimized || !window.visible {
        WindowVisibility::Minimized
    } else if window.bounds.is_none() || display.bounds.is_none() {
        WindowVisibility::Unknown
    } else {
        WindowVisibility::Visible {
            display_ids: vec![display.id.clone()],
            masking_reliable: false,
        }
    };
    PrivacyWindow {
        window_id: window.stable_id.clone(),
        context: WindowContext {
            process: Some(window.app.clone()),
            title: window.title.clone(),
            website,
        },
        visibility,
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
) -> CoreResult<Mutex<Option<CaptureEngine>>> {
    let privacy_gate: Arc<dyn PrivacyGate> = Arc::new(RuntimePrivacyGate::new(recording, policy));
    let sink: Arc<dyn EvidenceSink> = Arc::new(RuntimeEvidenceSink::new(store, blobs.clone()));
    #[cfg(windows)]
    {
        let source: Arc<dyn thendock_capture::ScreenSource> =
            Arc::new(thendock_capture::WindowsScreenSource::new());
        let mut engine = CaptureEngine::new(
            device_id,
            CapturePolicy::default(),
            clock,
            source,
            privacy_gate,
            blobs,
            sink,
        )?;
        engine.stop()?;
        Ok(Mutex::new(Some(engine)))
    }
    #[cfg(not(windows))]
    {
        let _ = (device_id, clock, privacy_gate, blobs, sink);
        Ok(Mutex::new(None))
    }
}
