use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::Duration;
use thendock_core::{
    BlobStore, Clock, CoreError, CoreResult, DisplayInfo, Gap, GapReason, RecordingState,
    RetentionPolicy, Timestamp, VisualEvidence, WindowSnapshot,
};
use uuid::Uuid;

use crate::frame::{
    encode_frame_for_policy, make_thumbnail, perceptual_hash_distance, thumbnail_blob_id,
};
use crate::policy::{CapturePolicy, CompressionPolicy, DisplayCadence, EffectiveCadence};
use crate::traits::{
    DisplayPrivacy, DisplaySession, EvidenceRemovalReason, EvidenceSink, MaskRegion, OcrInput,
    PrivacyGate, ScreenSource,
};

/// Inputs supplied by the activity, workspace and privacy modules for one tick.
#[derive(Debug, Clone)]
pub struct CaptureContext {
    pub recording_state: RecordingState,
    /// When omitted, the current active display is kept (or the primary display
    /// is used on first discovery).
    pub active_display_id: Option<String>,
    pub windows: Vec<WindowSnapshot>,
    pub related_observation_ids: Vec<String>,
    pub budget_exhausted: bool,
}

impl Default for CaptureContext {
    fn default() -> Self {
        Self {
            recording_state: RecordingState::Active,
            active_display_id: None,
            windows: Vec::new(),
            related_observation_ids: Vec::new(),
            budget_exhausted: false,
        }
    }
}

