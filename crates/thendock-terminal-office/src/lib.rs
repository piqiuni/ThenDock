//! Terminal and Office restore adapters for ThenDock Beta.
//!
//! Previews are side-effect free. Execution uses explicit program/argv arrays
//! only after a confirmed plan, never overwrites documents and never reconnects
//! remote terminal targets or replays commands.

pub mod builders;
pub mod harness;
pub mod launcher;
pub mod office;
pub mod positions;
pub mod probe;
pub mod restorer;
pub mod terminal;
pub mod testing;
pub mod version;

mod app_probe;
mod safety;
mod system_probe;

pub use app_probe::{DynamicOfficeSuiteAppProbe, SystemAppProbe};
pub use builders::{
    build_office_observation, build_terminal_observation, OfficeObservationSpec,
    TerminalObservationSpec,
};
pub use harness::{execute_confirmed, preview_plan};
pub use launcher::{
    LaunchError, LaunchOutcome, LaunchRequest, ProcessLauncher, SystemProcessLauncher,
};
pub use office::{ExcelAdapter, OfficeApp, PowerPointAdapter, WordAdapter};
pub use positions::{
    parse_office_position, OfficePosition, PositionParseError, WordReadingPosition,
};
pub use probe::{
    AppInfo, AppProbe, FileMetadata, FileProbe, OfficeSuite, OfficeSuiteSelection, ProbeError,
    OFFICE_SUITE_ENV,
};
pub use restorer::{
    NoOfficePositionRestorer, OfficeDocumentOpenBaseline, OfficePositionRequest,
    OfficePositionRestorer, PositionRestoreError, PositionRestoreOutcome,
    SystemOfficePositionRestorer,
};
pub use system_probe::SystemFileProbe;
pub use terminal::{
    PebrelAdapter, PowerShellAdapter, TabbyAdapter, TerminalApp, WindowsTerminalAdapter, WslAdapter,
};
pub use version::{compare_file_version, file_metadata_version_evidence, metadata_version_value};
