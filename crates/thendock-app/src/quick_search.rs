use std::sync::{Arc, Mutex};

use thendock_core::{CoreError, CoreResult};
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
    register_quick_search_hotkey_chord(registrar, controller, GlobalHotkey::quick_search())
}

pub fn register_quick_search_hotkey_chord(
    registrar: &dyn GlobalHotkeyRegistrar,
    controller: Arc<QuickSearchController>,
    hotkey: GlobalHotkey,
) -> Result<Box<dyn HotkeyRegistration>, HotkeyError> {
    let callback: HotkeyCallback = Arc::new(move || {
        let _ = controller.trigger();
    });
    registrar.register(hotkey, callback)
}

/// Owns the active global quick-search hotkey registration and supports safe
/// runtime rebinding with rollback to the previous chord if registration fails.
pub(crate) struct ManagedQuickSearchHotkey {
    registrar: Arc<dyn GlobalHotkeyRegistrar>,
    controller: Arc<QuickSearchController>,
    state: Mutex<Option<(GlobalHotkey, Box<dyn HotkeyRegistration>)>>,
}

impl ManagedQuickSearchHotkey {
    pub(crate) fn new(
        registrar: Arc<dyn GlobalHotkeyRegistrar>,
        controller: Arc<QuickSearchController>,
        initial: GlobalHotkey,
    ) -> Result<Self, HotkeyError> {
        let registration = register_quick_search_hotkey_chord(
            registrar.as_ref(),
            controller.clone(),
            initial.clone(),
        )?;
        Ok(Self {
            registrar,
            controller,
            state: Mutex::new(Some((initial, registration))),
        })
    }

    #[cfg(test)]
    pub(crate) fn current(&self) -> Option<GlobalHotkey> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(|(chord, _)| chord.clone())
    }

    pub(crate) fn rebind(&self, next: GlobalHotkey) -> CoreResult<()> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some((previous, old_registration)) = guard.take() else {
            return Err(CoreError::Unavailable(
                "quick-search hotkey manager is not active".to_owned(),
            ));
        };
        if previous == next {
            *guard = Some((previous, old_registration));
            return Ok(());
        }
        let _ = old_registration.unregister();
        drop(old_registration);
        match register_quick_search_hotkey_chord(
            self.registrar.as_ref(),
            self.controller.clone(),
            next.clone(),
        ) {
            Ok(new_registration) => {
                *guard = Some((next, new_registration));
                Ok(())
            }
            Err(error) => {
                if let Ok(restored) = register_quick_search_hotkey_chord(
                    self.registrar.as_ref(),
                    self.controller.clone(),
                    previous.clone(),
                ) {
                    *guard = Some((previous, restored));
                }
                Err(CoreError::Unavailable(format!(
                    "failed to register quick-search hotkey `{}`: {error}",
                    next.to_chord_string()
                )))
            }
        }
    }

    pub(crate) fn unregister(&self) {
        if let Some((_, registration)) = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            let _ = registration.unregister();
        }
    }
}

impl Drop for ManagedQuickSearchHotkey {
    fn drop(&mut self) {
        self.unregister();
    }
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

    #[test]
    fn managed_hotkey_rebinds_and_rolls_back_on_conflict() {
        struct SelectiveRegistrar {
            fail_key: thendock_ui::HotkeyKey,
            state: Arc<RegistrationState>,
        }
        impl GlobalHotkeyRegistrar for SelectiveRegistrar {
            fn register(
                &self,
                hotkey: GlobalHotkey,
                callback: HotkeyCallback,
            ) -> Result<Box<dyn HotkeyRegistration>, HotkeyError> {
                if hotkey.key == self.fail_key {
                    return Err(HotkeyError::RegistrationFailed("conflict".into()));
                }
                *self.state.hotkey.lock().unwrap() = Some(hotkey);
                *self.state.callback.lock().unwrap() = Some(callback);
                Ok(Box::new(FakeRegistration {
                    state: self.state.clone(),
                    active: AtomicBool::new(true),
                }))
            }
        }
        let state = Arc::new(RegistrationState::default());
        let registrar = Arc::new(SelectiveRegistrar {
            fail_key: thendock_ui::HotkeyKey::J,
            state: state.clone(),
        });
        let controller = Arc::new(QuickSearchController::new(Arc::new(
            RecordingHost::default(),
        )));
        let manager =
            ManagedQuickSearchHotkey::new(registrar, controller, GlobalHotkey::quick_search())
                .expect("initial hotkey");
        assert_eq!(manager.current().unwrap().to_chord_string(), "Ctrl+Alt+K");

        // Conflict rolls back to Ctrl+Alt+K.
        let conflict = GlobalHotkey::parse("Ctrl+Alt+J").unwrap();
        assert!(manager.rebind(conflict).is_err());
        assert_eq!(manager.current().unwrap().to_chord_string(), "Ctrl+Alt+K");

        // Valid rebind switches cleanly.
        let next = GlobalHotkey::parse("Alt+F9").unwrap();
        manager.rebind(next).expect("rebind succeeds");
        assert_eq!(manager.current().unwrap().to_chord_string(), "Alt+F9");
    }
}
