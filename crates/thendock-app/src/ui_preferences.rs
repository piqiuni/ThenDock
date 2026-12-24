use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thendock_capture::{DisplayCadence, DisplayPolicy};
use thendock_core::{CoreError, CoreResult};
use thendock_privacy::{EncryptedJsonStore, KeyProvider};
use thendock_ui::{
    ThemePreference, UiSettingsStore, UiUserPreferences, DEFAULT_MONTHLY_STORAGE_BUDGET_MB,
    DEFAULT_OFFICE_SUITE_PREFERENCE, DEFAULT_QUICK_SEARCH_HOTKEY, DEFAULT_RETENTION_DAYS,
};

const PREFERENCES_ID: &str = "ui-preferences-v1";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct StoredDisplayPolicy {
    enabled: bool,
    cadence: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    interval_secs: Option<u64>,
}

impl StoredDisplayPolicy {
    fn from_policy(policy: DisplayPolicy) -> Self {
        let (cadence, interval_secs) = match policy.cadence {
            DisplayCadence::Auto => ("auto".to_owned(), None),
            DisplayCadence::OnChange => ("on_change".to_owned(), None),
            DisplayCadence::Interval { seconds } => ("interval".to_owned(), Some(seconds)),
        };
        Self {
            enabled: policy.enabled,
            cadence,
            interval_secs,
        }
    }

    fn to_policy(&self) -> CoreResult<DisplayPolicy> {
        let cadence = match self.cadence.as_str() {
            "auto" => DisplayCadence::Auto,
            "on_change" => DisplayCadence::OnChange,
            "interval" => match self.interval_secs {
                Some(seconds) if (5..=3600).contains(&seconds) => {
                    DisplayCadence::Interval { seconds }
                }
                _ => {
                    return Err(CoreError::InvalidInput(
                        "stored display interval_secs must be between 5 and 3600".to_owned(),
                    ))
                }
            },
            other => {
                return Err(CoreError::InvalidInput(format!(
                    "unknown stored display cadence `{other}`"
                )))
            }
        };
        Ok(DisplayPolicy {
            enabled: self.enabled,
            cadence,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct StoredAgentSourceSetting {
    pub(crate) enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct StoredAiProviderSetting {
    pub(crate) enabled: bool,
    pub(crate) program: String,
    #[serde(default)]
    pub(crate) args: Vec<String>,
}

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
    #[serde(default)]
    display_policies: BTreeMap<String, StoredDisplayPolicy>,
    #[serde(default)]
    agent_sources: BTreeMap<String, StoredAgentSourceSetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ai_provider: Option<StoredAiProviderSetting>,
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
            display_policies: BTreeMap::new(),
            agent_sources: BTreeMap::new(),
            ai_provider: None,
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

    pub(crate) fn load_display_policies(&self) -> CoreResult<BTreeMap<String, DisplayPolicy>> {
        let Some(stored) = self.load_stored()? else {
            return Ok(BTreeMap::new());
        };
        let mut out = BTreeMap::new();
        for (display_id, entry) in stored.display_policies {
            out.insert(display_id, entry.to_policy()?);
        }
        Ok(out)
    }

    pub(crate) fn save_display_policy(
        &self,
        display_id: &str,
        policy: DisplayPolicy,
    ) -> CoreResult<()> {
        let mut stored = self.load_stored()?.unwrap_or_default();
        stored.display_policies.insert(
            display_id.to_owned(),
            StoredDisplayPolicy::from_policy(policy),
        );
        self.store.put(PREFERENCES_ID, &stored)
    }

    pub(crate) fn load_agent_sources(
        &self,
    ) -> CoreResult<BTreeMap<String, StoredAgentSourceSetting>> {
        Ok(self
            .load_stored()?
            .map(|stored| stored.agent_sources)
            .unwrap_or_default())
    }

    pub(crate) fn save_agent_source(
        &self,
        source: &str,
        setting: StoredAgentSourceSetting,
    ) -> CoreResult<()> {
        let mut stored = self.load_stored()?.unwrap_or_default();
        stored.agent_sources.insert(source.to_owned(), setting);
        self.store.put(PREFERENCES_ID, &stored)
    }

    pub(crate) fn load_ai_provider(&self) -> CoreResult<Option<StoredAiProviderSetting>> {
        Ok(self.load_stored()?.and_then(|stored| stored.ai_provider))
    }

    pub(crate) fn save_ai_provider(
        &self,
        setting: Option<StoredAiProviderSetting>,
    ) -> CoreResult<()> {
        let mut stored = self.load_stored()?.unwrap_or_default();
        stored.ai_provider = setting;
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
