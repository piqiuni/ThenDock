mod support;

use std::io::Cursor;
use std::sync::{Arc, Mutex};

use support::*;
use tempfile::tempdir;
use thendock_capture::{
    thumbnail_blob_id, CaptureContext, CaptureEngine, CaptureEvent, DisplayPrivacy, MaskRegion,
    OcrInput, PrivacyGate, PrivacyPolicyGate, RawFrame, WindowPrivacyFacts, WindowPrivacySource,
};
use thendock_core::{
    BlobStore, CoreError, CoreResult, DisplayInfo, GapReason, WindowBounds, WindowSnapshot,
};
use thendock_privacy::{
    EncryptedBlobStore, ExclusionPolicy, KeyProvider, PassphraseConfig, PassphraseKeyProvider,
    WindowVisibility,
};

const SENTINEL: [u8; 4] = [0xde, 0xad, 0xbe, 0xef];
const BACKGROUND: [u8; 4] = [0x12, 0x34, 0x56, 0xff];
const MASK: [u8; 4] = [0, 0, 0, 255];
const SENSITIVE_TITLE: &str = "SYNTHETIC PAYMENT CHECKOUT 7d2c";
const SENSITIVE_URL: &str = "https://checkout.example.test/SECRET-URL-6a91";
const SENSITIVE_PATH: &str = r"C:\Synthetic\Secret-KeePass-71.exe";

fn frame_with_sentinel(width: u32, height: u32, region: MaskRegion) -> RawFrame {
    let mut rgba = vec![0_u8; width as usize * height as usize * 4];
    for (index, pixel) in rgba.chunks_exact_mut(4).enumerate() {
        let x = index as u32 % width;
        let y = index as u32 / width;
        let inside = (region.x..region.x + region.width).contains(&x)
            && (region.y..region.y + region.height).contains(&y);
        pixel.copy_from_slice(if inside { &SENTINEL } else { &BACKGROUND });
    }
    RawFrame::new(width, height, rgba).expect("synthetic frame")
}

fn decode_png_rgba(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let decoder = png::Decoder::new(Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("PNG header");
    let mut buffer = vec![0_u8; reader.output_buffer_size().expect("PNG output size")];
    let info = reader.next_frame(&mut buffer).expect("PNG frame");
    assert_eq!(info.color_type, png::ColorType::Rgba);
    buffer.truncate(info.buffer_size());
    (info.width, info.height, buffer)
}

fn assert_no_sentinel(rgba: &[u8]) {
    assert!(rgba.chunks_exact(4).all(|pixel| pixel != SENTINEL));
}

fn assert_bytes_lack(bytes: &[u8], needle: &[u8]) {
    assert!(!bytes.windows(needle.len()).any(|part| part == needle));
}

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let offset = (y as usize * width as usize + x as usize) * 4;
    rgba[offset..offset + 4].try_into().expect("RGBA pixel")
}

#[derive(Debug, Clone, Default)]
struct TestFacts {
    website: Option<String>,
    visibility: Option<WindowVisibility>,
    bounds: Option<WindowBounds>,
}

struct FixedFactsSource(TestFacts);

impl WindowPrivacySource for FixedFactsSource {
    fn facts(
        &self,
        _display: &DisplayInfo,
        _window: &WindowSnapshot,
    ) -> CoreResult<WindowPrivacyFacts> {
        Ok(WindowPrivacyFacts {
            website: self.0.website.clone(),
            visibility: self.0.visibility.clone(),
            bounds: self.0.bounds,
        })
    }
}

struct FailingFactsSource;

impl WindowPrivacySource for FailingFactsSource {
    fn facts(
        &self,
        _display: &DisplayInfo,
        _window: &WindowSnapshot,
    ) -> CoreResult<WindowPrivacyFacts> {
        Err(CoreError::Unavailable(
            "synthetic privacy facts failure".into(),
        ))
    }
}

struct DualDisplayFactsSource {
    right_visibility: Mutex<WindowVisibility>,
}

impl WindowPrivacySource for DualDisplayFactsSource {
    fn facts(
        &self,
        _display: &DisplayInfo,
        window: &WindowSnapshot,
    ) -> CoreResult<WindowPrivacyFacts> {
        let visibility = match window.stable_id.as_deref() {
            Some("window-left-sensitive") => WindowVisibility::Visible {
                display_ids: vec!["left".into()],
                masking_reliable: true,
            },
            Some("window-right-sensitive") => {
                let right = self
                    .right_visibility
                    .lock()
                    .expect("right visibility lock")
                    .clone();
                if right == WindowVisibility::Unknown {
                    // An unknown sensitive window blocks every display.
                    WindowVisibility::Unknown
                } else {
                    right
                }
            }
            _ => WindowVisibility::Hidden,
        };
        Ok(WindowPrivacyFacts {
            visibility: Some(visibility),
            ..WindowPrivacyFacts::default()
        })
    }
}

#[derive(Default)]
struct RecordingOcr {
    frames: Mutex<Vec<(String, RawFrame)>>,
}

impl OcrInput for RecordingOcr {
    fn submit(&self, display_id: &str, frame: &RawFrame) -> CoreResult<()> {
        self.frames
            .lock()
            .expect("OCR lock")
            .push((display_id.to_owned(), frame.clone()));
        Ok(())
    }
}

fn encrypted_store(root: &std::path::Path) -> Arc<dyn BlobStore> {
    let passphrase = "synthetic capture privacy passphrase";
    let provider = Arc::new(
        PassphraseKeyProvider::create_with_config(passphrase, PassphraseConfig::fast_for_tests())
            .expect("synthetic key provider"),
    );
    provider.unlock(passphrase).expect("unlock synthetic key");
    let keys: Arc<dyn KeyProvider> = provider;
    Arc::new(EncryptedBlobStore::new(root.to_path_buf(), keys))
}

