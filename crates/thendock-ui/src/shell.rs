use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use thendock_core::{CoreError, CoreResult};

const MAX_TARGET_ID_BYTES: usize = 512;

/// Main-window destination selected from the keyboard-driven quick-search view.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QuickSearchTarget {
    Observation { observation_id: String },
    VisualEvidence { evidence_id: String },
}

impl QuickSearchTarget {
    pub fn validate(&self) -> CoreResult<()> {
        let (field, value) = match self {
            Self::Observation { observation_id } => ("observation_id", observation_id),
            Self::VisualEvidence { evidence_id } => ("evidence_id", evidence_id),
        };
        if value.trim().is_empty()
            || value.len() > MAX_TARGET_ID_BYTES
            || value.chars().any(char::is_control)
        {
            return Err(CoreError::InvalidInput(format!(
                "{field} must be a non-empty control-free identifier of at most {MAX_TARGET_ID_BYTES} bytes"
            )));
        }
        Ok(())
    }
}

/// Serialized host-to-UI commands. The same protocol is suitable for a
/// stream over the on-demand UI session's protected stdin channel.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum UiShellCommand {
    OpenQuickSearch,
    FocusQuickSearch,
    ShowMain {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<QuickSearchTarget>,
    },
    CloseQuickSearch,
}

/// Transport-neutral boundary to the one on-demand UI session.
///
/// A host implementation owns session creation and must reuse or focus the
/// single UI child/session when a command is dispatched. It must never create
/// a second child while one is alive. The UI is responsible for keyboard
/// selection, executing this command, hiding its overlay, and releasing the
/// overlay renderer on `CloseQuickSearch`.
pub trait UiShellHost: Send + Sync {
    fn dispatch(&self, command: UiShellCommand) -> CoreResult<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickSearchActivation {
    Opened,
    Focused,
}

#[derive(Debug, Default)]
struct QuickSearchState {
    open: bool,
    opened: u64,
    focused: u64,
    selections: u64,
    dismissals: u64,
}

/// Host-side keyboard/overlay coordinator. It owns only transient presentation
/// state; authorization remains enforced by the controlled UI service.
pub struct QuickSearchController {
    host: Arc<dyn UiShellHost>,
    state: Mutex<QuickSearchState>,
}

impl QuickSearchController {
    pub fn new(host: Arc<dyn UiShellHost>) -> Self {
        Self {
            host,
            state: Mutex::new(QuickSearchState::default()),
        }
    }

    pub fn is_open(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .open
    }

    pub fn trigger(&self) -> CoreResult<QuickSearchActivation> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.open {
            self.host.dispatch(UiShellCommand::FocusQuickSearch)?;
            state.focused = state.focused.saturating_add(1);
            Ok(QuickSearchActivation::Focused)
        } else {
            self.host.dispatch(UiShellCommand::OpenQuickSearch)?;
            state.open = true;
            state.opened = state.opened.saturating_add(1);
            Ok(QuickSearchActivation::Opened)
        }
    }

    /// Enter on a selected hit. Navigation is accepted only while the overlay
    /// is open, so a stale or unauthorized keyboard event cannot move focus.
    pub fn select(&self, target: QuickSearchTarget) -> CoreResult<()> {
        target.validate()?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !state.open {
            return Err(CoreError::Unavailable(
                "quick search overlay is not open".to_owned(),
            ));
        }
        self.host.dispatch(UiShellCommand::ShowMain {
            target: Some(target),
        })?;
        state.open = false;
        state.selections = state.selections.saturating_add(1);
        Ok(())
    }

