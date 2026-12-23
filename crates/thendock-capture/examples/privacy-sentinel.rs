//! Standalone synthetic privacy proof for the production capture path.
//!
//! This example intentionally runs without a desktop provider. It writes only
//! to a caller-owned empty directory, reopens the encrypted store with a fresh
//! key-provider instance, and prints a sanitized JSON report to stdout.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::json;
use thendock_capture::{
    thumbnail_blob_id, CaptureContext, CaptureEngine, CaptureEvent, CaptureOutcome, CapturePolicy,
    DisplaySession, EvidenceRemovalReason, EvidenceSink, OcrInput, PrivacyPolicyGate, RawFrame,
    ScreenSource, WindowPrivacyFacts, WindowPrivacySource,
};
use thendock_core::{
    BlobStore, Clock, CoreError, CoreResult, DisplayInfo, Gap, RecordingState, SystemClock,
    Timestamp, VisualEvidence, WindowBounds, WindowSnapshot,
};
use thendock_privacy::{
    EncryptedBlobStore, ExclusionPolicy, KeyProvider, PassphraseConfig, PassphraseKeyProvider,
    WindowVisibility,
};

const PUBLIC_MARKER: [u8; 4] = [24, 164, 198, 255];
const SENSITIVE_MARKER: [u8; 4] = [218, 47, 91, 255];
const MASK_PIXEL: [u8; 4] = [0, 0, 0, 255];
const PRIVATE_TAG: &str = "THENDOCK-SYNTHETIC-PRIVATE-7F31";
const PUBLIC_TAG: &str = "THENDOCK-SYNTHETIC-PUBLIC-41C8";
const SYNTHETIC_PASSPHRASE: &str = "synthetic privacy sentinel passphrase only";
const FRAME_WIDTH: u32 = 320;
const FRAME_HEIGHT: u32 = 160;
const THUMBNAIL_EDGE: u32 = 160;
const DISPLAY_ID: &str = "synthetic-display";
const DISPLAY_X: i32 = 1000;
const MASK_REGION: Region = Region {
    x: 160,
    y: 40,
    width: 140,
    height: 80,
};

#[derive(Clone, Copy)]
struct Region {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl Region {
    fn scaled(self, divisor: u32) -> Self {
        Self {
            x: self.x / divisor,
            y: self.y / divisor,
            width: self.width / divisor,
            height: self.height / divisor,
        }
    }
}

#[derive(Clone, Copy)]
enum FactsMode {
    Mask,
    Excluded,
    Uncertain,
}

struct MutableFacts {
    mode: Mutex<FactsMode>,
}

impl MutableFacts {
    fn set(&self, mode: FactsMode) {
        *self.mode.lock().expect("facts lock") = mode;
    }
}

impl WindowPrivacySource for MutableFacts {
    fn facts(
        &self,
        _display: &DisplayInfo,
        window: &WindowSnapshot,
    ) -> CoreResult<WindowPrivacyFacts> {
        let mode = *self.mode.lock().expect("facts lock");
        Ok(match mode {
            FactsMode::Mask => WindowPrivacyFacts {
                website: Some(format!(
                    "https://checkout.example.test/{PRIVATE_TAG}/{PUBLIC_TAG}"
                )),
                visibility: Some(WindowVisibility::Visible {
                    display_ids: vec![DISPLAY_ID.to_owned()],
                    masking_reliable: true,
                }),
                bounds: window.bounds,
            },
            FactsMode::Excluded => WindowPrivacyFacts {
                visibility: Some(WindowVisibility::Visible {
                    display_ids: vec![DISPLAY_ID.to_owned()],
                    masking_reliable: false,
                }),
                bounds: window.bounds,
                ..WindowPrivacyFacts::default()
            },
            FactsMode::Uncertain => WindowPrivacyFacts::default(),
        })
    }
}

struct SyntheticScreen {
    display: DisplayInfo,
    frame: Arc<Mutex<RawFrame>>,
    capture_calls: Arc<AtomicUsize>,
}

impl SyntheticScreen {
    fn new(frame: RawFrame) -> Self {
        Self {
            display: DisplayInfo {
                id: DISPLAY_ID.to_owned(),
                bounds: Some(WindowBounds {
                    x: DISPLAY_X,
                    y: 0,
                    width: FRAME_WIDTH,
                    height: FRAME_HEIGHT,
                }),
                scale_factor: Some(1.0),
                primary: true,
            },
            frame: Arc::new(Mutex::new(frame)),
            capture_calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn capture_calls(&self) -> usize {
        self.capture_calls.load(Ordering::SeqCst)
    }
}

struct SyntheticSession {
    frame: Arc<Mutex<RawFrame>>,
    capture_calls: Arc<AtomicUsize>,
}

impl DisplaySession for SyntheticSession {
    fn capture(&mut self) -> CoreResult<RawFrame> {
        self.capture_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.frame.lock().expect("frame lock").clone())
    }
}

impl ScreenSource for SyntheticScreen {
    fn enumerate_displays(&self) -> CoreResult<Vec<DisplayInfo>> {
        Ok(vec![self.display.clone()])
    }