fn blob_file_count(root: &std::path::Path) -> usize {
    if !root.exists() {
        return 0;
    }
    std::fs::read_dir(root).expect("blob directory").count()
}

fn sensitive_window(bounds: Option<WindowBounds>) -> WindowSnapshot {
    let mut window = window("browser", SENSITIVE_TITLE, bounds);
    window.stable_id = Some("window-sensitive-e2e".into());
    window
}

struct FixedGate(DisplayPrivacy);

impl PrivacyGate for FixedGate {
    fn evaluate(&self, _display: &DisplayInfo, _windows: &[WindowSnapshot]) -> DisplayPrivacy {
        self.0.clone()
    }
}

struct FailingOcr;

impl OcrInput for FailingOcr {
    fn submit(&self, _display_id: &str, _frame: &RawFrame) -> CoreResult<()> {
        Err(CoreError::Unavailable("synthetic OCR failure".into()))
    }
}

#[test]
fn production_adapter_masks_sentinel_before_all_outputs() {
    let directory = tempdir().expect("temp dir");
    let blob_root = directory.path().join("blobs");
    let blobs = encrypted_store(&blob_root);
    let displays = vec![display("left", true, 0)];
    let region = MaskRegion::new(8, 4, 40, 24);
    let source = Arc::new(MockSource::new(displays.clone()));
    source.set_frame("left", frame_with_sentinel(64, 32, region));

    let facts = TestFacts {
        website: Some(SENSITIVE_URL.into()),
        ..TestFacts::default()
    };
    let gate = Arc::new(PrivacyPolicyGate::with_source(
        ExclusionPolicy::default(),
        Arc::new(FixedFactsSource(facts)),
    ));
    let mut sensitive = sensitive_window(Some(WindowBounds {
        x: region.x as i32,
        y: region.y as i32,
        width: region.width,
        height: region.height,
    }));
    sensitive.stable_id = Some(format!("exe:{SENSITIVE_PATH}"));
    assert_eq!(
        gate.evaluate(&displays[0], std::slice::from_ref(&sensitive)),
        DisplayPrivacy::Mask(vec![region])
    );

    let sink = Arc::new(MemorySink::default());
    let ocr = Arc::new(RecordingOcr::default());
    let mut engine = CaptureEngine::new(
        "device-test",
        test_policy(),
        Arc::new(TestClock::new()),
        source,
        gate,
        blobs.clone(),
        sink.clone(),
    )
    .expect("capture engine")
    .with_ocr_input(ocr.clone());
    let context = CaptureContext {
        active_display_id: Some("left".into()),
        windows: vec![sensitive],
        ..CaptureContext::default()
    };
    let outcome = engine.tick(&context).expect("capture tick");
    let evidence = match record_for(&outcome, "left") {
        Some(CaptureEvent::Captured { evidence, .. }) => evidence.clone(),
        other => panic!("expected captured masked frame, got {other:?}"),
    };
    assert_eq!((evidence.width, evidence.height), (64, 32));
    assert_eq!(evidence.ocr_text, None);

    let main_id = evidence.blob_id.clone();
    let thumb_id = thumbnail_blob_id(&main_id);
    let main_png = blobs.get(&main_id).expect("decrypt main PNG");
    let thumb_png = blobs.get(&thumb_id).expect("decrypt thumb PNG");
    assert!(main_png.starts_with(PNG_SIGNATURE));
    assert!(thumb_png.starts_with(PNG_SIGNATURE));
    let (main_width, main_height, main_rgba) = decode_png_rgba(&main_png);
    assert_eq!((main_width, main_height), (64, 32));
    assert_no_sentinel(&main_rgba);
    assert_eq!(pixel_at(&main_rgba, 64, 8, 4), MASK);
    assert_eq!(pixel_at(&main_rgba, 64, 47, 27), MASK);
    assert_eq!(pixel_at(&main_rgba, 64, 7, 4), BACKGROUND);
    assert_eq!(pixel_at(&main_rgba, 64, 48, 28), BACKGROUND);

    let (thumb_width, thumb_height, thumb_rgba) = decode_png_rgba(&thumb_png);
    assert_eq!((thumb_width, thumb_height), (16, 8));
    assert_no_sentinel(&thumb_rgba);
    assert_eq!(pixel_at(&thumb_rgba, 16, 4, 3), MASK);
    assert_bytes_lack(&main_png, &SENTINEL);
    assert_bytes_lack(&thumb_png, &SENTINEL);

    let mut disk_files = 0;
    for entry in std::fs::read_dir(&blob_root).expect("blob directory") {
        disk_files += 1;
        let bytes = std::fs::read(entry.expect("blob entry").path()).expect("blob bytes");
        assert_bytes_lack(&bytes, &SENTINEL);
        assert_bytes_lack(&bytes, SENSITIVE_URL.as_bytes());
        assert_bytes_lack(&bytes, SENSITIVE_TITLE.as_bytes());
    }
    assert_eq!(disk_files, 2);

    let ocr_frames = ocr.frames.lock().expect("OCR lock");
    assert_eq!(ocr_frames.len(), 1);
    assert_eq!(ocr_frames[0].0, "left");
    assert_no_sentinel(&ocr_frames[0].1.rgba);
    assert_eq!(pixel_at(&ocr_frames[0].1.rgba, 64, 8, 4), MASK);
    drop(ocr_frames);

    let diagnostics =
        serde_json::to_string(&(sink.gaps(), sink.evidence_rows())).expect("serialize diagnostics");
    for secret in [
        SENSITIVE_TITLE,
        SENSITIVE_URL,
        SENSITIVE_PATH,
        "window-sensitive-e2e",
    ] {
        assert!(!diagnostics.contains(secret));
    }
}

