use thendock_core::{CoreError, CoreResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresenceVerification {
    Verified,
    Denied,
    Unavailable,
}

/// Optional user-presence gate, for example a Windows Hello prompt.
pub trait UserPresenceVerifier: Send + Sync {
    fn verify(&self, reason: &str) -> PresenceVerification;
}

pub(crate) fn require_presence(
    verifier: Option<&dyn UserPresenceVerifier>,
    reason: &str,
) -> CoreResult<()> {
    match verifier.map(|value| value.verify(reason)) {
        None | Some(PresenceVerification::Verified) => Ok(()),
        Some(PresenceVerification::Denied) => {
            Err(CoreError::PermissionDenied("user_presence_denied".into()))
        }
        Some(PresenceVerification::Unavailable) => {
            Err(CoreError::Unavailable("user_presence_unavailable".into()))
        }
    }
}

/// Safe fallback when no OS-backed Windows Hello integration is available.
///
/// It never reports `Verified`. Applications can replace it with a verifier
/// backed by the Windows Security Credentials UI.
#[derive(Debug, Clone, Default)]
pub struct WindowsHelloVerifier {
    prompt: Option<String>,
}

impl WindowsHelloVerifier {
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            prompt: Some(prompt.into()),
        }
    }

    pub fn prompt(&self) -> Option<&str> {
        self.prompt.as_deref()
    }

    /// This build does not link the Windows Hello WinRT prompt.
    pub const fn is_available(&self) -> bool {
        false
    }
}

impl UserPresenceVerifier for WindowsHelloVerifier {
    fn verify(&self, _reason: &str) -> PresenceVerification {
        PresenceVerification::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(bool);

    impl UserPresenceVerifier for Fake {
        fn verify(&self, _reason: &str) -> PresenceVerification {
            if self.0 {
                PresenceVerification::Verified
            } else {
                PresenceVerification::Denied
            }
        }
    }

    #[test]
    fn presence_can_allow_or_deny() {
        assert!(require_presence(Some(&Fake(true)), "unlock").is_ok());
        assert!(matches!(
            require_presence(Some(&Fake(false)), "unlock"),
            Err(CoreError::PermissionDenied(_))
        ));
    }

    #[test]
    fn windows_hello_fallback_never_pretends_verified() {
        let verifier = WindowsHelloVerifier::new("Unlock ThenDock");
        assert!(!verifier.is_available());
        assert_eq!(verifier.verify("unlock"), PresenceVerification::Unavailable);
        assert!(matches!(
            require_presence(Some(&verifier), "unlock"),
            Err(CoreError::Unavailable(_))
        ));
    }
}
