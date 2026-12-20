use thendock_core::CoreResult;

use crate::lifecycle::ThemePreference;

/// Durable preferences owned by the local UI. Implementations live in the
/// composition root so this crate stays independent of encryption storage.
pub trait UiSettingsStore: Send + Sync {
    fn load_theme(&self) -> CoreResult<Option<ThemePreference>>;
    fn save_theme(&self, theme: ThemePreference) -> CoreResult<()>;
}