    fn open_display(&self, display_id: &str) -> CoreResult<Box<dyn DisplaySession>> {
        if display_id != DISPLAY_ID {
            return Err(CoreError::NotFound("synthetic display".into()));
        }
        Ok(Box::new(SyntheticSession {
            frame: self.frame.clone(),
            capture_calls: self.capture_calls.clone(),
        }))
    }
}

struct OcrSentinel {
    accepted_masked_frames: AtomicUsize,
    private_marker_seen: AtomicUsize,
    all_black_seen: AtomicUsize,
}

impl OcrSentinel {
    fn new() -> Self {
        Self {
            accepted_masked_frames: AtomicUsize::new(0),
            private_marker_seen: AtomicUsize::new(0),
            all_black_seen: AtomicUsize::new(0),
        }
    }
}

impl OcrInput for OcrSentinel {
    fn submit(&self, _display_id: &str, frame: &RawFrame) -> CoreResult<()> {
        if frame
            .rgba
            .chunks_exact(4)
            .any(|pixel| pixel == SENSITIVE_MARKER)
        {
            self.private_marker_seen.fetch_add(1, Ordering::SeqCst);
            return Err(CoreError::PermissionDenied(
                "sensitive marker reached OCR input".into(),
            ));
        }
        if frame.rgba.chunks_exact(4).all(|pixel| pixel == MASK_PIXEL) {
            self.all_black_seen.fetch_add(1, Ordering::SeqCst);
            return Err(CoreError::PermissionDenied(
                "all-black frame reached OCR input".into(),
            ));
        }
        let public_marker = frame
            .rgba
            .chunks_exact(4)
            .filter(|pixel| *pixel == PUBLIC_MARKER)
            .count();
        let private_region =
            count_region_matching(&frame.rgba, frame.width, MASK_REGION, MASK_PIXEL);
        let expected_public = (frame.width * frame.height) as usize - mask_pixel_count(MASK_REGION);
        if public_marker != expected_public || private_region != mask_pixel_count(MASK_REGION) {
            return Err(CoreError::PermissionDenied(
                "masked frame failed OCR privacy sentinel".into(),
            ));
        }
        self.accepted_masked_frames.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[derive(Default)]
struct SinkState {
    evidence: BTreeMap<String, VisualEvidence>,
    gaps: BTreeMap<String, Gap>,
}

#[derive(Default)]
struct MemorySink {
    state: Mutex<SinkState>,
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
        Ok(self
            .state
            .lock()
            .expect("sink lock")
            .evidence
            .values()
            .filter(|evidence| evidence.blob_id == blob_id)
            .cloned()
            .collect())
    }

    fn expired_evidence(&self, cutoff: Timestamp) -> CoreResult<Vec<VisualEvidence>> {
        Ok(self
            .state
            .lock()
            .expect("sink lock")
            .evidence
            .values()
            .filter(|evidence| evidence.captured_at <= cutoff)
            .cloned()
            .collect())
    }

    fn on_evidence_removed(
        &self,
        _evidence: &VisualEvidence,
        _reason: EvidenceRemovalReason,
    ) -> CoreResult<()> {
        Ok(())
    }
}

struct CaptureSummary {
    evidence: VisualEvidence,
    metadata_json: Vec<u8>,
    capture_calls: usize,
    encrypted_blob_files: usize,
    ocr_accepted: usize,
    ocr_private_seen: usize,
    ocr_all_black_seen: usize,
}

fn main() -> ExitCode {
    match run() {
        Ok(report) => {
            println!("{report}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("privacy sentinel failed: {error}");
            ExitCode::from(1)
        }
    }
}

fn run() -> Result<String, Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let flag = args.next();
    let value = args.next();
    if flag.as_deref() != Some(std::ffi::OsStr::new("--data-dir"))
        || value.is_none()
        || args.next().is_some()
    {
        return Err("usage: privacy-sentinel --data-dir <fresh-directory>".into());
    }
    let data_dir = PathBuf::from(value.expect("checked above"));
    prepare_empty_directory(&data_dir)?;

    let summary = capture_synthetic_sequence(&data_dir)?;
    let raw_file_scan = scan_raw_outputs(&data_dir)?;
    let original_png = reopen_blob(&data_dir, &summary.evidence.blob_id)?;
    let thumbnail_png = reopen_blob(&data_dir, &thumbnail_blob_id(&summary.evidence.blob_id))?;

    let original = verify_png(&original_png, FRAME_WIDTH, FRAME_HEIGHT, MASK_REGION)?;
    let thumbnail = verify_png(
        &thumbnail_png,
        FRAME_WIDTH / 2,
        FRAME_HEIGHT / 2,
        MASK_REGION.scaled(2),
    )?;

    let black = RawFrame::solid(THUMBNAIL_EDGE, THUMBNAIL_EDGE / 2, MASK_PIXEL)?;
    let all_black_rejected = verify_rgba(
        &black.rgba,
        black.width,
        black.height,
        MASK_REGION.scaled(2),
    )
    .is_err();
    if !all_black_rejected {
        return Err("all-black negative fixture unexpectedly passed".into());
    }

    let metadata_clean = lacks_markers(&summary.metadata_json);
    if !metadata_clean {
        return Err("synthetic marker leaked into structured metadata".into());
    }
    if summary.ocr_accepted != 1 || summary.ocr_private_seen != 0 || summary.ocr_all_black_seen != 0
    {
        return Err("OCR boundary did not receive exactly one masked public frame".into());
    }
    if summary.capture_calls != 1 || summary.encrypted_blob_files != 2 {
        return Err("blocked states unexpectedly captured or persisted content".into());
    }

    Ok(json!({
        "schema_version": 1,
        "kind": "thendock.privacy_sentinel",
        "data_origin": "synthetic_fixture",
        "status": "PASS",
        "real_acceptance_claimed": false,
        "original": original,
        "thumbnail": thumbnail,
        "all_black_negative_rejected": all_black_rejected,
        "independent_reopen_after_drop": true,
        "encrypted_at_rest": raw_file_scan.encrypted,
        "structured_metadata_contains_marker": !metadata_clean,
        "ocr_received_only_masked_public_frame": true,
        "paused_lock_unlocked_paused_and_disabled_states_created_no_output": true,
        "rejected_and_uncertain_states_created_no_output": true,
        "files_scanned": raw_file_scan.files_scanned,
        "index_or_log_files_found": raw_file_scan.index_or_log_files,
        "encrypted_blob_files": summary.encrypted_blob_files,
        "capture_calls": summary.capture_calls
    })
    .to_string())
}

fn capture_synthetic_sequence(
    data_dir: &Path,
) -> Result<CaptureSummary, Box<dyn std::error::Error>> {
    let blob_root = data_dir.join("blobs");
    let key_path = data_dir.join("wrapped-key.bin");
    let provider = PassphraseKeyProvider::create_with_config(
        SYNTHETIC_PASSPHRASE,
        PassphraseConfig::fast_for_tests(),
    )?;
    provider.save_wrapped(&key_path)?;
    provider.unlock(SYNTHETIC_PASSPHRASE)?;
    let provider: Arc<dyn KeyProvider> = Arc::new(provider);
    let blobs: Arc<dyn BlobStore> = Arc::new(EncryptedBlobStore::new(blob_root.clone(), provider));

    let frame = marker_frame()?;
    let source = Arc::new(SyntheticScreen::new(frame));
    let facts = Arc::new(MutableFacts {
        mode: Mutex::new(FactsMode::Mask),
    });
    let gate = Arc::new(PrivacyPolicyGate::with_source(
        ExclusionPolicy::default(),
        facts.clone(),
    ));
    let sink = Arc::new(MemorySink::default());
    let ocr = Arc::new(OcrSentinel::new());
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let policy = CapturePolicy {
        thumbnail_max_edge: THUMBNAIL_EDGE,
        ..CapturePolicy::default()
    };
    let mut engine = CaptureEngine::new(
        "synthetic-device",
        policy,
        clock,
        source.clone(),
        gate,
        blobs,
        sink.clone(),
    )?
    .with_ocr_input(ocr.clone());

    let masked_window = synthetic_window(Some(masked_bounds()));
    for state in [
        RecordingState::Paused,
        RecordingState::Locked,
        RecordingState::Paused,
    ] {
        let outcome = engine.tick(&CaptureContext {
            recording_state: state,
            active_display_id: Some(DISPLAY_ID.to_owned()),
            windows: vec![masked_window.clone()],
            ..CaptureContext::default()
        })?;
        require_skipped(&outcome)?;
        if source.capture_calls() != 0 {
            return Err("paused/locked/unlocked-paused state captured a frame".into());
        }
    }

    let captured = engine.tick(&active_context(vec![masked_window.clone()]))?;
    let evidence = match captured.events.as_slice() {
        [CaptureEvent::Captured { evidence, .. }] => evidence.clone(),
        other => return Err(format!("expected one masked capture, got {other:?}").into()),
    };
    if source.capture_calls() != 1 {
        return Err("active masked capture did not call the synthetic source once".into());
    }
    let blob_files = recursive_files(&blob_root)?.len();
    if blob_files != 2 {
        return Err("masked capture did not create exactly original and thumbnail blobs".into());
    }
    let ocr_accepted_after_capture = ocr.accepted_masked_frames.load(Ordering::SeqCst);

    facts.set(FactsMode::Excluded);
    let excluded = engine.tick(&active_context(vec![masked_window.clone()]))?;
    require_skipped(&excluded)?;

    facts.set(FactsMode::Uncertain);
    let uncertain = engine.tick(&active_context(vec![synthetic_window(None)]))?;
    require_skipped(&uncertain)?;

    facts.set(FactsMode::Mask);
    engine.disable_display(DISPLAY_ID)?;
    let disabled = engine.tick(&active_context(vec![masked_window]))?;
    if !disabled.events.is_empty() {
        return Err("disabled display unexpectedly produced a capture event".into());
    }

    if source.capture_calls() != 1
        || recursive_files(&blob_root)?.len() != 2
        || ocr.accepted_masked_frames.load(Ordering::SeqCst) != 1
    {
        return Err("rejected, uncertain, or disabled state changed captured outputs".into());
    }
    if ocr.private_marker_seen.load(Ordering::SeqCst) != 0
        || ocr.all_black_seen.load(Ordering::SeqCst) != 0
    {
        return Err("OCR boundary observed an unsafe frame".into());
    }

    let state = sink.state.lock().expect("sink lock");
    let metadata_json = serde_json::to_vec(&(&state.evidence, &state.gaps))?;
    drop(state);
    drop(engine);
    Ok(CaptureSummary {
        evidence,
        metadata_json,
        capture_calls: source.capture_calls(),
        encrypted_blob_files: blob_files,
        ocr_accepted: ocr_accepted_after_capture,
        ocr_private_seen: ocr.private_marker_seen.load(Ordering::SeqCst),
        ocr_all_black_seen: ocr.all_black_seen.load(Ordering::SeqCst),
    })
}

fn reopen_blob(data_dir: &Path, blob_id: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let provider = PassphraseKeyProvider::load_from_file(&data_dir.join("wrapped-key.bin"))?;
    provider.unlock(SYNTHETIC_PASSPHRASE)?;
    let keys: Arc<dyn KeyProvider> = Arc::new(provider);
    let blobs = EncryptedBlobStore::new(data_dir.join("blobs"), keys);
    Ok(blobs.get(blob_id)?)
}

fn marker_frame() -> CoreResult<RawFrame> {
    let mut rgba = vec![0_u8; FRAME_WIDTH as usize * FRAME_HEIGHT as usize * 4];
    for y in 0..FRAME_HEIGHT {
        for x in 0..FRAME_WIDTH {
            let offset = ((y as usize * FRAME_WIDTH as usize) + x as usize) * 4;
            let color = if contains(MASK_REGION, x, y) {
                SENSITIVE_MARKER
            } else {
                PUBLIC_MARKER
            };
            rgba[offset..offset + 4].copy_from_slice(&color);
        }
    }
    RawFrame::new(FRAME_WIDTH, FRAME_HEIGHT, rgba)
}

fn synthetic_window(bounds: Option<WindowBounds>) -> WindowSnapshot {
    WindowSnapshot {
        app: "browser".to_owned(),
        title: Some(format!("Synthetic payment sentinel {PRIVATE_TAG}")),
        stable_id: Some(format!("synthetic-window-{PRIVATE_TAG}")),
        pid: Some(42),
        focused: true,
        minimized: false,
        visible: true,
        bounds,
        virtual_desktop: Some("synthetic-desktop".to_owned()),
        restore: None,
    }
}

fn masked_bounds() -> WindowBounds {
    WindowBounds {
        x: DISPLAY_X + MASK_REGION.x as i32,
        y: MASK_REGION.y as i32,
        width: MASK_REGION.width,
        height: MASK_REGION.height,
    }
}

fn active_context(windows: Vec<WindowSnapshot>) -> CaptureContext {
    CaptureContext {
        recording_state: RecordingState::Active,
        active_display_id: Some(DISPLAY_ID.to_owned()),
        windows,
        ..CaptureContext::default()
    }
}

fn require_skipped(outcome: &CaptureOutcome) -> Result<(), Box<dyn std::error::Error>> {
    if matches!(outcome.events.as_slice(), [CaptureEvent::Skipped { .. }]) {
        Ok(())
    } else {
        Err(format!("expected one skipped event, got {outcome:?}").into())
    }
}

fn verify_png(
    bytes: &[u8],
    expected_width: u32,
    expected_height: u32,
    mask: Region,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("decrypted blob is not a PNG".into());
    }
    let decoder = png::Decoder::new(Cursor::new(bytes));
    let mut reader = decoder.read_info()?;
    let mut buffer = vec![0_u8; reader.output_buffer_size().ok_or("PNG size overflow")?];
    let info = reader.next_frame(&mut buffer)?;
    if info.width != expected_width || info.height != expected_height {
        return Err(format!(
            "unexpected PNG dimensions {}x{}, expected {expected_width}x{expected_height}",
            info.width, info.height
        )
        .into());
    }
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return Err("PNG is not 8-bit RGBA".into());
    }
    buffer.truncate(info.buffer_size());
    verify_rgba(&buffer, info.width, info.height, mask)
}

fn verify_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
    mask: Region,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    if rgba.len() != width as usize * height as usize * 4 {
        return Err("decoded RGBA has an unexpected length".into());
    }
    let (sensitive_masked, public_preserved) = classify_rgba(rgba, width, height, mask)?;
    if sensitive_masked != mask_pixel_count(mask) {
        return Err("sensitive region contains a non-mask pixel".into());
    }
    let expected_public = width as usize * height as usize - mask_pixel_count(mask);
    if public_preserved != expected_public {
        return Err("public region was black, altered, or contained a sentinel pixel".into());
    }
    Ok(json!({
        "width": width,
        "height": height,
        "sensitive_region_fully_masked": true,
        "public_region_preserved": true,
        "public_non_black_pixels": public_preserved,
        "sensitive_mask_pixels": sensitive_masked
    }))
}