    /// Escape/dismiss is idempotent. The UI still receives an explicit close
    /// command on the transition so it can release the overlay renderer.
    pub fn dismiss(&self) -> CoreResult<()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !state.open {
            return Ok(());
        }
        self.host.dispatch(UiShellCommand::CloseQuickSearch)?;
        state.open = false;
        state.dismissals = state.dismissals.saturating_add(1);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    };

    use super::*;

    #[derive(Default)]
    struct FakeHost {
        commands: Mutex<Vec<UiShellCommand>>,
        fail_next: AtomicBool,
    }

    impl FakeHost {
        fn fail_next(&self) {
            self.fail_next.store(true, Ordering::SeqCst);
        }

        fn commands(&self) -> Vec<UiShellCommand> {
            self.commands.lock().expect("command lock").clone()
        }
    }

    impl UiShellHost for FakeHost {
        fn dispatch(&self, command: UiShellCommand) -> CoreResult<()> {
            if self.fail_next.swap(false, Ordering::SeqCst) {
                return Err(CoreError::Unavailable(
                    "synthetic_ui_session_unavailable".into(),
                ));
            }
            self.commands.lock().expect("command lock").push(command);
            Ok(())
        }
    }

    #[test]
    fn repeated_hotkey_trigger_focuses_instead_of_opening_a_second_overlay() {
        let host = Arc::new(FakeHost::default());
        let controller = QuickSearchController::new(host.clone());
        assert_eq!(
            controller.trigger().expect("first trigger"),
            QuickSearchActivation::Opened
        );
        assert!(controller.is_open());
        assert_eq!(
            controller.trigger().expect("second trigger"),
            QuickSearchActivation::Focused
        );
        assert_eq!(
            controller.trigger().expect("third trigger"),
            QuickSearchActivation::Focused
        );
        assert_eq!(
            host.commands(),
            vec![
                UiShellCommand::OpenQuickSearch,
                UiShellCommand::FocusQuickSearch,
                UiShellCommand::FocusQuickSearch,
            ]
        );
    }

    #[test]
    fn enter_emits_one_main_navigation_target_and_escape_is_idempotent() {
        let host = Arc::new(FakeHost::default());
        let controller = QuickSearchController::new(host.clone());
        controller.trigger().expect("open quick search");
        let target = QuickSearchTarget::VisualEvidence {
            evidence_id: "synthetic-evidence-7".to_owned(),
        };
        controller
            .select(target.clone())
            .expect("navigate to evidence");
        assert!(!controller.is_open());
        controller.dismiss().expect("idle dismiss");
        assert_eq!(
            host.commands(),
            vec![
                UiShellCommand::OpenQuickSearch,
                UiShellCommand::ShowMain {
                    target: Some(target)
                },
            ]
        );

        controller.trigger().expect("open again");
        controller.dismiss().expect("escape dismiss");
        assert!(!controller.is_open());
        assert_eq!(
            host.commands().last(),
            Some(&UiShellCommand::CloseQuickSearch)
        );
    }

    #[test]
    fn stale_invalid_and_failed_commands_do_not_change_overlay_state() {
        let host = Arc::new(FakeHost::default());
        let controller = QuickSearchController::new(host.clone());
        let target = QuickSearchTarget::Observation {
            observation_id: "observation-1".to_owned(),
        };
        assert!(matches!(
            controller.select(target.clone()),
            Err(CoreError::Unavailable(_))
        ));
        assert!(host.commands().is_empty());

        host.fail_next();
        assert!(matches!(
            controller.trigger(),
            Err(CoreError::Unavailable(_))
        ));
        assert!(!controller.is_open());
        controller.trigger().expect("retry open");
        host.fail_next();
        assert!(matches!(
            controller.dismiss(),
            Err(CoreError::Unavailable(_))
        ));
        assert!(controller.is_open());

        let invalid = QuickSearchTarget::Observation {
            observation_id: "bad\nidentifier".to_owned(),
        };
        assert!(matches!(
            controller.select(invalid),
            Err(CoreError::InvalidInput(_))
        ));
        assert!(controller.is_open());
        assert_eq!(host.commands(), vec![UiShellCommand::OpenQuickSearch]);
    }

    #[test]
    fn shell_commands_round_trip_as_non_secret_json_protocol() {
        let commands = [
            UiShellCommand::OpenQuickSearch,
            UiShellCommand::FocusQuickSearch,
            UiShellCommand::ShowMain {
                target: Some(QuickSearchTarget::Observation {
                    observation_id: "obs-中文-short".to_owned(),
                }),
            },
            UiShellCommand::ShowMain {
                target: Some(QuickSearchTarget::VisualEvidence {
                    evidence_id: "shot/escaped id".to_owned(),
                }),
            },
            UiShellCommand::CloseQuickSearch,
        ];
        for command in commands {
            let encoded = serde_json::to_string(&command).expect("serialize shell command");
            assert!(!encoded.contains("bearer"));
            assert!(!encoded.contains("csrf"));
            let decoded: UiShellCommand =
                serde_json::from_str(&encoded).expect("deserialize shell command");
            assert_eq!(decoded, command);
        }
    }
}