impl CaptureContext {
    pub fn active(active_display_id: impl Into<String>) -> Self {
        Self {
            active_display_id: Some(active_display_id.into()),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CaptureEvent {
    Captured {
        display_id: String,
        evidence: VisualEvidence,
        perceptual_hash: u64,
    },
    Duplicate {
        display_id: String,
        evidence: VisualEvidence,
        perceptual_hash: u64,
    },
    Skipped {
        display_id: String,
        reason: GapReason,
    },
    Failed {
        display_id: String,
    },
    NotDue {
        display_id: String,
    },
}

/// Observable result of one capture tick. The same records are also sent to
/// `EvidenceSink`; this value is for orchestration and deterministic tests.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureOutcome {
    pub sampled_at: Timestamp,
    pub events: Vec<CaptureEvent>,
    pub gap_ids_touched: Vec<String>,
}

impl CaptureOutcome {
    fn new(sampled_at: Timestamp) -> Self {
        Self {
            sampled_at,
            events: Vec::new(),
            gap_ids_touched: Vec::new(),
        }
    }

    fn touch_gap(&mut self, gap_id: &str) {
        if !self.gap_ids_touched.iter().any(|id| id == gap_id) {
            self.gap_ids_touched.push(gap_id.to_owned());
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureStatus {
    pub running: bool,
    pub known_displays: usize,
    pub enabled_displays: usize,
    pub open_sessions: usize,
    /// Pixels are encoded and dropped inside each capture; none are retained.
    pub buffered_frame_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletionReport {
    pub removed_evidence_ids: Vec<String>,
    pub removed_blob_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpiryReport {
    pub cutoff: Timestamp,
    pub removed_evidence_ids: Vec<String>,
    pub removed_blob_ids: Vec<String>,
    pub promoted_evidence_ids: Vec<String>,
}

#[derive(Debug, Clone)]
struct FrameFingerprint {
    content_hash: String,
    perceptual_hash: u64,
    mean_luma: u8,
    width: u32,
    height: u32,
    blob_id: String,
    mime_type: String,
    mask_regions: Option<Vec<MaskRegion>>,
    owner_evidence_id: String,
}

struct DisplayRuntime {
    coverage_cursor: Timestamp,
    last_periodic_at: Option<Timestamp>,
    last_change_poll_at: Option<Timestamp>,
    last_frame: Option<FrameFingerprint>,
    open_gap: Option<Gap>,
}

impl DisplayRuntime {
    fn new(started_at: Timestamp) -> Self {
        Self {
            coverage_cursor: started_at,
            last_periodic_at: None,
            last_change_poll_at: None,
            last_frame: None,
            open_gap: None,
        }
    }

    fn mark_captured(&mut self, now: Timestamp) {
        self.last_periodic_at = Some(now);
        self.last_change_poll_at = Some(now);
        self.coverage_cursor = now;
    }
}

/// Per-display capture scheduler and evidence persistence coordinator.
pub struct CaptureEngine {
    device_id: String,
    policy: CapturePolicy,
    preferred_compression: CompressionPolicy,
    clock: Arc<dyn Clock>,
    source: Arc<dyn ScreenSource>,
    privacy_gate: Arc<dyn PrivacyGate>,
    ocr_input: Option<Arc<dyn OcrInput>>,
    blobs: Arc<dyn BlobStore>,
    sink: Arc<dyn EvidenceSink>,
    running: bool,
    active_display_id: Option<String>,
    displays: BTreeMap<String, DisplayInfo>,
    sessions: BTreeMap<String, Box<dyn DisplaySession>>,
    runtimes: BTreeMap<String, DisplayRuntime>,
}

impl CaptureEngine {
    pub fn new(
        device_id: impl Into<String>,
        policy: CapturePolicy,
        clock: Arc<dyn Clock>,
        source: Arc<dyn ScreenSource>,
        privacy_gate: Arc<dyn PrivacyGate>,
        blobs: Arc<dyn BlobStore>,
        sink: Arc<dyn EvidenceSink>,
    ) -> CoreResult<Self> {
        policy.validate()?;
        let preferred_compression = if policy.compression.enabled {
            policy.compression
        } else {
            CompressionPolicy::adaptive()
        };
        Ok(Self {
            device_id: device_id.into(),
            policy,
            preferred_compression,
            clock,
            source,
            privacy_gate,
            ocr_input: None,
            blobs,
            sink,
            running: true,
            active_display_id: None,
            displays: BTreeMap::new(),
            sessions: BTreeMap::new(),
            runtimes: BTreeMap::new(),
        })
    }

    pub fn with_ocr_input(mut self, ocr_input: Arc<dyn OcrInput>) -> Self {
        self.ocr_input = Some(ocr_input);
        self
    }

    pub fn policy(&self) -> &CapturePolicy {
        &self.policy
    }

    pub fn compression_enabled(&self) -> bool {
        self.policy.compression.enabled
    }

    /// Toggles adaptive compression and perceptual deduplication at runtime.
    /// When disabled, capture falls back to lossless PNG and exact-hash dedup.
    pub fn set_compression_enabled(&mut self, enabled: bool) {
        if enabled {
            let mut compression = self.preferred_compression;
            compression.enabled = true;
            self.policy.compression = compression;
        } else {
            self.policy.compression = CompressionPolicy::lossless();
        }
    }

    pub fn status(&self) -> CaptureStatus {
        CaptureStatus {
            running: self.running,
            known_displays: self.displays.len(),
            enabled_displays: self
                .displays
                .keys()
                .filter(|id| self.policy.is_enabled(id))
                .count(),
            open_sessions: self.sessions.len(),
            buffered_frame_bytes: 0,
        }
    }

    pub fn active_display_id(&self) -> Option<&str> {
        self.active_display_id.as_deref()
    }

    pub fn start(&mut self) {
        if !self.running {
            self.running = true;
            self.active_display_id = None;
        }
    }

    /// Stops capture, finalizes any open gaps and drops every open session.
    pub fn stop(&mut self) -> CoreResult<()> {
        let now = self.clock.now();
        self.running = false;
        self.sessions.clear();

        let mut open_gaps = Vec::new();
        for runtime in self.runtimes.values_mut() {
            if let Some(mut gap) = runtime.open_gap.take() {
                if gap.end < now {
                    gap.end = now;
                }
                open_gaps.push(gap);
            }
        }
        self.runtimes.clear();
        self.displays.clear();
        self.active_display_id = None;

        let mut first_error = None;
        for gap in &open_gaps {
            if let Err(error) = self.sink.update_gap(gap) {
                first_error.get_or_insert(error);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub fn set_active_interval(&mut self, seconds: u64) -> CoreResult<()> {
        let mut candidate = self.policy.clone();
        candidate.active_interval_secs = seconds;
        candidate.validate()?;
        self.policy = candidate;
        Ok(())
    }

    fn capture_display(
        &mut self,
        display_id: &str,
        now: Timestamp,
        related: &[String],
        mask_plan: Option<&PrivacyMask>,
    ) -> CoreResult<CaptureAttemptResult> {
        if !self.sessions.contains_key(display_id) {
            let session = self.source.open_display(display_id)?;
            self.sessions.insert(display_id.to_owned(), session);
        }

        let mut frame = match self
            .sessions
            .get_mut(display_id)
            .expect("session was opened above")
            .capture()
        {
            Ok(frame) => frame,
            Err(error) => {
                drop(self.sessions.remove(display_id));
                return Err(error);
            }
        };
        if let Err(error) = frame.validate() {
            drop(self.sessions.remove(display_id));
            return Err(error);
        }
        if let Some(mask) = mask_plan {
            if frame.width != mask.width || frame.height != mask.height {
                drop(self.sessions.remove(display_id));
                return Ok(CaptureAttemptResult::PrivacyUncertain);
            }
            if frame.apply_mask(&mask.regions).is_err() {
                drop(self.sessions.remove(display_id));
                return Ok(CaptureAttemptResult::PrivacyUncertain);
            }
        }

        let width = frame.width;
        let height = frame.height;
        let content_hash = frame.content_hash();
        let perceptual_hash = frame.perceptual_hash();
        let mean_luma = frame.mean_luma();
        let current_mask_regions = mask_plan.map(|mask| mask.regions.clone());
        let existing = self
            .runtimes
            .get(display_id)
            .and_then(|runtime| runtime.last_frame.clone());
        if let Some(existing) = existing {
            let is_exact_duplicate = existing.content_hash == content_hash;
            let is_perceptual_duplicate = self.policy.compression.perceptual_dedup_max_distance > 0
                && existing.mask_regions == current_mask_regions
                && perceptual_hash != 0
                && existing.perceptual_hash != 0
                && perceptual_hash_distance(existing.perceptual_hash, perceptual_hash)
                    <= self.policy.compression.perceptual_dedup_max_distance
                && existing.mean_luma.abs_diff(mean_luma) <= 4;
            if existing.width == width
                && existing.height == height
                && (is_exact_duplicate || is_perceptual_duplicate)
            {
                drop(frame);
                let evidence = VisualEvidence {
                    id: new_id("ve"),
                    device_id: self.device_id.clone(),
                    display_id: display_id.to_owned(),
                    captured_at: now,
                    recorded_at: now,
                    blob_id: existing.blob_id,
                    content_hash,
                    width,
                    height,
                    mime_type: existing.mime_type,
                    duplicate_of: Some(existing.owner_evidence_id),
                    ocr_text: None,
                    related_observation_ids: related.to_vec(),
                };
                self.sink.save_evidence(&evidence)?;
                if let Some(runtime) = self.runtimes.get_mut(display_id) {
                    runtime.mark_captured(now);
                }
                return Ok(CaptureAttemptResult::Captured(Box::new(CaptureAttempt {
                    evidence,
                    duplicate: true,
                    perceptual_hash,
                })));
            }
        }

        if let Some(ocr_input) = &self.ocr_input {
            ocr_input.submit(display_id, &frame)?;
        }
        let thumbnail = make_thumbnail(&frame, self.policy.thumbnail_max_edge)?;
        let encoded_main = encode_frame_for_policy(&frame, &self.policy.compression, false)?;
        let encoded_thumb = encode_frame_for_policy(&thumbnail, &self.policy.compression, true)?;
        drop(frame);
        drop(thumbnail);

        let evidence_id = new_id("ve");
        let blob_id = new_id("img");
        let thumb_blob_id = thumbnail_blob_id(&blob_id);
        if let Err(error) = self.blobs.put(&blob_id, &encoded_main.bytes) {
            let _ = self.delete_blob_if_present(&blob_id);
            return Err(error);
        }
        if let Err(error) = self.blobs.put(&thumb_blob_id, &encoded_thumb.bytes) {
            let _ = self.delete_blob_if_present(&blob_id);
            let _ = self.delete_blob_if_present(&thumb_blob_id);
            return Err(error);
        }
        drop(encoded_main.bytes);
        drop(encoded_thumb.bytes);

        let evidence = VisualEvidence {
            id: evidence_id.clone(),
            device_id: self.device_id.clone(),
            display_id: display_id.to_owned(),
            captured_at: now,
            recorded_at: now,
            blob_id: blob_id.clone(),
            content_hash,
            width,
            height,
            mime_type: encoded_main.mime_type.to_owned(),
            duplicate_of: None,
            ocr_text: None,
            related_observation_ids: related.to_vec(),
        };
        if let Err(error) = self.sink.save_evidence(&evidence) {
            let _ = self.delete_blob_if_present(&blob_id);
            let _ = self.delete_blob_if_present(&thumb_blob_id);
            return Err(error);
        }
        if let Some(runtime) = self.runtimes.get_mut(display_id) {
            runtime.last_frame = Some(FrameFingerprint {
                content_hash: evidence.content_hash.clone(),
                perceptual_hash,
                mean_luma,
                width,
                height,
                blob_id: evidence.blob_id.clone(),
                mime_type: evidence.mime_type.clone(),
                mask_regions: current_mask_regions,
                owner_evidence_id: evidence_id,
            });
            runtime.mark_captured(now);
        }
        Ok(CaptureAttemptResult::Captured(Box::new(CaptureAttempt {
            evidence,
            duplicate: false,
            perceptual_hash,
        })))
    }

    pub fn set_display_enabled(&mut self, display_id: &str, enabled: bool) -> CoreResult<()> {
        if enabled {
            self.enable_display(display_id)
        } else {
            self.disable_display(display_id)
        }
    }

    pub fn enable_display(&mut self, display_id: &str) -> CoreResult<()> {
        let now = self.clock.now();
        let was_enabled = self.policy.is_enabled(display_id);
        self.policy.set_display_enabled(display_id, true);
        if !was_enabled {
            if let Some(runtime) = self.runtimes.get_mut(display_id) {
                runtime.last_periodic_at = None;
                runtime.last_change_poll_at = None;
                runtime.coverage_cursor = now;
                if let Some(mut gap) = runtime.open_gap.take() {
                    if gap.end < now {
                        gap.end = now;
                    }
                    self.sink.update_gap(&gap)?;
                }
            }
        }
        Ok(())
    }

    /// Disables one display, closes any open gap at the current clock time and
    /// immediately drops its capture session.
    pub fn disable_display(&mut self, display_id: &str) -> CoreResult<()> {
        let now = self.clock.now();
        let was_enabled = self.policy.is_enabled(display_id);
        self.policy.set_display_enabled(display_id, false);

        // Drop OS resources before touching fallible persistence.
        drop(self.sessions.remove(display_id));
        if self.active_display_id.as_deref() == Some(display_id) {
            self.active_display_id = None;
        }
        if !was_enabled {
            return Ok(());
        }
        if let Some(runtime) = self.runtimes.get_mut(display_id) {
            if let Some(mut previous) = runtime.open_gap.take() {
                if previous.end < now {
                    previous.end = now;
                }
                self.sink.update_gap(&previous)?;
            }
            runtime.coverage_cursor = now;
            let gap = new_gap(&self.device_id, display_id, now, now, GapReason::Disabled);
            self.sink.save_gap(&gap)?;
            runtime.open_gap = Some(gap);
        }
        Ok(())
    }

    pub fn set_display_cadence(
        &mut self,
        display_id: &str,
        cadence: DisplayCadence,
    ) -> CoreResult<()> {
        let mut candidate = self.policy.clone();
        candidate.set_display_cadence(display_id, cadence)?;
        candidate.validate()?;
        self.policy = candidate;
        Ok(())
    }

    pub fn set_display_interval(&mut self, display_id: &str, seconds: u64) -> CoreResult<()> {
        self.set_display_cadence(display_id, DisplayCadence::Interval { seconds })
    }

    pub fn tick(&mut self, context: &CaptureContext) -> CoreResult<CaptureOutcome> {
        if !self.running {
            return Err(CoreError::Unavailable("capture engine is stopped".into()));
        }
        let now = self.clock.now();
        self.sync_displays(now)?;
        let mut outcome = CaptureOutcome::new(now);
        self.resolve_active_display(context.active_display_id.as_deref());

        let enabled_ids: Vec<String> = self
            .displays
            .keys()
            .filter(|id| self.policy.is_enabled(id))
            .cloned()
            .collect();

        if let Some(reason) = self.global_block_reason(context) {
            self.sessions.clear();
            for display_id in enabled_ids {
                self.mark_blocked(&display_id, reason, now, &mut outcome)?;
                outcome
                    .events
                    .push(CaptureEvent::Skipped { display_id, reason });
            }
            return Ok(outcome);
        }

        let mut related = context.related_observation_ids.clone();
        related.sort();
        related.dedup();

        for display_id in enabled_ids {
            let display = match self.displays.get(&display_id) {
                Some(display) => display.clone(),
                None => continue,
            };
            let relevant = relevant_windows(&context.windows);
            let mask_plan = match self.privacy_gate.evaluate(&display, &relevant) {
                DisplayPrivacy::Allowed => None,
                DisplayPrivacy::Mask(regions) => match privacy_mask(&display, regions) {
                    Ok(mask) => Some(mask),
                    Err(_) => {
                        drop(self.sessions.remove(&display_id));
                        self.mark_blocked(
                            &display_id,
                            GapReason::PrivacyUncertain,
                            now,
                            &mut outcome,
                        )?;
                        outcome.events.push(CaptureEvent::Skipped {
                            display_id,
                            reason: GapReason::PrivacyUncertain,
                        });
                        continue;
                    }
                },
                DisplayPrivacy::Excluded => {
                    drop(self.sessions.remove(&display_id));
                    self.mark_blocked(&display_id, GapReason::PrivacyExcluded, now, &mut outcome)?;
                    outcome.events.push(CaptureEvent::Skipped {
                        display_id,
                        reason: GapReason::PrivacyExcluded,
                    });
                    continue;
                }
                DisplayPrivacy::Uncertain => {
                    drop(self.sessions.remove(&display_id));
                    self.mark_blocked(&display_id, GapReason::PrivacyUncertain, now, &mut outcome)?;
                    outcome.events.push(CaptureEvent::Skipped {
                        display_id,
                        reason: GapReason::PrivacyUncertain,
                    });
                    continue;
                }
            };

            let is_active = self.active_display_id.as_deref() == Some(display_id.as_str());
            let cadence = self.policy.effective_cadence(&display_id, is_active);
            if !self.is_due(&display_id, cadence, now) {
                self.mark_observed(&display_id, now, &mut outcome)?;
                outcome.events.push(CaptureEvent::NotDue { display_id });
                continue;
            }

            match self.capture_display(&display_id, now, &related, mask_plan.as_ref()) {
                Ok(CaptureAttemptResult::Captured(attempt)) => {
                    let attempt = *attempt;
                    self.mark_observed(&display_id, now, &mut outcome)?;
                    let event = if attempt.duplicate {
                        CaptureEvent::Duplicate {
                            display_id,
                            evidence: attempt.evidence,
                            perceptual_hash: attempt.perceptual_hash,
                        }
                    } else {
                        CaptureEvent::Captured {
                            display_id,
                            evidence: attempt.evidence,
                            perceptual_hash: attempt.perceptual_hash,
                        }
                    };
                    outcome.events.push(event);
                }
                Ok(CaptureAttemptResult::PrivacyUncertain) => {
                    drop(self.sessions.remove(&display_id));
                    self.mark_blocked(&display_id, GapReason::PrivacyUncertain, now, &mut outcome)?;
                    outcome.events.push(CaptureEvent::Skipped {
                        display_id,
                        reason: GapReason::PrivacyUncertain,
                    });
                }
                Err(_) => {
                    drop(self.sessions.remove(&display_id));
                    self.mark_blocked(&display_id, GapReason::CaptureError, now, &mut outcome)?;
                    outcome.events.push(CaptureEvent::Failed { display_id });
                }
            }
        }
        Ok(outcome)
    }

    fn sync_displays(&mut self, now: Timestamp) -> CoreResult<()> {
        let discovered = self.source.enumerate_displays()?;
        let mut next = BTreeMap::new();
        for display in discovered {
            if display.id.is_empty() {
                return Err(CoreError::InvalidInput(
                    "screen source returned a display without an id".into(),
                ));
            }
            if next.insert(display.id.clone(), display).is_some() {
                return Err(CoreError::InvalidInput(
                    "screen source returned duplicate display ids".into(),
                ));
            }
        }

        let removed: Vec<String> = self
            .displays
            .keys()
            .filter(|id| !next.contains_key(*id))
            .cloned()
            .collect();
        for display_id in removed {
            drop(self.sessions.remove(&display_id));
            if let Some(mut runtime) = self.runtimes.remove(&display_id) {
                if let Some(mut gap) = runtime.open_gap.take() {
                    if gap.end < now {
                        gap.end = now;
                    }
                    self.sink.update_gap(&gap)?;
                }
            }
            if self.active_display_id.as_deref() == Some(display_id.as_str()) {
                self.active_display_id = None;
            }
        }
        for (display_id, display) in &next {
            if self
                .displays
                .get(display_id)
                .is_some_and(|previous| previous != display)
            {
                drop(self.sessions.remove(display_id));
                if let Some(runtime) = self.runtimes.get_mut(display_id) {
                    runtime.last_periodic_at = None;
                    runtime.last_change_poll_at = None;
                    runtime.last_frame = None;
                }
            }
        }
        self.displays = next;

        let disabled: Vec<String> = self
            .displays
            .keys()
            .filter(|id| !self.policy.is_enabled(id))
            .cloned()
            .collect();
        for display_id in disabled {
            drop(self.sessions.remove(&display_id));
            if let Some(runtime) = self.runtimes.get_mut(&display_id) {
                if let Some(gap) = runtime.open_gap.as_mut() {
                    if gap.reason == GapReason::Disabled && now > gap.end {
                        gap.end = now;
                        self.sink.update_gap(gap)?;
                    }
                }
            }
        }

        for display_id in self
            .displays
            .keys()
            .filter(|id| self.policy.is_enabled(id))
            .cloned()
            .collect::<Vec<_>>()
        {
            self.runtimes
                .entry(display_id)
                .or_insert_with(|| DisplayRuntime::new(now));
        }
        Ok(())
    }

    fn resolve_active_display(&mut self, requested: Option<&str>) {
        let requested = requested
            .filter(|id| self.displays.contains_key(*id) && self.policy.is_enabled(id))
            .map(str::to_owned);
        let current = self
            .active_display_id
            .clone()
            .filter(|id| self.displays.contains_key(id) && self.policy.is_enabled(id));
        let primary = self
            .displays
            .values()
            .find(|display| display.primary && self.policy.is_enabled(&display.id))
            .map(|display| display.id.clone());
        let fallback = self
            .displays
            .keys()
            .find(|id| self.policy.is_enabled(id))
            .cloned();
        let resolved = requested.or(current).or(primary).or(fallback);

        if resolved != self.active_display_id {
            self.active_display_id = resolved;
            if let Some(display_id) = self.active_display_id.as_ref() {
                if let Some(runtime) = self.runtimes.get_mut(display_id) {
                    runtime.last_periodic_at = None;
                }
            }
        }
    }

    fn global_block_reason(&self, context: &CaptureContext) -> Option<GapReason> {
        if context.budget_exhausted {
            return Some(GapReason::Budget);
        }
        match context.recording_state {
            RecordingState::Active => None,
            RecordingState::Paused => Some(GapReason::Paused),
            RecordingState::Locked => Some(GapReason::Locked),
            RecordingState::Idle => Some(GapReason::Idle),
        }
    }

    fn is_due(&self, display_id: &str, cadence: EffectiveCadence, now: Timestamp) -> bool {
        let Some(runtime) = self.runtimes.get(display_id) else {
            return false;
        };
        match cadence {
            EffectiveCadence::Interval(seconds) => {
                elapsed_at_least(runtime.last_periodic_at, now, seconds)
            }
            EffectiveCadence::OnChange => elapsed_at_least(
                runtime.last_change_poll_at,
                now,
                self.policy.change_poll_interval_secs,
            ),
        }
    }

    fn mark_observed(
        &mut self,
        display_id: &str,
        now: Timestamp,
        outcome: &mut CaptureOutcome,
    ) -> CoreResult<()> {
        let closed = self.runtimes.get_mut(display_id).and_then(|runtime| {
            runtime.coverage_cursor = now;
            runtime.open_gap.take()
        });
        if let Some(mut gap) = closed {
            if gap.end < now {
                gap.end = now;
            }
            self.sink.update_gap(&gap)?;
            outcome.touch_gap(&gap.id);
        }
        Ok(())
    }

    fn mark_blocked(
        &mut self,
        display_id: &str,
        reason: GapReason,
        now: Timestamp,
        outcome: &mut CaptureOutcome,
    ) -> CoreResult<()> {
        let Some(runtime) = self.runtimes.get_mut(display_id) else {
            return Ok(());
        };

        if let Some(gap) = runtime.open_gap.as_mut() {
            if gap.reason == reason {
                if now > gap.end {
                    gap.end = now;
                    self.sink.update_gap(gap)?;
                }
                outcome.touch_gap(&gap.id);
                return Ok(());
            }

            let mut previous = runtime.open_gap.take().expect("checked above");
            if previous.end < now {
                previous.end = now;
            }
            self.sink.update_gap(&previous)?;
            outcome.touch_gap(&previous.id);
            runtime.coverage_cursor = now;
        }

        let start = runtime.coverage_cursor.min(now);
        let gap = new_gap(&self.device_id, display_id, start, now, reason);
        self.sink.save_gap(&gap)?;
        runtime.open_gap = Some(gap.clone());
        outcome.touch_gap(&gap.id);
        Ok(())
    }

    /// Deletes one evidence record. Deleting the blob owner also cascades every
    /// duplicate row that points at the same pixels; deleting a duplicate keeps
    /// the shared blob while another row still references it.
    pub fn delete_evidence(&mut self, evidence_id: &str) -> CoreResult<DeletionReport> {
        let Some(evidence) = self.sink.evidence(evidence_id)? else {
            return Err(CoreError::NotFound(format!("evidence {evidence_id}")));
        };
        let targets = if evidence.duplicate_of.is_none() {
            self.sink.evidence_for_blob(&evidence.blob_id)?
        } else {
            vec![evidence.clone()]
        };

        let mut removed_evidence_ids = Vec::with_capacity(targets.len());
        for target in &targets {
            self.sink
                .delete_evidence_record(target, EvidenceRemovalReason::UserDelete)?;
            self.sink
                .on_evidence_removed(target, EvidenceRemovalReason::UserDelete)?;
            removed_evidence_ids.push(target.id.clone());
        }

        let remaining = self.sink.evidence_for_blob(&evidence.blob_id)?;
        let removed_blob_ids = if remaining.is_empty() {
            let removed = self.delete_blob_pair(&evidence.blob_id)?;
            self.clear_fingerprint_for_blob(&evidence.blob_id);
            removed
        } else {
            Vec::new()
        };

        Ok(DeletionReport {
            removed_evidence_ids,
            removed_blob_ids,
        })
    }

    /// Removes evidence older than the retention window and keeps derived blob
    /// cleanup synchronized with evidence row deletion.
    pub fn purge_expired(
        &mut self,
        now: Timestamp,
        retention: RetentionPolicy,
    ) -> CoreResult<ExpiryReport> {
        let cutoff = now
            .checked_sub_signed(Duration::days(i64::from(retention.days)))
            .ok_or_else(|| CoreError::InvalidInput("retention cutoff overflow".into()))?;
        let expired = self.sink.expired_evidence(cutoff)?;
        let mut grouped: BTreeMap<String, Vec<VisualEvidence>> = BTreeMap::new();
        for evidence in expired {
            grouped
                .entry(evidence.blob_id.clone())
                .or_default()
                .push(evidence);
        }

        let mut report = ExpiryReport {
            cutoff,
            removed_evidence_ids: Vec::new(),
            removed_blob_ids: Vec::new(),
            promoted_evidence_ids: Vec::new(),
        };
        for (blob_id, expired_rows) in grouped {
            self.expire_blob_group(&blob_id, cutoff, &expired_rows, &mut report)?;
        }
        Ok(report)
    }

    fn expire_blob_group(
        &mut self,
        blob_id: &str,
        cutoff: Timestamp,
        expired_rows: &[VisualEvidence],
        report: &mut ExpiryReport,
    ) -> CoreResult<()> {
        let group = self.sink.evidence_for_blob(blob_id)?;
        let mut live: Vec<VisualEvidence> = group
            .into_iter()
            .filter(|evidence| evidence.captured_at > cutoff)
            .collect();
        live.sort_by(|left, right| {
            left.captured_at
                .cmp(&right.captured_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        if !live.is_empty() && live.iter().all(|evidence| evidence.duplicate_of.is_some()) {
            let mut promoted = live.remove(0);
            promoted.duplicate_of = None;
            self.sink.update_evidence(&promoted)?;
            self.set_fingerprint_owner(blob_id, &promoted.id);
            report.promoted_evidence_ids.push(promoted.id);
        }

        for evidence in expired_rows {
            self.sink
                .delete_evidence_record(evidence, EvidenceRemovalReason::Expired)?;
            self.sink
                .on_evidence_removed(evidence, EvidenceRemovalReason::Expired)?;
            report.removed_evidence_ids.push(evidence.id.clone());
        }

        if self.sink.evidence_for_blob(blob_id)?.is_empty() {
            let removed = self.delete_blob_pair(blob_id)?;
            self.clear_fingerprint_for_blob(blob_id);
            report.removed_blob_ids.extend(removed);
        }
        Ok(())
    }

    fn delete_blob_pair(&self, blob_id: &str) -> CoreResult<Vec<String>> {
        let mut removed = Vec::new();
        for id in [blob_id.to_owned(), thumbnail_blob_id(blob_id)] {
            if self.delete_blob_if_present(&id)? {
                removed.push(id);
            }
        }
        Ok(removed)
    }

    fn delete_blob_if_present(&self, blob_id: &str) -> CoreResult<bool> {
        if self.blobs.exists(blob_id)? {
            self.blobs.delete(blob_id)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn clear_fingerprint_for_blob(&mut self, blob_id: &str) {
        for runtime in self.runtimes.values_mut() {
            if runtime
                .last_frame
                .as_ref()
                .is_some_and(|frame| frame.blob_id == blob_id)
            {
                runtime.last_frame = None;
            }
        }
    }

    fn set_fingerprint_owner(&mut self, blob_id: &str, owner_id: &str) {
        for runtime in self.runtimes.values_mut() {
            if let Some(frame) = runtime.last_frame.as_mut() {
                if frame.blob_id == blob_id {
                    frame.owner_evidence_id = owner_id.to_owned();
                }
            }
        }
    }
}

struct CaptureAttempt {
    evidence: VisualEvidence,
    duplicate: bool,
    perceptual_hash: u64,
}

struct PrivacyMask {
    width: u32,
    height: u32,
    regions: Vec<MaskRegion>,
}

enum CaptureAttemptResult {
    Captured(Box<CaptureAttempt>),
    PrivacyUncertain,
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}-{}", Uuid::new_v4().simple())
}

fn new_gap(
    device_id: &str,
    _display_id: &str,
    start: Timestamp,
    end: Timestamp,
    reason: GapReason,
) -> Gap {
    Gap {
        id: new_id("gap"),
        device_id: Some(device_id.to_owned()),
        start,
        end,
        reason,
        detail: safe_gap_detail(reason).map(str::to_owned),
    }
}

fn safe_gap_detail(reason: GapReason) -> Option<&'static str> {
    match reason {
        GapReason::Paused => Some("recording_paused"),
        GapReason::Locked => Some("session_locked"),
        GapReason::Idle => Some("user_idle"),
        GapReason::PrivacyExcluded => Some("privacy_excluded"),
        GapReason::PrivacyUncertain => Some("privacy_masking_uncertain"),
        GapReason::CaptureError => Some("capture_failed"),
        GapReason::Budget => Some("capture_budget_exhausted"),
        GapReason::Disabled => Some("display_disabled"),
        _ => None,
    }
}

fn privacy_mask(display: &DisplayInfo, regions: Vec<MaskRegion>) -> CoreResult<PrivacyMask> {
    let bounds = display.bounds.ok_or_else(|| {
        CoreError::InvalidInput("display bounds required for privacy mask".into())
    })?;
    if regions.is_empty() {
        return Err(CoreError::InvalidInput(
            "privacy mask requires at least one region".into(),
        ));
    }
    for region in &regions {
        region.validate_within(bounds.width, bounds.height)?;
    }
    Ok(PrivacyMask {
        width: bounds.width,
        height: bounds.height,
        regions,
    })
}

fn elapsed_at_least(last: Option<Timestamp>, now: Timestamp, seconds: u64) -> bool {
    match last {
        None => true,
        Some(last) if now < last => true,
        Some(last) => i64::try_from(seconds)
            .map(|seconds| (now - last).num_seconds() >= seconds)
            .unwrap_or(false),
    }
}

fn relevant_windows(windows: &[WindowSnapshot]) -> Vec<WindowSnapshot> {
    windows
        .iter()
        .filter(|window| window.visible && !window.minimized)
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use chrono::{TimeZone, Utc};
    use thendock_core::WindowBounds;

    use crate::frame::RawFrame;

    struct ManualClock(Mutex<Timestamp>);

    impl ManualClock {
        fn new(at: Timestamp) -> Arc<Self> {
            Arc::new(Self(Mutex::new(at)))
        }

        fn advance_secs(&self, secs: i64) {
            *self.0.lock().unwrap() += Duration::seconds(secs);
        }
    }

    impl Clock for ManualClock {
        fn now(&self) -> Timestamp {
            *self.0.lock().unwrap()
        }
    }

    struct DynamicScreen {
        display: DisplayInfo,
        frame: Arc<Mutex<RawFrame>>,
    }

    struct DynamicSession(Arc<Mutex<RawFrame>>);

    impl DisplaySession for DynamicSession {
        fn capture(&mut self) -> CoreResult<RawFrame> {
            Ok(self.0.lock().unwrap().clone())
        }
    }

    impl ScreenSource for DynamicScreen {
        fn enumerate_displays(&self) -> CoreResult<Vec<DisplayInfo>> {
            Ok(vec![self.display.clone()])
        }

        fn open_display(&self, _display_id: &str) -> CoreResult<Box<dyn DisplaySession>> {
            Ok(Box::new(DynamicSession(self.frame.clone())))
        }
    }

    #[derive(Default)]
    struct MemoryBlobs(Mutex<BTreeMap<String, Vec<u8>>>);

    impl MemoryBlobs {
        fn len(&self) -> usize {
            self.0.lock().unwrap().len()
        }
    }

    impl BlobStore for MemoryBlobs {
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
                .ok_or_else(|| CoreError::NotFound(id.to_owned()))
        }

        fn delete(&self, id: &str) -> CoreResult<()> {
            self.0.lock().unwrap().remove(id);
            Ok(())
        }

        fn exists(&self, id: &str) -> CoreResult<bool> {
            Ok(self.0.lock().unwrap().contains_key(id))
        }
    }

    #[derive(Default)]
    struct MemorySink {
        evidence: Mutex<Vec<VisualEvidence>>,
        gaps: Mutex<Vec<Gap>>,
    }

    impl EvidenceSink for MemorySink {
        fn save_evidence(&self, evidence: &VisualEvidence) -> CoreResult<()> {
            self.evidence.lock().unwrap().push(evidence.clone());
            Ok(())
        }

        fn update_evidence(&self, evidence: &VisualEvidence) -> CoreResult<()> {
            let mut list = self.evidence.lock().unwrap();
            if let Some(slot) = list.iter_mut().find(|item| item.id == evidence.id) {
                *slot = evidence.clone();
            }
            Ok(())
        }

        fn delete_evidence_record(
            &self,
            evidence: &VisualEvidence,
            _reason: EvidenceRemovalReason,
        ) -> CoreResult<()> {
            self.evidence
                .lock()
                .unwrap()
                .retain(|item| item.id != evidence.id);
            Ok(())
        }

        fn save_gap(&self, gap: &Gap) -> CoreResult<()> {
            self.gaps.lock().unwrap().push(gap.clone());
            Ok(())
        }

        fn update_gap(&self, gap: &Gap) -> CoreResult<()> {
            let mut list = self.gaps.lock().unwrap();
            if let Some(slot) = list.iter_mut().find(|item| item.id == gap.id) {
                *slot = gap.clone();
            }
            Ok(())
        }

        fn evidence(&self, evidence_id: &str) -> CoreResult<Option<VisualEvidence>> {
            Ok(self
                .evidence
                .lock()
                .unwrap()
                .iter()
                .find(|item| item.id == evidence_id)
                .cloned())
        }

        fn evidence_for_blob(&self, blob_id: &str) -> CoreResult<Vec<VisualEvidence>> {
            Ok(self
                .evidence
                .lock()
                .unwrap()
                .iter()
                .filter(|item| item.blob_id == blob_id)
                .cloned()
                .collect())
        }

        fn expired_evidence(&self, cutoff: Timestamp) -> CoreResult<Vec<VisualEvidence>> {
            Ok(self
                .evidence
                .lock()
                .unwrap()
                .iter()
                .filter(|item| item.captured_at <= cutoff)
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

    struct DynamicPrivacy(Mutex<DisplayPrivacy>);

    impl PrivacyGate for DynamicPrivacy {
        fn evaluate(&self, _display: &DisplayInfo, _windows: &[WindowSnapshot]) -> DisplayPrivacy {
            self.0.lock().unwrap().clone()
        }
    }

    fn textured_frame(cursor_on: bool, alt_scene: bool) -> RawFrame {
        let width = 180_u32;
        let height = 160_u32;
        let mut rgba = vec![0_u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let offset = ((y * width + x) * 4) as usize;
                let base = if alt_scene {
                    // Alternating high/low horizontal bands keep dHash strongly non-zero.
                    if (x / 20 + y / 20) % 2 == 0 {
                        220
                    } else {
                        50
                    }
                } else {
                    ((x * 255) / width) as u8
                };
                let stripe = if (y / 20) % 2 == 0 { base } else { base / 2 };
                rgba[offset..offset + 4].copy_from_slice(&[stripe, base / 3 + 40, 120, 255]);
            }
        }
        if cursor_on {
            // Tiny 2x12 cursor blink inside one cell.
            for y in 12..24 {
                for x in 12..14 {
                    let offset = ((y * width + x) * 4) as usize;
                    rgba[offset..offset + 4].copy_from_slice(&[255, 255, 255, 255]);
                }
            }
        }
        RawFrame::new(width, height, rgba).unwrap()
    }

    #[test]
    fn perceptual_dedup_suppresses_cursor_blink_but_preserves_major_solid_and_mask_changes() {
        let clock = ManualClock::new(Utc.with_ymd_and_hms(2026, 12, 24, 9, 0, 0).unwrap());
        let frame = Arc::new(Mutex::new(textured_frame(false, false)));
        let source = Arc::new(DynamicScreen {
            display: DisplayInfo {
                id: "d1".into(),
                bounds: Some(WindowBounds {
                    x: 0,
                    y: 0,
                    width: 180,
                    height: 160,
                }),
                scale_factor: Some(1.0),
                primary: true,
            },
            frame: frame.clone(),
        });
        let privacy = Arc::new(DynamicPrivacy(Mutex::new(DisplayPrivacy::Allowed)));
        let blobs = Arc::new(MemoryBlobs::default());
        let sink = Arc::new(MemorySink::default());
        let mut engine = CaptureEngine::new(
            "dev",
            CapturePolicy::production(),
            clock.clone(),
            source,
            privacy.clone(),
            blobs.clone(),
            sink.clone(),
        )
        .unwrap();

        let ctx = CaptureContext::active("d1");
        let first = engine.tick(&ctx).unwrap();
        assert!(matches!(
            &first.events[0],
            CaptureEvent::Captured { evidence, .. } if evidence.mime_type == "image/jpeg"
        ));
        assert_eq!(blobs.len(), 2);

        // Minor cursor blink -> perceptual duplicate, no new blobs.
        clock.advance_secs(60);
        *frame.lock().unwrap() = textured_frame(true, false);
        let blink = engine.tick(&ctx).unwrap();
        assert!(matches!(
            &blink.events[0],
            CaptureEvent::Duplicate { evidence, .. }
                if evidence.mime_type == "image/jpeg" && evidence.duplicate_of.is_some()
        ));
        assert_eq!(blobs.len(), 2);

        // Privacy mask appears on otherwise identical frame -> must NOT dedup!
        clock.advance_secs(60);
        *privacy.0.lock().unwrap() = DisplayPrivacy::Mask(vec![MaskRegion::new(20, 20, 40, 40)]);
        let masked = engine.tick(&ctx).unwrap();
        assert!(matches!(
            &masked.events[0],
            CaptureEvent::Captured { evidence, .. } if evidence.duplicate_of.is_none()
        ));
        assert_eq!(blobs.len(), 4);

        // Major content change -> must NOT dedup.
        clock.advance_secs(60);
        *privacy.0.lock().unwrap() = DisplayPrivacy::Allowed;
        *frame.lock().unwrap() = textured_frame(false, true);
        let major = engine.tick(&ctx).unwrap();
        assert!(matches!(
            &major.events[0],
            CaptureEvent::Captured { evidence, .. } if evidence.duplicate_of.is_none()
        ));
        assert_eq!(blobs.len(), 6);

        // Solid-color frames both have dHash == 0 -> must NOT collapse!
        clock.advance_secs(60);
        *frame.lock().unwrap() = RawFrame::solid(180, 160, [10, 10, 10, 255]).unwrap();
        let solid_dark = engine.tick(&ctx).unwrap();
        assert!(matches!(
            &solid_dark.events[0],
            CaptureEvent::Captured { .. }
        ));
        assert_eq!(blobs.len(), 8);

        clock.advance_secs(60);
        *frame.lock().unwrap() = RawFrame::solid(180, 160, [240, 240, 240, 255]).unwrap();
        let solid_light = engine.tick(&ctx).unwrap();
        assert!(matches!(
            &solid_light.events[0],
            CaptureEvent::Captured { .. }
        ));
        assert_eq!(blobs.len(), 10);
    }

    #[test]
    fn compression_toggle_switches_between_lossless_png_and_adaptive_jpeg() {
        let clock = ManualClock::new(Utc.with_ymd_and_hms(2026, 12, 24, 9, 0, 0).unwrap());
        let frame = Arc::new(Mutex::new(textured_frame(false, false)));
        let source = Arc::new(DynamicScreen {
            display: DisplayInfo {
                id: "d1".into(),
                bounds: Some(WindowBounds {
                    x: 0,
                    y: 0,
                    width: 180,
                    height: 160,
                }),
                scale_factor: Some(1.0),
                primary: true,
            },
            frame: frame.clone(),
        });
        let privacy = Arc::new(DynamicPrivacy(Mutex::new(DisplayPrivacy::Allowed)));
        let blobs = Arc::new(MemoryBlobs::default());
        let sink = Arc::new(MemorySink::default());
        let mut engine = CaptureEngine::new(
            "dev",
            CapturePolicy::production(),
            clock.clone(),
            source,
            privacy,
            blobs.clone(),
            sink,
        )
        .unwrap();
        assert!(engine.compression_enabled());
        let ctx = CaptureContext::active("d1");

        // Disable compression -> lossless PNG and exact-only dedup.
        engine.set_compression_enabled(false);
        assert!(!engine.compression_enabled());
        let first_png = engine.tick(&ctx).unwrap();
        assert!(matches!(
            &first_png.events[0],
            CaptureEvent::Captured { evidence, .. } if evidence.mime_type == "image/png"
        ));
        assert_eq!(blobs.len(), 2);

        clock.advance_secs(60);
        *frame.lock().unwrap() = textured_frame(true, false);
        let blink_png = engine.tick(&ctx).unwrap();
        assert!(matches!(
            &blink_png.events[0],
            CaptureEvent::Captured { evidence, .. } if evidence.mime_type == "image/png"
        ));
        assert_eq!(blobs.len(), 4);

        // Re-enable compression -> adaptive JPEG and perceptual dedup.
        engine.set_compression_enabled(true);
        assert!(engine.compression_enabled());
        clock.advance_secs(60);
        *frame.lock().unwrap() = textured_frame(false, true);
        let jpeg = engine.tick(&ctx).unwrap();
        assert!(matches!(
            &jpeg.events[0],
            CaptureEvent::Captured { evidence, .. } if evidence.mime_type == "image/jpeg"
        ));
        assert_eq!(blobs.len(), 6);

        clock.advance_secs(60);
        *frame.lock().unwrap() = textured_frame(true, true);
        let blink_jpeg = engine.tick(&ctx).unwrap();
        assert!(matches!(
            &blink_jpeg.events[0],
            CaptureEvent::Duplicate { evidence, .. } if evidence.mime_type == "image/jpeg"
        ));
        assert_eq!(blobs.len(), 6);
    }

    #[test]
    fn budget_exhausted_blocks_writes_with_budget_gap_and_recovers() {
        let clock = ManualClock::new(Utc.with_ymd_and_hms(2026, 12, 24, 9, 0, 0).unwrap());
        let frame = Arc::new(Mutex::new(textured_frame(false, false)));
        let source = Arc::new(DynamicScreen {
            display: DisplayInfo {
                id: "d1".into(),
                bounds: Some(WindowBounds {
                    x: 0,
                    y: 0,
                    width: 180,
                    height: 160,
                }),
                scale_factor: Some(1.0),
                primary: true,
            },
            frame,
        });
        let privacy = Arc::new(DynamicPrivacy(Mutex::new(DisplayPrivacy::Allowed)));
        let blobs = Arc::new(MemoryBlobs::default());
        let sink = Arc::new(MemorySink::default());
        let mut engine = CaptureEngine::new(
            "dev",
            CapturePolicy::production(),
            clock.clone(),
            source,
            privacy,
            blobs.clone(),
            sink.clone(),
        )
        .unwrap();

        let mut exhausted = CaptureContext::active("d1");
        exhausted.budget_exhausted = true;
        let blocked = engine.tick(&exhausted).unwrap();
        assert!(matches!(
            &blocked.events[0],
            CaptureEvent::Skipped {
                reason: GapReason::Budget,
                ..
            }
        ));
        assert_eq!(blobs.len(), 0);
        assert_eq!(sink.gaps.lock().unwrap()[0].reason, GapReason::Budget);

        clock.advance_secs(60);
        let recovered = engine.tick(&CaptureContext::active("d1")).unwrap();
        assert!(matches!(
            &recovered.events[0],
            CaptureEvent::Captured { .. }
        ));
        assert_eq!(blobs.len(), 2);
    }
}