fn assert_safe_gap_json(safe_json: &str) {
    for secret in [
        SENSITIVE_TITLE,
        SENSITIVE_URL,
        SENSITIVE_PATH,
        "window-sensitive-e2e",
    ] {
        assert!(!safe_json.contains(secret));
    }
}

#[test]
fn excluded_and_uncertain_decisions_write_no_blobs() {
    let directory = tempdir().expect("temp dir");
    let region = MaskRegion::new(8, 4, 40, 24);
    let bounds = WindowBounds {
        x: region.x as i32,
        y: region.y as i32,
        width: region.width,
        height: region.height,
    };

    let excluded_root = directory.path().join("excluded");
    let excluded_blobs = encrypted_store(&excluded_root);
    let display = display("left", true, 0);
    let excluded_source = Arc::new(MockSource::new(vec![display.clone()]));
    excluded_source.set_frame("left", frame_with_sentinel(64, 32, region));
    let excluded_facts = TestFacts {
        visibility: Some(WindowVisibility::Visible {
            display_ids: vec!["left".into()],
            masking_reliable: false,
        }),
        ..TestFacts::default()
    };
    let excluded_gate = Arc::new(PrivacyPolicyGate::with_source(
        ExclusionPolicy::default(),
        Arc::new(FixedFactsSource(excluded_facts)),
    ));
    let sensitive = sensitive_window(Some(bounds));
    assert_eq!(
        excluded_gate.evaluate(&display, std::slice::from_ref(&sensitive)),
        DisplayPrivacy::Excluded
    );
    let excluded_sink = Arc::new(MemorySink::default());
    let excluded_ocr = Arc::new(RecordingOcr::default());
    let mut excluded_engine = CaptureEngine::new(
        "device-test",
        test_policy(),
        Arc::new(TestClock::new()),
        excluded_source.clone(),
        excluded_gate,
        excluded_blobs,
        excluded_sink.clone(),
    )
    .expect("capture engine")
    .with_ocr_input(excluded_ocr.clone());
    let excluded = excluded_engine
        .tick(&CaptureContext {
            active_display_id: Some("left".into()),
            windows: vec![sensitive],
            ..CaptureContext::default()
        })
        .expect("excluded tick");
    assert!(matches!(
        record_for(&excluded, "left"),
        Some(CaptureEvent::Skipped {
            reason: GapReason::PrivacyExcluded,
            ..
        })
    ));
    assert_eq!(excluded_source.capture_calls("left"), 0);
    assert_eq!(blob_file_count(&excluded_root), 0);
    assert!(excluded_sink.evidence_rows().is_empty());
    assert!(excluded_ocr.frames.lock().expect("OCR lock").is_empty());
    let gaps = excluded_sink.gaps();
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].detail.as_deref(), Some("privacy_excluded"));
    assert_safe_gap_json(&serde_json::to_string(&gaps).expect("serialize gaps"));

    let uncertain_root = directory.path().join("uncertain");
    let uncertain_blobs = encrypted_store(&uncertain_root);
    let uncertain_source = Arc::new(MockSource::new(vec![display.clone()]));
    uncertain_source.set_frame("left", frame_with_sentinel(64, 32, region));
    let uncertain_gate = Arc::new(PrivacyPolicyGate::new(ExclusionPolicy::default()));
    let unknown_bounds = sensitive_window(None);
    assert_eq!(
        uncertain_gate.evaluate(&display, std::slice::from_ref(&unknown_bounds)),
        DisplayPrivacy::Uncertain
    );
    let uncertain_sink = Arc::new(MemorySink::default());
    let uncertain_ocr = Arc::new(RecordingOcr::default());
    let mut uncertain_engine = CaptureEngine::new(
        "device-test",
        test_policy(),
        Arc::new(TestClock::new()),
        uncertain_source.clone(),
        uncertain_gate,
        uncertain_blobs,
        uncertain_sink.clone(),
    )
    .expect("capture engine")
    .with_ocr_input(uncertain_ocr.clone());
    let uncertain = uncertain_engine
        .tick(&CaptureContext {
            active_display_id: Some("left".into()),
            windows: vec![unknown_bounds],
            ..CaptureContext::default()
        })
        .expect("uncertain tick");
    assert!(matches!(
        record_for(&uncertain, "left"),
        Some(CaptureEvent::Skipped {
            reason: GapReason::PrivacyUncertain,
            ..
        })
    ));
    assert_eq!(uncertain_source.capture_calls("left"), 0);
    assert_eq!(blob_file_count(&uncertain_root), 0);
    assert!(uncertain_sink.evidence_rows().is_empty());
    assert!(uncertain_ocr.frames.lock().expect("OCR lock").is_empty());
    let gaps = uncertain_sink.gaps();
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].detail.as_deref(), Some("privacy_masking_uncertain"));
    assert_safe_gap_json(&serde_json::to_string(&gaps).expect("serialize gaps"));
}

