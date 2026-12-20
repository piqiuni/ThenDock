use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thendock_core::{CoreError, CoreResult};

use crate::fsutil::random_id;
use crate::{EncryptedJsonStore, KeyProvider};

const RECORD_ID: &str = "recording-consent-v1";
const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingConsentState {
    Undecided,
    Granted,
    Denied,
    Unknown,
}

impl RecordingConsentState {
    pub const fn allows_capture(self) -> bool {
        matches!(self, Self::Granted)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Undecided => "undecided",
            Self::Granted => "granted",
            Self::Denied => "denied",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct ConsentRecord {
    schema_version: u32,
    state: RecordingConsentState,
    #[serde(default)]
    transition_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingConsentSnapshot {
    pub state: RecordingConsentState,
    pub transition_id: String,
}

impl RecordingConsentSnapshot {
    fn missing() -> Self {
        Self {
            state: RecordingConsentState::Undecided,
            transition_id: "missing-v1".into(),
        }
    }

    fn unknown() -> Self {
        Self {
            state: RecordingConsentState::Unknown,
            transition_id: "unavailable-v1".into(),
        }
    }
}

#[derive(Clone)]
pub struct EncryptedRecordingConsentStore {
    store: EncryptedJsonStore,
}

impl EncryptedRecordingConsentStore {
    pub fn new(root: impl Into<std::path::PathBuf>, keys: Arc<dyn KeyProvider>) -> Self {
        Self {
            store: EncryptedJsonStore::new(root, keys),
        }
    }

    /// Missing consent is undecided; malformed, unsupported or unreadable
    /// records are unknown. Both states fail closed in the recording controller.
    pub fn status(&self) -> RecordingConsentState {
        self.snapshot().state
    }

    pub fn snapshot(&self) -> RecordingConsentSnapshot {
        match self.store.get::<ConsentRecord>(RECORD_ID) {
            Ok(record) if record.schema_version == SCHEMA_VERSION => {
                if record.state == RecordingConsentState::Unknown {
                    return RecordingConsentSnapshot::unknown();
                }
                let transition_id = if record.transition_id.is_empty() {
                    format!("legacy-v1:{}", record.state.as_str())
                } else {
                    record.transition_id
                };
                RecordingConsentSnapshot {
                    state: record.state,
                    transition_id,
                }
            }
            Err(CoreError::NotFound(_)) => RecordingConsentSnapshot::missing(),
            Ok(_) | Err(_) => RecordingConsentSnapshot::unknown(),
        }
    }

    pub fn save(&self, state: RecordingConsentState) -> CoreResult<()> {
        if state == RecordingConsentState::Unknown {
            return Err(CoreError::InvalidInput(
                "unknown_recording_consent_cannot_be_saved".into(),
            ));
        }
        let transition_id = random_id(16)?;
        self.store.put(
            RECORD_ID,
            &ConsentRecord {
                schema_version: SCHEMA_VERSION,
                state,
                transition_id,
            },
        )
    }
}
