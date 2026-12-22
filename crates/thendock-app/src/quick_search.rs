use std::sync::Arc;

use thendock_ui::{
    GlobalHotkey, GlobalHotkeyRegistrar, HotkeyCallback, HotkeyError, HotkeyRegistration,
    QuickSearchController,
};

/// Registers the exact `Ctrl+Alt+K` chord on the resident host. The callback
/// only dispatches through the controller, which owns overlay open/focus state
/// and delegates all process/session reuse to its [`thendock_ui::UiShellHost`].
pub fn register_quick_search_hotkey(
    registrar: &dyn GlobalHotkeyRegistrar,
    controller: Arc<QuickSearchController>,
) -> Result<Box<dyn HotkeyRegistration>, HotkeyError> {
    let callback: HotkeyCallback = Arc::new(move || {
        let _ = controller.trigger();
    });
    registrar.register(GlobalHotkey::quick_search(), callback)
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex,
    };

    use thendock_core::CoreResult;
    use thendock_ui::{GlobalHotkey, HotkeyCallback, UiShellCommand, UiShellHost};

    use super::*;

    #[derive(Default)]
    struct RecordingHost {
        commands: Mutex<Vec<UiShellCommand>>,
    }

    impl UiShellHost for RecordingHost {
        fn dispatch(&self, command: UiShellCommand) -> CoreResult<()> {
            self.commands.lock().expect("command lock").push(command);
            Ok(())
        }
    }

    #[derive(Default)]
    struct RegistrationState {
        hotkey: Mutex<Option<GlobalHotkey>>,
        callback: Mutex<Option<HotkeyCallback>>,
        unregistrations: AtomicUsize,
    }

    struct FakeRegistration {
        state: Arc<RegistrationState>,
        active: AtomicBool,
    }

    impl HotkeyRegistration for FakeRegistration {
        fn unregister(&self) -> Result<(), HotkeyError> {
            if self.active.swap(false, Ordering::SeqCst) {
                self.state.unregistrations.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        }

        fn is_active(&self) -> bool {
            self.active.load(Ordering::SeqCst)
        }
    }

    struct FakeRegistrar {
        state: Arc<RegistrationState>,
        fail: bool,
    }

    impl GlobalHotkeyRegistrar for FakeRegistrar {
        fn register(
            &self,
            hotkey: GlobalHotkey,
            callback: HotkeyCallback,
        ) -> Result<Box<dyn HotkeyRegistration>, HotkeyError> {
            if self.fail {
                return Err(HotkeyError::RegistrationFailed(
                    "synthetic_hotkey_conflict".into(),
                ));
            }
            *self.state.hotkey.lock().expect("hotkey lock") = Some(hotkey);
            *self.state.callback.lock().expect("callback lock") = Some(callback);
            Ok(Box::new(FakeRegistration {
                state: Arc::clone(&self.state),
                active: AtomicBool::new(true),
            }))
        }
    }

    #[test]
    fn registration_uses_ctrl_alt_k_and_repeated_activation_focuses_the_same_overlay() {
        let registration = Arc::new(RegistrationState::default());
        let registrar = FakeRegistrar {
            state: Arc::clone(&registration),
            fail: false,
        };
        let host = Arc::new(RecordingHost::default());
        let controller = Arc::new(QuickSearchController::new(host.clone()));
        let active = register_quick_search_hotkey(&registrar, controller)
            .expect("register synthetic hotkey");

        assert_eq!(
            registration.hotkey.lock().expect("hotkey lock").clone(),
            Some(GlobalHotkey::quick_search())
        );
        assert!(active.is_active());
        let callback = registration
            .callback
            .lock()
            .expect("callback lock")
            .clone()
            .expect("registered callback");
        callback();
        callback();
        callback();

        assert_eq!(
            *host.commands.lock().expect("command lock"),
            vec![
                UiShellCommand::OpenQuickSearch,
                UiShellCommand::FocusQuickSearch,
                UiShellCommand::FocusQuickSearch,
            ]
        );
        active.unregister().expect("unregister synthetic hotkey");
        assert_eq!(registration.unregistrations.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn registration_failure_is_reported_without_a_callback_path() {
        let registration = Arc::new(RegistrationState::default());
        let registrar = FakeRegistrar {
            state: Arc::clone(&registration),
            fail: true,
        };
        let host = Arc::new(RecordingHost::default());
        let controller = Arc::new(QuickSearchController::new(host));
        let result = register_quick_search_hotkey(&registrar, controller);
        assert!(result.is_err());
        let error = result.err().expect("synthetic hotkey conflict");
        assert!(error.to_string().contains("synthetic_hotkey_conflict"));
        assert!(registration
            .callback
            .lock()
            .expect("callback lock")
            .is_none());
    }
}