fn classify_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
    mask: Region,
) -> Result<(usize, usize), Box<dyn std::error::Error>> {
    if rgba.len() != width as usize * height as usize * 4 {
        return Err("RGBA length mismatch".into());
    }
    let mut sensitive_masked = 0;
    let mut public_preserved = 0;
    let pixels = width as usize * height as usize;
    if rgba.len() != pixels * 4 {
        return Err("RGBA length mismatch".into());
    }
    for (index, pixel) in rgba.chunks_exact(4).enumerate() {
        let x = index as u32 % width;
        let y = index as u32 / width;
        if contains(mask, x, y) {
            if pixel == MASK_PIXEL {
                sensitive_masked += 1;
            }
        } else if pixel == PUBLIC_MARKER {
            public_preserved += 1;
        }
    }
    Ok((sensitive_masked, public_preserved))
}

fn contains(region: Region, x: u32, y: u32) -> bool {
    (region.x..region.x + region.width).contains(&x)
        && (region.y..region.y + region.height).contains(&y)
}

fn prepare_empty_directory(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if path.exists() {
        if !path.is_dir() || fs::read_dir(path)?.next().is_some() {
            return Err("data directory must not exist or must be empty".into());
        }
    } else {
        fs::create_dir_all(path)?;
    }
    Ok(())
}

