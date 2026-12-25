//! Privacy rules, recording control, encryption, authorization and data lifecycle.

pub mod audit;
pub mod blob_store;
pub mod consent;
pub mod control;
pub mod crypto;
#[cfg(windows)]
pub mod dpapi;
mod fsutil;
pub mod grants;
pub mod lifecycle;
pub mod policy;
pub mod presence;
pub mod rules;

pub use audit::{AuditLog, SafeAuditDetail};
pub use blob_store::{EncryptedBlobStore, EncryptedJsonStore, EncryptedTempStore, TempArtifact};
pub use consent::{
    EncryptedRecordingConsentStore, RecordingConsentSnapshot, RecordingConsentState,
};
pub use control::{PauseMode, RecordingController, RecordingStatus, SubscriptionId};
pub use crypto::{
    decrypt_with_passphrase, encrypt_with_passphrase, sha256_hex, FieldCipher, KeyProtector,
    KeyProvider, MasterKey, PassphraseConfig, PassphraseKeyProvider, ProtectedKeyProvider,
    SecretBytes, MASTER_KEY_LEN,
};
#[cfg(windows)]
pub use dpapi::DpapiKeyProtector;
pub use grants::{GrantRegistry, NoopPendingTasks, PendingTasks};
pub use lifecycle::{validate_delete_filter, DeleteConfirmation, LifecycleService};
pub use policy::ExclusionPolicy;
pub use presence::{PresenceVerification, UserPresenceVerifier, WindowsHelloVerifier};
pub use rules::{
    default_rules, recommended_privacy_templates, rule_matches, InputCollectionPolicy,
    PrivacyRuleTemplate, PrivacyWindow, ScreenPrivacyDecision, WindowContext, WindowVisibility,
};
