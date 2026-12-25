use std::path::PathBuf;

use serde_json::{Map, Value};
use thendock_core::{
    Capabilities, CapabilitySupport, CoreError, CoreResult, Observation, RestoreTarget, SourceKind,
    SourceRef, Timestamp, VersionEvidence,
};

use crate::office::OfficeApp;
use crate::positions::OfficePosition;
use crate::probe::FileMetadata;
use crate::safety::{
    classify_remote_target, validate_path_text, validate_shell_identifier, RemoteTargetState,
};
use crate::terminal::TerminalApp;
use crate::version::file_metadata_version_evidence;

#[derive(Debug, Clone)]
pub struct TerminalObservationSpec {
    pub id: String,
    pub device_id: String,
    pub observed_at: Timestamp,
    pub recorded_at: Timestamp,
    pub app: TerminalApp,
    pub cwd: PathBuf,
    pub shell: Option<String>,
    pub remote_target: Option<String>,
    pub title: Option<String>,
    pub app_version: Option<String>,
}

impl TerminalObservationSpec {
    pub fn new(
        id: impl Into<String>,
        device_id: impl Into<String>,
        app: TerminalApp,
        cwd: impl Into<PathBuf>,
        observed_at: Timestamp,
    ) -> Self {
        Self {
            id: id.into(),
            device_id: device_id.into(),
            recorded_at: observed_at,
            observed_at,
            app,
            cwd: cwd.into(),
            shell: None,
            remote_target: None,
            title: None,
            app_version: None,
        }
    }

    pub fn with_shell(mut self, shell: impl Into<String>) -> Self {
        self.shell = Some(shell.into());
        self
    }

