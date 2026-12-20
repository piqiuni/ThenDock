#![allow(dead_code)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use chrono::{Duration, TimeZone, Utc};
use thendock_capture::{
    CaptureContext, CaptureEngine, CaptureOutcome, CapturePolicy, DisplayPrivacy, DisplaySession,
    EvidenceRemovalReason, EvidenceSink, PrivacyGate, RawFrame, ScreenSource,
};
use thendock_core::{
    BlobStore, Clock, CoreError, CoreResult, DisplayInfo, Gap, Timestamp, VisualEvidence,
    WindowBounds, WindowSnapshot,
};

pub const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

pub fn base_time() -> Timestamp {
    Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0)
        .single()
        .expect("valid base time")
}

pub fn timestamp_at(seconds: i64) -> Timestamp {
    base_time() + Duration::seconds(seconds)
}

#[derive(Clone)]
pub struct TestClock {
    now: Arc<Mutex<Timestamp>>,
}

impl TestClock {
    pub fn new() -> Self {
        Self {
            now: Arc::new(Mutex::new(base_time())),
        }
    }

    pub fn now_time(&self) -> Timestamp {
        *self.now.lock().expect("clock lock")
    }

    pub fn advance(&self, duration: Duration) {
        let mut now = self.now.lock().expect("clock lock");
        *now += duration;
    }

    pub fn advance_secs(&self, seconds: i64) {
        self.advance(Duration::seconds(seconds));
    }
}

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        self.now_time()
    }
}

pub fn frame(color: [u8; 4]) -> RawFrame {
    RawFrame::solid(64, 32, color).expect("synthetic frame")
}

pub fn display(id: &str, primary: bool, x: i32) -> DisplayInfo {
    DisplayInfo {
        id: id.to_owned(),
        bounds: Some(WindowBounds {
            x,
            y: 0,
            width: 64,
            height: 32,
        }),
        scale_factor: Some(1.0),
        primary,
    }
}

pub fn test_policy() -> CapturePolicy {
    CapturePolicy {
        thumbnail_max_edge: 16,
        ..CapturePolicy::default()
    }
}

pub fn window(app: &str, title: &str, bounds: Option<WindowBounds>) -> WindowSnapshot {
    WindowSnapshot {
        app: app.to_owned(),
        title: Some(title.to_owned()),
        stable_id: Some(format!("{app}:{title}")),
        pid: Some(42),
        focused: false,
        minimized: false,
        visible: true,
        bounds,
        virtual_desktop: Some("desktop-1".into()),
        restore: None,
    }
}

#[derive(Default)]
struct MockState {
    current: BTreeMap<String, RawFrame>,
    queued: BTreeMap<String, VecDeque<RawFrame>>,
    captures: BTreeMap<String, usize>,
    opens: BTreeMap<String, usize>,
    fail_next: BTreeMap<String, bool>,
    drops: usize,
}

pub struct MockSource {
    displays: Vec<DisplayInfo>,
    state: Arc<Mutex<MockState>>,
}

impl MockSource {
    pub fn new(displays: Vec<DisplayInfo>) -> Self {
        Self {
            displays,
            state: Arc::new(Mutex::new(MockState::default())),
        }
    }

    pub fn set_frame(&self, display_id: &str, frame: RawFrame) {
        let mut state = self.state.lock().expect("source lock");
        state.current.insert(display_id.to_owned(), frame);
        state.queued.remove(display_id);
    }

    pub fn push_frame(&self, display_id: &str, frame: RawFrame) {
        self.state
            .lock()
            .expect("source lock")
            .queued
            .entry(display_id.to_owned())
            .or_default()
            .push_back(frame);
    }

    pub fn fail_next_capture(&self, display_id: &str) {
        self.state
            .lock()
            .expect("source lock")
            .fail_next
            .insert(display_id.to_owned(), true);
    }

    pub fn capture_calls(&self, display_id: &str) -> usize {
        self.state
            .lock()
            .expect("source lock")
            .captures
            .get(display_id)
            .copied()
            .unwrap_or(0)
    }

    pub fn open_count(&self, display_id: &str) -> usize {
        self.state
            .lock()
            .expect("source lock")
            .opens
            .get(display_id)
            .copied()
            .unwrap_or(0)
    }

    pub fn drop_count(&self) -> usize {
        self.state.lock().expect("source lock").drops
    }
}

struct MockSession {
    state: Arc<Mutex<MockState>>,
    display_id: String,
}

impl DisplaySession for MockSession {
    fn capture(&mut self) -> CoreResult<RawFrame> {
        let mut state = self.state.lock().expect("source lock");
        *state.captures.entry(self.display_id.clone()).or_default() += 1;
        if state.fail_next.remove(&self.display_id).unwrap_or(false) {
            return Err(CoreError::Unavailable("synthetic capture failure".into()));
        }
        let next = state
            .queued
            .get_mut(&self.display_id)
            .and_then(VecDeque::pop_front);
        if let Some(frame) = next {
            state.current.insert(self.display_id.clone(), frame.clone());
            return Ok(frame);
        }
        state
            .current
            .get(&self.display_id)
            .cloned()
            .ok_or_else(|| CoreError::NotFound("synthetic frame".into()))
    }
}

