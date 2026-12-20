use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thendock_core::{CoreError, CoreResult};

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
        match self.store.get::<ConsentRecord>(RECORD_ID) {
            Ok(record) if record.schema_version == SCHEMA_VERSION => match record.state {
                RecordingConsentState::Granted => RecordingConsentState::Granted,
                RecordingConsentState::Denied => RecordingConsentState::Denied,
                RecordingConsentState::Undecided | RecordingConsentState::Unknown => {
                    RecordingConsentState::Unknown
                }
            },
            Err(CoreError::NotFound(_)) => RecordingConsentState::Undecided,
            Ok(_) | Err(_) => RecordingConsentState::Unknown,
        }
    }

    pub fn save(&self, state: RecordingConsentState) -> CoreResult<()> {
        if state == RecordingConsentState::Unknown {
            return Err(CoreError::InvalidInput(
                "unknown_recording_consent_cannot_be_saved".into(),
            ));
        }
        self.store.put(
            RECORD_ID,
            &ConsentRecord {
                schema_version: SCHEMA_VERSION,
                state,
            },
        )
    }
}