#[test]
fn production_adapter_consumes_process_title_website_and_occlusion_rules() {
    let display = display("left", true, 0);
    let bounds = Some(WindowBounds {
        x: 8,
        y: 4,
        width: 40,
        height: 24,
    });
    let expected = DisplayPrivacy::Mask(vec![MaskRegion::new(8, 4, 40, 24)]);
    let policy = ExclusionPolicy::default();
    let snapshot_gate = PrivacyPolicyGate::new(policy.clone());

    let mut process_window = window("opaque", "neutral title", bounds);
    process_window.stable_id = Some(format!("exe:{SENSITIVE_PATH}"));
    assert_eq!(
        snapshot_gate.evaluate(&display, &[process_window]),
        expected
    );

    let title_window = window("browser", "Synthetic - InPrivate", bounds);
    assert_eq!(snapshot_gate.evaluate(&display, &[title_window]), expected);

    let website_gate = PrivacyPolicyGate::with_source(
        policy.clone(),
        Arc::new(FixedFactsSource(TestFacts {
            website: Some(SENSITIVE_URL.into()),
            ..TestFacts::default()
        })),
    );
    let website_window = window("browser", "neutral title", bounds);
    assert_eq!(website_gate.evaluate(&display, &[website_window]), expected);

    let mut hidden = window("browser", "InPrivate", bounds);
    hidden.visible = false;
    assert_eq!(
        snapshot_gate.evaluate(&display, &[hidden]),
        DisplayPrivacy::Allowed
    );
    let mut minimized = window("browser", "InPrivate", bounds);
    minimized.minimized = true;
    assert_eq!(
        snapshot_gate.evaluate(&display, &[minimized]),
        DisplayPrivacy::Allowed
    );

    let unreliable_gate = PrivacyPolicyGate::with_source(
        policy.clone(),
        Arc::new(FixedFactsSource(TestFacts {
            visibility: Some(WindowVisibility::Visible {
                display_ids: vec!["left".into()],
                masking_reliable: false,
            }),
            ..TestFacts::default()
        })),
    );
    assert_eq!(
        unreliable_gate.evaluate(&display, &[window("browser", "InPrivate", bounds)]),
        DisplayPrivacy::Excluded
    );

    let unknown_gate = PrivacyPolicyGate::with_source(
        policy,
        Arc::new(FixedFactsSource(TestFacts {
            visibility: Some(WindowVisibility::Unknown),
            ..TestFacts::default()
        })),
    );
    assert_eq!(
        unknown_gate.evaluate(&display, &[window("browser", "InPrivate", bounds)]),
        DisplayPrivacy::Uncertain
    );

    let partial = window(
        "browser",
        "InPrivate",
        Some(WindowBounds {
            x: 50,
            y: -2,
            width: 30,
            height: 10,
        }),
    );
    assert_eq!(
        snapshot_gate.evaluate(&display, &[partial]),
        DisplayPrivacy::Mask(vec![MaskRegion::new(50, 0, 14, 8)])
    );

    let other_display = window(
        "browser",
        "InPrivate",
        Some(WindowBounds {
            x: 140,
            y: 4,
            width: 20,
            height: 20,
        }),
    );
    assert_eq!(
        snapshot_gate.evaluate(&display, &[other_display]),
        DisplayPrivacy::Allowed
    );

    let right_display = support::display("right", false, 128);
    let clipped_secondary = window(
        "browser",
        "InPrivate",
        Some(WindowBounds {
            x: 150,
            y: 8,
            width: 60,
            height: 16,
        }),
    );
    assert_eq!(
        snapshot_gate.evaluate(&right_display, &[clipped_secondary]),
        DisplayPrivacy::Mask(vec![MaskRegion::new(22, 8, 42, 16)])
    );

    let negative_display = support::display("negative", false, -128);
    let negative_window = window(
        "browser",
        "InPrivate",
        Some(WindowBounds {
            x: -150,
            y: 0,
            width: 40,
            height: 10,
        }),
    );
    assert_eq!(
        snapshot_gate.evaluate(&negative_display, &[negative_window]),
        DisplayPrivacy::Mask(vec![MaskRegion::new(0, 0, 18, 10)])
    );

    let conflicting_gate = PrivacyPolicyGate::with_source(
        ExclusionPolicy::default(),
        Arc::new(FixedFactsSource(TestFacts {
            visibility: Some(WindowVisibility::Visible {
                display_ids: vec!["right".into()],
                masking_reliable: true,
            }),
            ..TestFacts::default()
        })),
    );
    assert_eq!(
        conflicting_gate.evaluate(&display, &[window("browser", "InPrivate", bounds)]),
        DisplayPrivacy::Uncertain
    );

    let conflicting_bounds = PrivacyPolicyGate::with_source(
        ExclusionPolicy::default(),
        Arc::new(FixedFactsSource(TestFacts {
            bounds: Some(WindowBounds {
                x: 20,
                y: 4,
                width: 10,
                height: 10,
            }),
            ..TestFacts::default()
        })),
    );
    assert_eq!(
        conflicting_bounds.evaluate(&display, &[window("browser", "InPrivate", bounds)]),
        DisplayPrivacy::Uncertain
    );
}