impl Drop for MockSession {
    fn drop(&mut self) {
        self.state.lock().expect("source lock").drops += 1;
    }
}

impl ScreenSource for MockSource {
    fn enumerate_displays(&self) -> CoreResult<Vec<DisplayInfo>> {
        Ok(self.displays.clone())
    }

    fn open_display(&self, display_id: &str) -> CoreResult<Box<dyn DisplaySession>> {
        if !self.displays.iter().any(|display| display.id == display_id) {
            return Err(CoreError::NotFound(format!("display {display_id}")));
        }
        let mut state = self.state.lock().expect("source lock");
        *state.opens.entry(display_id.to_owned()).or_default() += 1;
        Ok(Box::new(MockSession {
            state: self.state.clone(),
            display_id: display_id.to_owned(),
        }))
    }
}

const TEST_KEY: u8 = 0xa5;

/// Synthetic test double: XOR is not production encryption. It exists only to
/// prove the capture engine persists both images through the `BlobStore` boundary.
#[derive(Default)]
pub struct EncryptedBlobStore {
    ciphertexts: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl EncryptedBlobStore {
    pub fn ciphertext(&self, id: &str) -> Option<Vec<u8>> {
        self.ciphertexts.lock().expect("blob lock").get(id).cloned()
    }

    pub fn ids(&self) -> Vec<String> {
        self.ciphertexts
            .lock()
            .expect("blob lock")
            .keys()
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.ciphertexts.lock().expect("blob lock").len()
    }
}

impl BlobStore for EncryptedBlobStore {
    fn put(&self, id: &str, plaintext: &[u8]) -> CoreResult<()> {
        let encrypted = plaintext.iter().map(|byte| byte ^ TEST_KEY).collect();
        self.ciphertexts
            .lock()
            .expect("blob lock")
            .insert(id.to_owned(), encrypted);
        Ok(())
    }

    fn get(&self, id: &str) -> CoreResult<Vec<u8>> {
        let encrypted = self
            .ciphertexts
            .lock()
            .expect("blob lock")
            .get(id)
            .cloned()
            .ok_or_else(|| CoreError::NotFound(format!("blob {id}")))?;
        Ok(encrypted.into_iter().map(|byte| byte ^ TEST_KEY).collect())
    }

    fn delete(&self, id: &str) -> CoreResult<()> {
        self.ciphertexts
            .lock()
            .expect("blob lock")
            .remove(id)
            .map(|_| ())
            .ok_or_else(|| CoreError::NotFound(format!("blob {id}")))
    }

    fn exists(&self, id: &str) -> CoreResult<bool> {
        Ok(self.ciphertexts.lock().expect("blob lock").contains_key(id))
    }
}

pub struct TestGate {
    decisions: Mutex<BTreeMap<String, DisplayPrivacy>>,
    observed: Mutex<Vec<(String, Vec<WindowSnapshot>)>>,
}

impl Default for TestGate {
    fn default() -> Self {
        Self {
            decisions: Mutex::new(BTreeMap::new()),
            observed: Mutex::new(Vec::new()),
        }
    }
}

impl TestGate {
    pub fn set(&self, display_id: &str, decision: DisplayPrivacy) {
        self.decisions
            .lock()
            .expect("gate lock")
            .insert(display_id.to_owned(), decision);
    }

    pub fn last_windows(&self, display_id: &str) -> Vec<WindowSnapshot> {
        self.observed
            .lock()
            .expect("gate lock")
            .iter()
            .rev()
            .find(|(id, _)| id == display_id)
            .map(|(_, windows)| windows.clone())
            .unwrap_or_default()
    }
}

impl PrivacyGate for TestGate {
    fn evaluate(&self, display: &DisplayInfo, windows: &[WindowSnapshot]) -> DisplayPrivacy {
        self.observed
            .lock()
            .expect("gate lock")
            .push((display.id.clone(), windows.to_vec()));
        self.decisions
            .lock()
            .expect("gate lock")
            .get(&display.id)
            .cloned()
            .unwrap_or(DisplayPrivacy::Allowed)
    }
}

#[derive(Default)]
struct SinkState {
    evidence: BTreeMap<String, VisualEvidence>,
    gaps: BTreeMap<String, Gap>,
    removed: Vec<(String, EvidenceRemovalReason)>,
}

#[derive(Default)]
pub struct MemorySink {
    state: Mutex<SinkState>,
}

impl MemorySink {
    pub fn evidence_rows(&self) -> Vec<VisualEvidence> {
        self.state
            .lock()
            .expect("sink lock")
            .evidence
            .values()
            .cloned()
            .collect()
    }