    pub fn with_remote_target(mut self, remote_target: impl Into<String>) -> Self {
        self.remote_target = Some(remote_target.into());
        self
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn with_app_version(mut self, version: impl Into<String>) -> Self {
        self.app_version = Some(version.into());
        self
    }
}

pub fn build_terminal_observation(spec: TerminalObservationSpec) -> CoreResult<Observation> {
    let cwd = spec
        .cwd
        .to_str()
        .ok_or_else(|| CoreError::InvalidInput("working directory is not valid UTF-8".to_owned()))?
        .to_owned();
    validate_path_text(&cwd, "working directory")?;
    let shell = spec
        .shell
        .clone()
        .unwrap_or_else(|| spec.app.adapter_id().to_owned());
    validate_shell_identifier(&shell)?;
    let remote_target = match spec.remote_target.as_deref() {
        Some(raw) => match classify_remote_target(raw) {
            RemoteTargetState::None => None,
            RemoteTargetState::Safe(target) => Some(target),
            RemoteTargetState::Withheld | RemoteTargetState::Invalid => {
                return Err(CoreError::InvalidInput(
                    "remote_target must not contain credentials or control characters".to_owned(),
                ));
            }
        },
        None => None,
    };
    let remote_present = remote_target.is_some();
    let version = spec.app_version.clone().map(|value| VersionEvidence {
        kind: "app_version".to_owned(),
        value,
        detail: Some("observed application version".to_owned()),
        observed_at: Some(spec.observed_at),
    });
    let mut source = SourceRef::new(SourceKind::Terminal, spec.app.adapter_id());
    if let Some(version) = &spec.app_version {
        source = source.with_version(version.clone());
    }
    let notes = format!(
        "{} version: {}; local directory launch only; {}; credentials and commands are never stored or replayed",
        spec.app.display_name(),
        spec.app_version.as_deref().unwrap_or("unknown"),
        if remote_present {
            "remote target is metadata-only and will not be reconnected"
        } else {
            "no remote target recorded"
        },
    );
    let capabilities = Capabilities {
        record: CapabilitySupport::Supported,
        search: CapabilitySupport::Supported,
        reopen: if remote_present {
            CapabilitySupport::ViewOnly
        } else {
            CapabilitySupport::Supported
        },
        locate: if remote_present {
            CapabilitySupport::ViewOnly
        } else {
            CapabilitySupport::Supported
        },
        notes: Some(notes),
    };
    let mut metadata = Map::new();
    metadata.insert("cwd".to_owned(), Value::String(cwd.clone()));
    metadata.insert("shell".to_owned(), Value::String(shell.clone()));
    metadata.insert(
        "remote_target".to_owned(),
        remote_target
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    let restore = RestoreTarget {
        kind: "directory".to_owned(),
        value: cwd.clone(),
        app: Some(spec.app.adapter_id().to_owned()),
        remote_target: remote_target.clone(),
        metadata: Value::Object(metadata),
        ..RestoreTarget::default()
    };
    let mut payload = Map::new();
    payload.insert("cwd".to_owned(), Value::String(cwd.clone()));
    payload.insert("shell".to_owned(), Value::String(shell));
    payload.insert(
        "remote_target".to_owned(),
        remote_target.map(Value::String).unwrap_or(Value::Null),
    );
    let title = spec.title.or_else(|| {
        spec.cwd
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
    });
    let object_id = format!("{}:{}", spec.app.adapter_id(), spec.cwd.to_string_lossy());
    Ok(Observation {
        id: spec.id,
        device_id: spec.device_id,
        source,
        object_id,
        observed_at: spec.observed_at,
        recorded_at: spec.recorded_at,
        capabilities,
        title,
        app: Some(spec.app.adapter_id().to_owned()),
        project: None,
        uri: None,
        searchable_text: None,
        version,
        git: None,
        restore: Some(restore),
        payload: Value::Object(payload),
    })
}

#[derive(Debug, Clone)]
pub struct OfficeObservationSpec {
    pub id: String,
    pub device_id: String,
    pub observed_at: Timestamp,
    pub recorded_at: Timestamp,
    pub app: OfficeApp,
    pub document: PathBuf,
    pub position: Option<OfficePosition>,
    pub file_metadata: Option<FileMetadata>,
    pub app_version: Option<String>,
    pub title: Option<String>,
    pub capabilities: Option<Capabilities>,
}

impl OfficeObservationSpec {
    pub fn new(
        id: impl Into<String>,
        device_id: impl Into<String>,
        app: OfficeApp,
        document: impl Into<PathBuf>,
        observed_at: Timestamp,
    ) -> Self {
        Self {
            id: id.into(),
            device_id: device_id.into(),
            recorded_at: observed_at,
            observed_at,
            app,
            document: document.into(),
            position: None,
            file_metadata: None,
            app_version: None,
            title: None,
            capabilities: None,
        }
    }

    pub fn with_position(mut self, position: OfficePosition) -> Self {
        self.position = Some(position);
        self
    }

    pub fn with_file_metadata(mut self, metadata: FileMetadata) -> Self {
        self.file_metadata = Some(metadata);
        self
    }

    pub fn with_app_version(mut self, version: impl Into<String>) -> Self {
        self.app_version = Some(version.into());
        self
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn with_capabilities(mut self, capabilities: Capabilities) -> Self {
        self.capabilities = Some(capabilities);
        self
    }
}

pub fn build_office_observation(spec: OfficeObservationSpec) -> CoreResult<Observation> {
    let document = spec
        .document
        .to_str()
        .ok_or_else(|| CoreError::InvalidInput("document path is not valid UTF-8".to_owned()))?
        .to_owned();
    validate_path_text(&document, "document path")?;
    if let Some(position) = &spec.position {
        let matches = matches!(
            (spec.app, position),
            (OfficeApp::Word, OfficePosition::Word(_))
                | (OfficeApp::Excel, OfficePosition::Excel { .. })
                | (OfficeApp::PowerPoint, OfficePosition::PowerPoint { .. })
        );
        if !matches {
            return Err(CoreError::InvalidInput(
                "position type does not match the Office application".to_owned(),
            ));
        }
    }
    let version = match &spec.file_metadata {
        Some(metadata) => {
            if !metadata.exists || !metadata.is_file {
                return Err(CoreError::InvalidInput(
                    "observed Office document metadata must describe an existing file".to_owned(),
                ));
            }
            Some(file_metadata_version_evidence(
                metadata,
                Some(spec.observed_at),
            ))
        }
        None => None,
    };
    let mut source = SourceRef::new(SourceKind::Office, spec.app.adapter_id());
    if let Some(app_version) = &spec.app_version {
        source = source.with_version(app_version.clone());
    }
    let capabilities = spec.capabilities.unwrap_or_else(|| Capabilities {
        record: CapabilitySupport::Supported,
        search: CapabilitySupport::Partial,
        reopen: CapabilitySupport::Supported,
        locate: if spec.position.is_some() {
            CapabilitySupport::Unknown
        } else {
            CapabilitySupport::Unsupported
        },
        notes: Some(format!(
            "{} version: {}; metadata and position recorded; locate support is determined by the configured restorer",
            spec.app.display_name(),
            spec.app_version.as_deref().unwrap_or("unknown"),
        )),
    });
    let mut metadata = Map::new();
    metadata.insert("document_path".to_owned(), Value::String(document.clone()));
    let restore = RestoreTarget {
        kind: "office_document".to_owned(),
        value: document.clone(),
        app: Some(spec.app.adapter_id().to_owned()),
        position: spec.position.as_ref().map(OfficePosition::to_json),
        metadata: Value::Object(metadata),
        ..RestoreTarget::default()
    };
    let title = spec.title.or_else(|| {
        spec.document
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
    });
    Ok(Observation {
        id: spec.id,
        device_id: spec.device_id,
        source,
        object_id: document,
        observed_at: spec.observed_at,
        recorded_at: spec.recorded_at,
        capabilities,
        title,
        app: Some(spec.app.adapter_id().to_owned()),
        project: None,
        uri: None,
        searchable_text: None,
        version,
        git: None,
        restore: Some(restore),
        payload: Value::Null,
    })
}