#[test]
fn invalid_masks_and_coordinate_mismatch_fail_closed() {
    let directory = tempdir().expect("temp dir");
    let invalid_masks = [
        DisplayPrivacy::Mask(Vec::new()),
        DisplayPrivacy::Mask(vec![MaskRegion::new(64, 0, 1, 1)]),
        DisplayPrivacy::Mask(vec![MaskRegion::new(0, 0, 0, 1)]),
    ];
    for (index, decision) in invalid_masks.into_iter().enumerate() {
        let root = directory.path().join(format!("invalid-{index}"));
        let blobs = encrypted_store(&root);
        let source = Arc::new(MockSource::new(vec![display("left", true, 0)]));
        source.set_frame(
            "left",
            frame_with_sentinel(64, 32, MaskRegion::new(0, 0, 64, 32)),
        );
        let sink = Arc::new(MemorySink::default());
        let mut engine = CaptureEngine::new(
            "device-test",
            test_policy(),
            Arc::new(TestClock::new()),
            source.clone(),
            Arc::new(FixedGate(decision)),
            blobs,
            sink.clone(),
        )
        .expect("capture engine");
        let outcome = engine
            .tick(&CaptureContext::active("left"))
            .expect("invalid mask tick");
        assert!(matches!(
            record_for(&outcome, "left"),
            Some(CaptureEvent::Skipped {
                reason: GapReason::PrivacyUncertain,
                ..
            })
        ));
        assert_eq!(source.capture_calls("left"), 0);
        assert_eq!(blob_file_count(&root), 0);
        assert!(sink.evidence_rows().is_empty());
        assert_eq!(
            sink.gaps()[0].detail.as_deref(),
            Some("privacy_masking_uncertain")
        );
    }

    let root = directory.path().join("wrong-frame");
    let blobs = encrypted_store(&root);
    let source = Arc::new(MockSource::new(vec![display("left", true, 0)]));
    source.set_frame(
        "left",
        frame_with_sentinel(32, 16, MaskRegion::new(0, 0, 32, 16)),
    );
    let sink = Arc::new(MemorySink::default());
    let mut engine = CaptureEngine::new(
        "device-test",
        test_policy(),
        Arc::new(TestClock::new()),
        source.clone(),
        Arc::new(FixedGate(DisplayPrivacy::Mask(vec![MaskRegion::new(
            4, 4, 8, 8,
        )]))),
        blobs,
        sink.clone(),
    )
    .expect("capture engine");
    let outcome = engine
        .tick(&CaptureContext::active("left"))
        .expect("mismatched frame tick");
    assert!(matches!(
        record_for(&outcome, "left"),
        Some(CaptureEvent::Skipped {
            reason: GapReason::PrivacyUncertain,
            ..
        })
    ));
    assert_eq!(source.capture_calls("left"), 1);
    assert_eq!(blob_file_count(&root), 0);
    assert!(sink.evidence_rows().is_empty());
}

#[test]
fn ocr_failure_before_persistence_writes_no_blob() {
    let directory = tempdir().expect("temp dir");
    let root = directory.path().join("ocr-failure");
    let blobs = encrypted_store(&root);
    let source = Arc::new(MockSource::new(vec![display("left", true, 0)]));
    source.set_frame(
        "left",
        frame_with_sentinel(64, 32, MaskRegion::new(0, 0, 64, 32)),
    );
    let sink = Arc::new(MemorySink::default());
    let mut engine = CaptureEngine::new(
        "device-test",
        test_policy(),
        Arc::new(TestClock::new()),
        source,
        Arc::new(FixedGate(DisplayPrivacy::Allowed)),
        blobs,
        sink.clone(),
    )
    .expect("capture engine")
    .with_ocr_input(Arc::new(FailingOcr));
    let outcome = engine
        .tick(&CaptureContext::active("left"))
        .expect("OCR failure tick");
    assert!(matches!(
        record_for(&outcome, "left"),
        Some(CaptureEvent::Failed { .. })
    ));
    assert_eq!(blob_file_count(&root), 0);
    assert!(sink.evidence_rows().is_empty());
    assert_eq!(sink.gaps()[0].detail.as_deref(), Some("capture_failed"));
}

#[test]
fn unreliable_secondary_display_is_skipped_as_a_whole() {
    let directory = tempdir().expect("temp dir");
    let root = directory.path().join("secondary");
    let blobs = encrypted_store(&root);
    let displays = vec![display("left", true, 0), display("right", false, 128)];
    let source = Arc::new(MockSource::new(displays));
    source.set_frame(
        "left",
        RawFrame::solid(64, 32, BACKGROUND).expect("left frame"),
    );
    source.set_frame(
        "right",
        frame_with_sentinel(64, 32, MaskRegion::new(12, 4, 30, 24)),
    );
    let facts = TestFacts {
        visibility: Some(WindowVisibility::Visible {
            display_ids: vec!["right".into()],
            masking_reliable: false,
        }),
        ..TestFacts::default()
    };
    let gate = Arc::new(PrivacyPolicyGate::with_source(
        ExclusionPolicy::default(),
        Arc::new(FixedFactsSource(facts)),
    ));
    let sink = Arc::new(MemorySink::default());
    let mut engine = CaptureEngine::new(
        "device-test",
        test_policy(),
        Arc::new(TestClock::new()),
        source.clone(),
        gate,
        blobs,
        sink.clone(),
    )
    .expect("capture engine");
    let sensitive = window(
        "browser",
        "Synthetic - InPrivate",
        Some(WindowBounds {
            x: 140,
            y: 4,
            width: 30,
            height: 24,
        }),
    );
    let outcome = engine
        .tick(&CaptureContext {
            active_display_id: Some("left".into()),
            windows: vec![sensitive],
            ..CaptureContext::default()
        })
        .expect("secondary display tick");
    assert!(matches!(
        record_for(&outcome, "left"),
        Some(CaptureEvent::Captured { .. })
    ));
    assert!(matches!(
        record_for(&outcome, "right"),
        Some(CaptureEvent::Skipped {
            reason: GapReason::PrivacyExcluded,
            ..
        })
    ));
    assert_eq!(source.capture_calls("right"), 0);
    assert!(sink.evidence_for_display("right").is_empty());
    assert_eq!(blob_file_count(&root), 2);
    let gaps = sink.gaps();
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].detail.as_deref(), Some("privacy_excluded"));
}

