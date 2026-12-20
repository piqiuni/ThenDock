use std::path::PathBuf;

use thendock_core::CapabilitySupport;
use thiserror::Error;

use crate::office::OfficeApp;
use crate::positions::OfficePosition;

#[derive(Debug, Clone, PartialEq)]
pub struct OfficePositionRequest {
    pub app: OfficeApp,
    pub document: PathBuf,
    pub position: OfficePosition,
    pub process_id: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionRestoreOutcome {
    pub verified: bool,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Error)]
pub enum PositionRestoreError {
    #[error("position restore is unsupported for {0}")]
    Unsupported(String),
    #[error("position restore failed: {0}")]
    Failed(String),
}

/// Optional Office automation boundary. Real COM/UI Automation support can be
/// injected without changing the restore adapters.
pub trait OfficePositionRestorer: Send + Sync {
    fn support(&self, app: OfficeApp) -> CapabilitySupport;
    fn restore_position(
        &self,
        request: &OfficePositionRequest,
    ) -> Result<PositionRestoreOutcome, PositionRestoreError>;
}

/// Explicit degraded implementation used until a verified Office locator exists.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoOfficePositionRestorer;

impl OfficePositionRestorer for NoOfficePositionRestorer {
    fn support(&self, _app: OfficeApp) -> CapabilitySupport {
        CapabilitySupport::Unsupported
    }

    fn restore_position(
        &self,
        request: &OfficePositionRequest,
    ) -> Result<PositionRestoreOutcome, PositionRestoreError> {
        Err(PositionRestoreError::Unsupported(
            request.app.display_name().to_owned(),
        ))
    }
}
