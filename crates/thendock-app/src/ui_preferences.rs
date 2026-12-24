use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thendock_core::{CoreError, CoreResult};
use thendock_privacy::{EncryptedJsonStore, KeyProvider};
use thendock_ui::{
    ThemePreference, UiSettingsStore, UiUserPreferences, DEFAULT_MONTHLY_STORAGE_BUDGET_MB,
    DEFAULT_OFFICE_SUITE_PREFERENCE, DEFAULT_QUICK_SEARCH_HOTKEY, DEFAULT_RETENTION_DAYS,
};

const PREFERENCES_ID: &str = "ui-preferences-v1";

#[derive(Debug, Serialize, Deserialize)]
struct StoredUiPreferences {
    #[serde(default)]
    theme: ThemePreference,
    #[serde(default = "default_retention_days")]
    retention_days: u32,
    #[serde(default = "default_monthly_storage_budget_mb")]
    monthly_storage_budget_mb: u64,
    #[serde(default)]
    autostart_enabled: bool,
    #[serde(default = "default_quick_search_hotkey")]
    quick_search_hotkey: String,
    #[serde(default = "default_office_suite_preference")]
    office_suite_preference: String,
}

fn default_retention_days() -> u32 {
    DEFAULT_RETENTION_DAYS
}

fn default_monthly_storage_budget_mb() -> u64 {
    DEFAULT_MONTHLY_STORAGE_BUDGET_MB
}

fn default_quick_search_hotkey() -> String {
    DEFAULT_QUICK_SEARCH_HOTKEY.to_owned()
}

fn default_office_suite_preference() -> String {
    DEFAULT_OFFICE_SUITE_PREFERENCE.to_owned()
}

impl Default for StoredUiPreferences {
    fn default() -> Self {
        Self {
            theme: ThemePreference::System,
            retention_days: DEFAULT_RETENTION_DAYS,
            monthly_storage_budget_mb: DEFAULT_MONTHLY_STORAGE_BUDGET_MB,
            autostart_enabled: false,
            quick_search_hotkey: DEFAULT_QUICK_SEARCH_HOTKEY.to_owned(),
            office_suite_preference: DEFAULT_OFFICE_SUITE_PREFERENCE.to_owned(),
        }
    }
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

    fn load_stored(&self) -> CoreResult<Option<StoredUiPreferences>> {
        match self.store.get::<StoredUiPreferences>(PREFERENCES_ID) {
            Ok(preferences) => Ok(Some(preferences)),
            Err(CoreError::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn load_preferences(&self) -> CoreResult<UiUserPreferences> {
        let Some(stored) = self.load_stored()? else {
            return Ok(UiUserPreferences::default());
        };
        let prefs = UiUserPreferences {
            retention_days: stored.retention_days,
            monthly_storage_budget_mb: stored.monthly_storage_budget_mb,
            autostart_enabled: stored.autostart_enabled,
            quick_search_hotkey: stored.quick_search_hotkey,
            office_suite_preference: stored.office_suite_preference,
        };
        prefs.validate()?;
        Ok(prefs)
    }

    pub(crate) fn save_preferences(&self, prefs: &UiUserPreferences) -> CoreResult<()> {
        prefs.validate()?;
        let mut stored = self.load_stored()?.unwrap_or_default();
        stored.retention_days = prefs.retention_days;
        stored.monthly_storage_budget_mb = prefs.monthly_storage_budget_mb;
        stored.autostart_enabled = prefs.autostart_enabled;
        stored.quick_search_hotkey = prefs.quick_search_hotkey.trim().to_owned();
        stored.office_suite_preference = prefs.office_suite_preference.clone();
        self.store.put(PREFERENCES_ID, &stored)
    }
}

impl UiSettingsStore for EncryptedUiSettings {
    fn load_theme(&self) -> CoreResult<Option<ThemePreference>> {
        Ok(self.load_stored()?.map(|preferences| preferences.theme))
    }

    fn save_theme(&self, theme: ThemePreference) -> CoreResult<()> {
        let mut stored = self.load_stored()?.unwrap_or_default();
        stored.theme = theme;
        self.store.put(PREFERENCES_ID, &stored)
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