#[test]
fn privacy_facts_failure_fails_closed() {
    let display = support::display("left", true, 0);
    let gate =
        PrivacyPolicyGate::with_source(ExclusionPolicy::default(), Arc::new(FailingFactsSource));
    let benign = window(
        "editor",
        "Synthetic architecture notes",
        Some(WindowBounds {
            x: 0,
            y: 0,
            width: 20,
            height: 20,
        }),
    );
    assert_eq!(
        gate.evaluate(&display, &[benign]),
        DisplayPrivacy::Uncertain
    );
}

#[test]
fn dual_display_switching_lock_pause_and_unknown_never_leak_derivatives() {
    let directory = tempdir().expect("temp dir");
    let blob_root = directory.path().join("sequence-blobs");
    let blobs = encrypted_store(&blob_root);
    let left_region = MaskRegion::new(8, 4, 40, 24);
    let right_region = MaskRegion::new(12, 4, 30, 24);
    let source = Arc::new(MockSource::new(vec![
        display("left", true, 0),
        display("right", false, 128),
    ]));
    source.set_frame("left", frame_with_sentinel(64, 32, left_region));
    source.set_frame("right", frame_with_sentinel(64, 32, right_region));

    let visibility = Arc::new(DualDisplayFactsSource {
        right_visibility: Mutex::new(WindowVisibility::Visible {
            display_ids: vec!["right".into()],
            masking_reliable: true,
        }),
    });
    let gate = Arc::new(PrivacyPolicyGate::with_source(
        ExclusionPolicy::default(),
        visibility.clone(),
    ));
    let sink = Arc::new(MemorySink::default());
    let ocr = Arc::new(RecordingOcr::default());
    let clock = Arc::new(TestClock::new());
    let mut engine = CaptureEngine::new(
        "device-sequence",
        test_policy(),
        clock.clone(),
        source.clone(),
        gate,
        blobs.clone(),
        sink.clone(),
    )
    .expect("capture engine")
    .with_ocr_input(ocr.clone());

    let mut left_window = sensitive_window(Some(WindowBounds {
        x: left_region.x as i32,
        y: left_region.y as i32,
        width: left_region.width,
        height: left_region.height,
    }));
    left_window.stable_id = Some("window-left-sensitive".into());
    let mut right_window = sensitive_window(Some(WindowBounds {
        x: 128 + right_region.x as i32,
        y: right_region.y as i32,
        width: right_region.width,
        height: right_region.height,
    }));
    right_window.stable_id = Some("window-right-sensitive".into());

    let first = engine
        .tick(&CaptureContext {
            recording_state: thendock_core::RecordingState::Active,
            active_display_id: Some("left".into()),
            windows: vec![left_window.clone(), right_window.clone()],
            ..CaptureContext::default()
        })
        .expect("masked dual-display tick");
    for display_id in ["left", "right"] {
        assert!(
            matches!(
                record_for(&first, display_id),
                Some(CaptureEvent::Captured { .. })
            ),
            "{display_id}: {first:?}"
        );
    }
    assert_eq!(source.capture_calls("left"), 1);
    assert_eq!(source.capture_calls("right"), 1);
    assert_eq!(sink.evidence_rows().len(), 2);
    assert_eq!(ocr.frames.lock().expect("OCR lock").len(), 2);
    assert_eq!(blob_file_count(&blob_root), 4);

    *visibility.right_visibility.lock().expect("visibility lock") = WindowVisibility::Unknown;
    clock.advance_secs(60);
    let unknown = engine
        .tick(&CaptureContext {
            recording_state: thendock_core::RecordingState::Active,
            active_display_id: Some("left".into()),
            windows: vec![left_window.clone(), right_window.clone()],
            ..CaptureContext::default()
        })
        .expect("unknown privacy state tick");
    for display_id in ["left", "right"] {
        assert!(matches!(
            record_for(&unknown, display_id),
            Some(CaptureEvent::Skipped {
                reason: GapReason::PrivacyUncertain,
                ..
            })
        ));
    }
    assert_eq!(source.capture_calls("left"), 1);
    assert_eq!(source.capture_calls("right"), 1);
    assert_eq!(sink.evidence_rows().len(), 2);
    assert_eq!(ocr.frames.lock().expect("OCR lock").len(), 2);
    assert_eq!(blob_file_count(&blob_root), 4);

    *visibility.right_visibility.lock().expect("visibility lock") = WindowVisibility::Visible {
        display_ids: vec!["right".into()],
        masking_reliable: true,
    };
    let changed_background = [0x33, 0x44, 0x55, 0xff];
    let mut left_changed = frame_with_sentinel(64, 32, left_region);
    let mut right_changed = frame_with_sentinel(64, 32, right_region);
    for pixel in left_changed.rgba.chunks_exact_mut(4) {
        if pixel != &SENTINEL[..] {
            pixel.copy_from_slice(&changed_background);
        }
    }
    for pixel in right_changed.rgba.chunks_exact_mut(4) {
        if pixel != &SENTINEL[..] {
            pixel.copy_from_slice(&changed_background);
        }
    }
    source.set_frame("left", left_changed);
    source.set_frame("right", right_changed);
    clock.advance_secs(60);
    let switched = engine
        .tick(&CaptureContext {
            recording_state: thendock_core::RecordingState::Active,
            active_display_id: Some("right".into()),
            windows: vec![right_window.clone(), left_window.clone()],
            ..CaptureContext::default()
        })
        .expect("rapid active-display switch");
    for display_id in ["left", "right"] {
        assert!(matches!(
            record_for(&switched, display_id),
            Some(CaptureEvent::Captured { .. })
        ));
    }
    assert_eq!(source.capture_calls("left"), 2);
    assert_eq!(source.capture_calls("right"), 2);
    assert_eq!(sink.evidence_rows().len(), 4);
    assert_eq!(ocr.frames.lock().expect("OCR lock").len(), 4);
    assert_eq!(blob_file_count(&blob_root), 8);

    for state in [
        thendock_core::RecordingState::Locked,
        thendock_core::RecordingState::Paused,
    ] {
        clock.advance_secs(60);
        let blocked = engine
            .tick(&CaptureContext {
                recording_state: state,
                active_display_id: Some("right".into()),
                windows: vec![right_window.clone(), left_window.clone()],
                ..CaptureContext::default()
            })
            .expect("blocked capture tick");
        for display_id in ["left", "right"] {
            assert!(matches!(
                record_for(&blocked, display_id),
                Some(CaptureEvent::Skipped { .. })
            ));
        }
    }
    assert_eq!(source.capture_calls("left"), 2);
    assert_eq!(source.capture_calls("right"), 2);
    assert_eq!(sink.evidence_rows().len(), 4);
    assert_eq!(ocr.frames.lock().expect("OCR lock").len(), 4);
    assert_eq!(blob_file_count(&blob_root), 8);

    for evidence in sink.evidence_rows() {
        for id in [
            evidence.blob_id.clone(),
            thumbnail_blob_id(&evidence.blob_id),
        ] {
            let png = blobs.get(&id).expect("decrypt derived PNG");
            assert!(png.starts_with(PNG_SIGNATURE));
            let (_, _, rgba) = decode_png_rgba(&png);
            assert_no_sentinel(&rgba);
            assert_bytes_lack(&png, &SENTINEL);
        }
    }
    for (_, frame) in ocr.frames.lock().expect("OCR lock").iter() {
        assert_no_sentinel(&frame.rgba);
    }
    for entry in std::fs::read_dir(&blob_root).expect("blob directory") {
        let bytes = std::fs::read(entry.expect("blob entry").path()).expect("blob bytes");
        assert_bytes_lack(&bytes, &SENTINEL);
        assert_bytes_lack(&bytes, SENSITIVE_URL.as_bytes());
        assert_bytes_lack(&bytes, SENSITIVE_TITLE.as_bytes());
    }
    let metadata =
        serde_json::to_string(&(sink.evidence_rows(), sink.gaps())).expect("metadata JSON");
    assert_safe_gap_json(&metadata);
}

