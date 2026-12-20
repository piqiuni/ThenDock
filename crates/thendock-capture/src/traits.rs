use serde::{Deserialize, Serialize};
use thendock_core::{
    CoreError, CoreResult, DisplayInfo, Gap, Timestamp, VisualEvidence, WindowSnapshot,
};

use crate::RawFrame;

/// An open capture session for one display. Dropping the session must release
/// every OS handle and temporary buffer associated with it.
pub trait DisplaySession: Send {
    fn capture(&mut self) -> CoreResult<RawFrame>;
}

/// Platform display enumeration and per-display session creation.
pub trait ScreenSource: Send + Sync {
    fn enumerate_displays(&self) -> CoreResult<Vec<DisplayInfo>>;
    fn open_display(&self, display_id: &str) -> CoreResult<Box<dyn DisplaySession>>;
}

/// Display-local pixel rectangle cleared before any derivative is produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct MaskRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl MaskRegion {
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn validate_within(&self, width: u32, height: u32) -> CoreResult<()> {
        if self.width == 0 || self.height == 0 {
            return Err(CoreError::InvalidInput(
                "privacy mask region must be non-empty".into(),
            ));
        }
        let right = self
            .x
            .checked_add(self.width)
            .ok_or_else(|| CoreError::InvalidInput("privacy mask region overflow".into()))?;
        let bottom = self
            .y
            .checked_add(self.height)
            .ok_or_else(|| CoreError::InvalidInput("privacy mask region overflow".into()))?;
        if right > width || bottom > height {
            return Err(CoreError::InvalidInput(
                "privacy mask region exceeds frame bounds".into(),
            ));
        }
        Ok(())
    }
}

/// Outcome of screening all windows relevant to a single display.
///
/// `Mask` requires the engine to clear every region atomically before hashing,
/// encoding, thumbnailing, OCR or persistence. `Uncertain` is required whenever
/// the gate cannot reliably determine an exact decision; the engine skips that
/// display and records only a fixed safe reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayPrivacy {
    Allowed,
    Mask(Vec<MaskRegion>),
    Excluded,
    Uncertain,
}

/// Privacy decision provider. It receives every visible, non-minimized
/// window; the gate must decide display membership and fail closed when it
/// cannot do so reliably.
pub trait PrivacyGate: Send + Sync {
    fn evaluate(&self, display: &DisplayInfo, windows: &[WindowSnapshot]) -> DisplayPrivacy;
}

/// Downstream OCR boundary. The capture engine calls it only after privacy
/// masking has been applied to the frame pixels.
pub trait OcrInput: Send + Sync {
    fn submit(&self, display_id: &str, frame: &RawFrame) -> CoreResult<()>;
}

/// Why a visual evidence record was removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceRemovalReason {
    UserDelete,
    Expired,
}

/// Persistence boundary for evidence rows, gaps and removal hooks.
///
/// `expired_evidence` must return rows with `captured_at <= cutoff`.
pub trait EvidenceSink: Send + Sync {
    fn save_evidence(&self, evidence: &VisualEvidence) -> CoreResult<()>;
    fn update_evidence(&self, evidence: &VisualEvidence) -> CoreResult<()>;
    fn delete_evidence_record(
        &self,
        evidence: &VisualEvidence,
        reason: EvidenceRemovalReason,
    ) -> CoreResult<()>;

    fn save_gap(&self, gap: &Gap) -> CoreResult<()>;
    fn update_gap(&self, gap: &Gap) -> CoreResult<()>;

    fn evidence(&self, evidence_id: &str) -> CoreResult<Option<VisualEvidence>>;
    fn evidence_for_blob(&self, blob_id: &str) -> CoreResult<Vec<VisualEvidence>>;
    fn expired_evidence(&self, cutoff: Timestamp) -> CoreResult<Vec<VisualEvidence>>;

    /// Hook for cascading deletion of derived data tied to one evidence row.
    fn on_evidence_removed(
        &self,
        evidence: &VisualEvidence,
        reason: EvidenceRemovalReason,
    ) -> CoreResult<()>;
}
