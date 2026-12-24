use thendock_core::CoreResult;

pub(crate) trait AutostartController: Send + Sync {
    fn set_enabled(&self, enabled: bool) -> CoreResult<()>;
}

/// No-op controller used in isolated/test runtimes so automated checks never
/// mutate the host user's Windows Run registry key.
pub(crate) struct NoopAutostartController;

impl AutostartController for NoopAutostartController {
    fn set_enabled(&self, _enabled: bool) -> CoreResult<()> {
        Ok(())
    }
}

#[cfg(windows)]
pub(crate) struct WindowsAutostartController;

#[cfg(windows)]
impl AutostartController for WindowsAutostartController {
    fn set_enabled(&self, enabled: bool) -> CoreResult<()> {
        use thendock_core::CoreError;
        use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
        use winreg::RegKey;

        const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
        const VALUE_NAME: &str = "ThenDock";

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key = hkcu
            .open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE)
            .map_err(|error| CoreError::Unavailable(format!("autostart registry open: {error}")))?;
        if enabled {
            let exe = std::env::current_exe()
                .map_err(|error| CoreError::Unavailable(format!("current_exe: {error}")))?;
            let command = format!("\"{}\" tray", exe.display());
            key.set_value(VALUE_NAME, &command)
                .map_err(|error| CoreError::Storage(format!("autostart registry write: {error}")))
        } else {
            match key.delete_value(VALUE_NAME) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(CoreError::Storage(format!(
                    "autostart registry delete: {error}"
                ))),
            }
        }
    }
}

pub(crate) fn default_autostart_controller(
    isolated: bool,
) -> std::sync::Arc<dyn AutostartController> {
    if isolated || std::env::var_os("THENDOCK_TEST_KDF").is_some() {
        return std::sync::Arc::new(NoopAutostartController);
    }
    #[cfg(windows)]
    {
        std::sync::Arc::new(WindowsAutostartController)
    }
    #[cfg(not(windows))]
    {
        std::sync::Arc::new(NoopAutostartController)
    }
}