#[test]
fn independent_sentinel_reopens_encrypted_original_and_thumbnail_without_accepting_all_black() {
    let directory = tempdir().expect("temp dir");
    let blob_root = directory.path().join("reopen-blobs");
    let key_path = directory.path().join("wrapped-key.bin");
    let passphrase = "synthetic independent readback passphrase";
    let provider =
        PassphraseKeyProvider::create_with_config(passphrase, PassphraseConfig::fast_for_tests())
            .expect("synthetic key provider");
    provider
        .save_wrapped(&key_path)
        .expect("persist wrapped synthetic key");
    provider
        .unlock(passphrase)
        .expect("unlock first key provider");
    let keys: Arc<dyn KeyProvider> = Arc::new(provider);
    let blobs: Arc<dyn BlobStore> = Arc::new(EncryptedBlobStore::new(blob_root.clone(), keys));

    let displays = vec![display("left", true, 0)];
    let source = Arc::new(MockSource::new(displays.clone()));
    let region = MaskRegion::new(8, 4, 40, 24);
    source.set_frame("left", frame_with_sentinel(64, 32, region));
    let facts = TestFacts {
        website: Some(SENSITIVE_URL.into()),
        ..TestFacts::default()
    };
    let gate = Arc::new(PrivacyPolicyGate::with_source(
        ExclusionPolicy::default(),
        Arc::new(FixedFactsSource(facts)),
    ));
    let sink = Arc::new(MemorySink::default());
    let ocr = Arc::new(RecordingOcr::default());
    let mut engine = CaptureEngine::new(
        "device-reopen",
        test_policy(),
        Arc::new(TestClock::new()),
        source,
        gate,
        blobs.clone(),
        sink.clone(),
    )
    .expect("capture engine")
    .with_ocr_input(ocr.clone());
    let sensitive = sensitive_window(Some(WindowBounds {
        x: region.x as i32,
        y: region.y as i32,
        width: region.width,
        height: region.height,
    }));
    let outcome = engine
        .tick(&CaptureContext {
            active_display_id: Some("left".into()),
            windows: vec![sensitive],
            ..CaptureContext::default()
        })
        .expect("masked capture");
    let evidence = match record_for(&outcome, "left") {
        Some(CaptureEvent::Captured { evidence, .. }) => evidence.clone(),
        other => panic!("expected one captured evidence row, got {other:?}"),
    };
    let main_id = evidence.blob_id.clone();
    let thumb_id = thumbnail_blob_id(&main_id);
    drop(engine);
    drop(blobs);

    assert_eq!(blob_file_count(&blob_root), 2);
    for entry in std::fs::read_dir(&blob_root).expect("encrypted blob root") {
        let path = entry.expect("blob entry").path();
        let bytes = std::fs::read(path).expect("encrypted blob bytes");
        assert!(!bytes.starts_with(PNG_SIGNATURE));
        assert_bytes_lack(&bytes, SENSITIVE_TITLE.as_bytes());
        assert_bytes_lack(&bytes, SENSITIVE_URL.as_bytes());
        assert_bytes_lack(&bytes, &SENTINEL);
    }

    let reopened_provider =
        PassphraseKeyProvider::load_from_file(&key_path).expect("load wrapped key from disk");
    reopened_provider
        .unlock(passphrase)
        .expect("unlock independent provider");
    let reopened_keys: Arc<dyn KeyProvider> = Arc::new(reopened_provider);
    let reopened = EncryptedBlobStore::new(blob_root, reopened_keys);
    let main_png = reopened
        .get(&main_id)
        .expect("independently decrypt original");
    let thumb_png = reopened
        .get(&thumb_id)
        .expect("independently decrypt thumbnail");

    let (main_width, main_height, main_rgba) = decode_png_rgba(&main_png);
    assert_eq!((main_width, main_height), (64, 32));
    assert_no_sentinel(&main_rgba);
    assert_eq!(pixel_at(&main_rgba, 64, 0, 0), BACKGROUND);
    assert_eq!(pixel_at(&main_rgba, 64, 8, 4), MASK);
    assert_eq!(pixel_at(&main_rgba, 64, 47, 27), MASK);
    assert_eq!(
        main_rgba
            .chunks_exact(4)
            .filter(|pixel| *pixel != MASK)
            .count(),
        64 * 32 - 40 * 24
    );

    let (thumb_width, thumb_height, thumb_rgba) = decode_png_rgba(&thumb_png);
    assert_eq!((thumb_width, thumb_height), (16, 8));
    assert_no_sentinel(&thumb_rgba);
    assert_eq!(pixel_at(&thumb_rgba, 16, 0, 0), BACKGROUND);
    assert_eq!(pixel_at(&thumb_rgba, 16, 2, 1), MASK);
    assert_eq!(pixel_at(&thumb_rgba, 16, 11, 6), MASK);
    assert_eq!(
        thumb_rgba
            .chunks_exact(4)
            .filter(|pixel| *pixel != MASK)
            .count(),
        16 * 8 - 10 * 6
    );

    let mut all_black = vec![0_u8; 16 * 8 * 4];
    for pixel in all_black.chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    assert!(
        all_black.chunks_exact(4).all(|pixel| pixel == MASK),
        "negative fixture must be opaque black"
    );
    assert_eq!(
        all_black
            .chunks_exact(4)
            .filter(|pixel| *pixel == BACKGROUND)
            .count(),
        0,
        "an all-black thumbnail must fail the public-region preservation check"
    );
}