    pub fn evidence_for_display(&self, display_id: &str) -> Vec<VisualEvidence> {
        let mut rows: Vec<_> = self
            .evidence_rows()
            .into_iter()
            .filter(|row| row.display_id == display_id)
            .collect();
        rows.sort_by_key(|row| row.captured_at);
        rows
    }

    pub fn evidence_for_blob(&self, blob_id: &str) -> Vec<VisualEvidence> {
        self.evidence_rows()
            .into_iter()
            .filter(|row| row.blob_id == blob_id)
            .collect()
    }

    pub fn gaps(&self) -> Vec<Gap> {
        self.state
            .lock()
            .expect("sink lock")
            .gaps
            .values()
            .cloned()
            .collect()
    }

    pub fn removed(&self) -> Vec<(String, EvidenceRemovalReason)> {
        self.state.lock().expect("sink lock").removed.clone()
    }
}

impl EvidenceSink for MemorySink {
    fn save_evidence(&self, evidence: &VisualEvidence) -> CoreResult<()> {
        self.state
            .lock()
            .expect("sink lock")
            .evidence
            .insert(evidence.id.clone(), evidence.clone());
        Ok(())
    }

    fn update_evidence(&self, evidence: &VisualEvidence) -> CoreResult<()> {
        self.save_evidence(evidence)
    }

    fn delete_evidence_record(
        &self,
        evidence: &VisualEvidence,
        _reason: EvidenceRemovalReason,
    ) -> CoreResult<()> {
        self.state
            .lock()
            .expect("sink lock")
            .evidence
            .remove(&evidence.id);
        Ok(())
    }

    fn save_gap(&self, gap: &Gap) -> CoreResult<()> {
        self.state
            .lock()
            .expect("sink lock")
            .gaps
            .insert(gap.id.clone(), gap.clone());
        Ok(())
    }

    fn update_gap(&self, gap: &Gap) -> CoreResult<()> {
        self.save_gap(gap)
    }

    fn evidence(&self, evidence_id: &str) -> CoreResult<Option<VisualEvidence>> {
        Ok(self
            .state
            .lock()
            .expect("sink lock")
            .evidence
            .get(evidence_id)
            .cloned())
    }

    fn evidence_for_blob(&self, blob_id: &str) -> CoreResult<Vec<VisualEvidence>> {
        Ok(MemorySink::evidence_for_blob(self, blob_id))
    }

    fn expired_evidence(&self, cutoff: Timestamp) -> CoreResult<Vec<VisualEvidence>> {
        let state = self.state.lock().expect("sink lock");
        Ok(state
            .evidence
            .values()
            .filter(|row| row.captured_at <= cutoff)
            .cloned()
            .collect())
    }

    fn on_evidence_removed(
        &self,
        evidence: &VisualEvidence,
        reason: EvidenceRemovalReason,
    ) -> CoreResult<()> {
        self.state
            .lock()
            .expect("sink lock")
            .removed
            .push((evidence.id.clone(), reason));
        Ok(())
    }
}

pub struct Harness {
    pub clock: Arc<TestClock>,
    pub source: Arc<MockSource>,
    pub gate: Arc<TestGate>,
    pub blobs: Arc<EncryptedBlobStore>,
    pub sink: Arc<MemorySink>,
    pub engine: CaptureEngine,
}

impl Harness {
    pub fn new(displays: Vec<DisplayInfo>, policy: CapturePolicy) -> Self {
        let clock = Arc::new(TestClock::new());
        let source = Arc::new(MockSource::new(displays.clone()));
        for (index, item) in displays.iter().enumerate() {
            let shade = (index as u8 + 1) * 40;
            source.set_frame(&item.id, frame([shade, shade / 2, 200, 255]));
        }
        let gate = Arc::new(TestGate::default());
        let blobs = Arc::new(EncryptedBlobStore::default());
        let sink = Arc::new(MemorySink::default());
        let engine = CaptureEngine::new(
            "device-test",
            policy,
            clock.clone(),
            source.clone(),
            gate.clone(),
            blobs.clone(),
            sink.clone(),
        )
        .expect("capture engine");
        Self {
            clock,
            source,
            gate,
            blobs,
            sink,
            engine,
        }
    }

    pub fn tick(&mut self, context: &CaptureContext) -> CaptureOutcome {
        self.engine.tick(context).expect("capture tick")
    }

    pub fn tick_active(&mut self, active_display_id: &str) -> CaptureOutcome {
        let context = CaptureContext::active(active_display_id);
        self.tick(&context)
    }
}

pub fn record_for<'a>(
    outcome: &'a CaptureOutcome,
    display_id: &str,
) -> Option<&'a thendock_capture::CaptureEvent> {
    outcome.events.iter().find(|event| match event {
        thendock_capture::CaptureEvent::Captured { display_id: id, .. }
        | thendock_capture::CaptureEvent::Duplicate { display_id: id, .. }
        | thendock_capture::CaptureEvent::Skipped { display_id: id, .. }
        | thendock_capture::CaptureEvent::Failed { display_id: id }
        | thendock_capture::CaptureEvent::NotDue { display_id: id } => id == display_id,
    })
}
