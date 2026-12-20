use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thendock_core::{CoreError, CoreResult};
use thendock_privacy::{EncryptedJsonStore, KeyProvider};
use thendock_ui::{ThemePreference, UiSettingsStore};

const PREFERENCES_ID: &str = "ui-preferences-v1";

#[derive(Debug, Serialize, Deserialize)]
struct StoredUiPreferences {
    theme: ThemePreference,
}

pub(crate) struct EncryptedUiSettings {
    store: EncryptedJsonStore,
}

impl EncryptedUiSettings {
    pub(crate) fn new(
        directory: impl Into<std::path::PathBuf>,
        keys: Arc<dyn KeyProvider>,
    ) -> Self {
        Self {
            store: EncryptedJsonStore::new(directory, keys),
        }
    }
}

impl UiSettingsStore for EncryptedUiSettings {
    fn load_theme(&self) -> CoreResult<Option<ThemePreference>> {
        match self.store.get::<StoredUiPreferences>(PREFERENCES_ID) {
            Ok(preferences) => Ok(Some(preferences.theme)),
            Err(CoreError::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn save_theme(&self, theme: ThemePreference) -> CoreResult<()> {
        self.store
            .put(PREFERENCES_ID, &StoredUiPreferences { theme })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use tempfile::TempDir;
    use thendock_privacy::{PassphraseConfig, PassphraseKeyProvider};

    #[test]
    fn encrypted_theme_preference_roundtrips_without_plaintext_and_fails_when_locked() {
        let temp = TempDir::new().expect("temp dir");
        let provider = Arc::new(
            PassphraseKeyProvider::create_with_config(
                "synthetic-ui-preference-passphrase",
                PassphraseConfig::fast_for_tests(),
            )
            .expect("create synthetic key"),
        );
        provider
            .unlock("synthetic-ui-preference-passphrase")
            .expect("unlock synthetic key");
        let first = EncryptedUiSettings::new(temp.path().join("preferences"), provider.clone());
        assert_eq!(first.load_theme().expect("empty preference"), None);
        first
            .save_theme(ThemePreference::Dark)
            .expect("save encrypted theme");

        let reopened = EncryptedUiSettings::new(temp.path().join("preferences"), provider.clone());
        assert_eq!(
            reopened.load_theme().expect("load encrypted theme"),
            Some(ThemePreference::Dark)
        );
        let file = fs::read_dir(temp.path().join("preferences"))
            .expect("preference directory")
            .next()
            .expect("preference file")
            .expect("preference entry")
            .path();
        let envelope = fs::read(file).expect("encrypted preference bytes");
        assert!(!envelope.windows(4).any(|bytes| bytes == b"dark"));
        assert!(!envelope.windows(7).any(|bytes| bytes == b"\"theme\""));

        provider.lock();
        assert!(reopened.load_theme().is_err());
        assert!(reopened.save_theme(ThemePreference::Light).is_err());
    }
}