#[test]
fn mixed_dpi_three_display_spanning_sensitive_window_masks_every_display() {
    let displays = [
        DisplayInfo {
            id: "display-primary-175".into(),
            bounds: Some(WindowBounds {
                x: 0,
                y: 0,
                width: 3840,
                height: 2160,
            }),
            scale_factor: Some(1.75),
            primary: true,
        },
        DisplayInfo {
            id: "display-portrait-100".into(),
            bounds: Some(WindowBounds {
                x: 3840,
                y: 603,
                width: 1080,
                height: 1920,
            }),
            scale_factor: Some(1.0),
            primary: false,
        },
        DisplayInfo {
            id: "display-bottom-200".into(),
            bounds: Some(WindowBounds {
                x: 749,
                y: 2160,
                width: 3072,
                height: 1920,
            }),
            scale_factor: Some(2.0),
            primary: false,
        },
    ];
    let gate = PrivacyPolicyGate::new(ExclusionPolicy::with_defaults());
    let spanning = WindowSnapshot {
        app: "KeePassXC".into(),
        title: Some("Synthetic vault".into()),
        stable_id: Some("exe:c:/synthetic/keepassxc.exe".into()),
        pid: Some(77),
        focused: true,
        minimized: false,
        visible: true,
        bounds: Some(WindowBounds {
            x: 3600,
            y: 1960,
            width: 600,
            height: 400,
        }),
        virtual_desktop: None,
        restore: None,
    };

    assert_eq!(
        gate.evaluate(&displays[0], std::slice::from_ref(&spanning)),
        DisplayPrivacy::Mask(vec![MaskRegion::new(3600, 1960, 240, 200)])
    );
    assert_eq!(
        gate.evaluate(&displays[1], std::slice::from_ref(&spanning)),
        DisplayPrivacy::Mask(vec![MaskRegion::new(0, 1357, 360, 400)])
    );
    assert_eq!(
        gate.evaluate(&displays[2], std::slice::from_ref(&spanning)),
        DisplayPrivacy::Mask(vec![MaskRegion::new(2851, 0, 221, 200)])
    );

    // Verify relative mask coordinates stay inside a synthetic scaled-down
    // portrait boundary without sentinel leakage.
    let small_display = DisplayInfo {
        id: "portrait-small".into(),
        bounds: Some(WindowBounds {
            x: 100,
            y: 50,
            width: 40,
            height: 80,
        }),
        scale_factor: Some(1.0),
        primary: false,
    };
    let small_window = WindowSnapshot {
        bounds: Some(WindowBounds {
            x: 90,
            y: 70,
            width: 30,
            height: 20,
        }),
        ..spanning
    };
    let region = MaskRegion::new(0, 20, 20, 20);
    assert_eq!(
        gate.evaluate(&small_display, &[small_window]),
        DisplayPrivacy::Mask(vec![region])
    );
    let mut frame = frame_with_sentinel(40, 80, region);
    frame.apply_mask(&[region]).expect("mask clipped region");
    assert_no_sentinel(&frame.rgba);
    assert_eq!(pixel_at(&frame.rgba, 40, 0, 0), BACKGROUND);
    assert_eq!(pixel_at(&frame.rgba, 40, 19, 39), MASK);
    assert_eq!(pixel_at(&frame.rgba, 40, 20, 20), BACKGROUND);
}