struct RawScan {
    encrypted: bool,
    files_scanned: usize,
    index_or_log_files: usize,
}

fn scan_raw_outputs(root: &Path) -> Result<RawScan, Box<dyn std::error::Error>> {
    let files = recursive_files(root)?;
    let expected_key = root.join("wrapped-key.bin");
    let blob_root = root.join("blobs");
    let unexpected = files
        .iter()
        .filter(|path| *path != &expected_key && !path.starts_with(&blob_root))
        .count();
    if files.len() != 3 || unexpected != 0 {
        return Err("sentinel root contains an unexpected output or log file".into());
    }
    let mut encrypted = true;
    let mut index_or_log_files = 0;
    for path in &files {
        let bytes = fs::read(path)?;
        if !lacks_markers(&bytes)
            || bytes
                .windows(8)
                .any(|window| window == b"\x89PNG\r\n\x1a\n")
        {
            encrypted = false;
        }
        if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".log") || lower.ends_with(".db") || lower.ends_with(".sqlite") {
                index_or_log_files += 1;
            }
        }
    }
    if !encrypted || index_or_log_files != 0 {
        return Err(
            "plaintext or an unexpected index/log file appeared under the sentinel root".into(),
        );
    }
    Ok(RawScan {
        encrypted,
        files_scanned: files.len(),
        index_or_log_files,
    })
}

fn recursive_files(root: &Path) -> Result<Vec<PathBuf>, Box<dyn std::error::Error>> {
    let mut files = Vec::new();
    if !root.exists() {
        return Ok(files);
    }
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                return Err("sentinel root contains a symbolic link".into());
            }
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    files.sort();
    Ok(files)
}

fn lacks_markers(bytes: &[u8]) -> bool {
    for marker in [PRIVATE_TAG, PUBLIC_TAG] {
        if bytes
            .windows(marker.len())
            .any(|window| window == marker.as_bytes())
        {
            return false;
        }
    }
    true
}

fn mask_pixel_count(mask: Region) -> usize {
    mask.width as usize * mask.height as usize
}

fn count_region_matching(rgba: &[u8], width: u32, region: Region, expected: [u8; 4]) -> usize {
    let mut count = 0;
    for y in region.y..region.y + region.height {
        for x in region.x..region.x + region.width {
            let offset = ((y as usize * width as usize) + x as usize) * 4;
            if rgba[offset..offset + 4] == expected {
                count += 1;
            }
        }
    }
    count
}
