use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::Duration;
use thendock_core::{
    BlobStore, Clock, CoreError, CoreResult, DisplayInfo, Gap, GapReason, RecordingState,
    RetentionPolicy, Timestamp, VisualEvidence, WindowSnapshot,
};
use uuid::Uuid;

use crate::frame::{encode_png_rgba, make_thumbnail, thumbnail_blob_id};
use crate::policy::{CapturePolicy, DisplayCadence, EffectiveCadence};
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
    width: u32,
    height: u32,
    blob_id: String,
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
        Ok(Self {
            device_id: device_id.into(),
            policy,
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
        let existing = self
            .runtimes
            .get(display_id)
            .and_then(|runtime| runtime.last_frame.clone());
        if let Some(existing) = existing {
            if existing.content_hash == content_hash
                && existing.width == width
                && existing.height == height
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
                    mime_type: "image/png".into(),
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
        let png = encode_png_rgba(width, height, &frame.rgba)?;
        let thumbnail_png = encode_png_rgba(thumbnail.width, thumbnail.height, &thumbnail.rgba)?;
        drop(frame);
        drop(thumbnail);

        let evidence_id = new_id("ve");
        let blob_id = new_id("img");
        let thumb_blob_id = thumbnail_blob_id(&blob_id);
        if let Err(error) = self.blobs.put(&blob_id, &png) {
            let _ = self.delete_blob_if_present(&blob_id);
            return Err(error);
        }
        if let Err(error) = self.blobs.put(&thumb_blob_id, &thumbnail_png) {
            let _ = self.delete_blob_if_present(&blob_id);
            let _ = self.delete_blob_if_present(&thumb_blob_id);
            return Err(error);
        }
        drop(png);
        drop(thumbnail_png);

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
            mime_type: "image/png".into(),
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
                width,
                height,
                blob_id: evidence.blob_id.clone(),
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
