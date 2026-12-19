use thendock_core::{CoreResult, DisplayInfo, Gap, Timestamp, VisualEvidence, WindowSnapshot};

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

/// Outcome of screening all windows relevant to a single display.
///
/// `Uncertain` is required whenever the gate cannot reliably determine that a
/// sensitive region will be excluded or masked. The engine skips that display
/// and records only the safe reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayPrivacy {
    Allowed,
    Excluded,
    Uncertain,
}

/// Privacy decision provider. It receives only windows intersecting the
/// display (plus windows with unknown bounds, conservatively).
pub trait PrivacyGate: Send + Sync {
    fn evaluate(&self, display: &DisplayInfo, windows: &[WindowSnapshot]) -> DisplayPrivacy;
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
