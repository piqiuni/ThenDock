use std::fmt;
use std::sync::Arc;

use thendock_core::Timestamp;

use crate::{ActivityResult, ProviderEvent, ProviderSample, WorkspaceState};

/// Cloneable callback used by event-driven providers such as WinEvent hooks.
#[derive(Clone)]
pub struct ProviderEventSender {
    send: Arc<dyn Fn(ProviderEvent) -> bool + Send + Sync>,
}

impl ProviderEventSender {
    pub fn new(send: impl Fn(ProviderEvent) -> bool + Send + Sync + 'static) -> Self {
        Self {
            send: Arc::new(send),
        }
    }

    pub fn send(&self, event: ProviderEvent) -> bool {
        (self.send)(event)
    }
}

impl fmt::Debug for ProviderEventSender {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ProviderEventSender")
    }
}

/// Platform boundary for foreground, input, lock and workspace observation.
///
/// `poll` is intentionally lightweight. `capture_workspace` is called only
/// when the engine's configurable snapshot cadence is due.
pub trait ActivityProvider: Send {
    fn start(&mut self, events: ProviderEventSender) -> ActivityResult<()>;
    fn poll(&mut self, now: Timestamp) -> ActivityResult<ProviderSample>;
    fn capture_workspace(&mut self, now: Timestamp) -> ActivityResult<Option<WorkspaceState>>;
    fn stop(&mut self) -> ActivityResult<()>;
}
