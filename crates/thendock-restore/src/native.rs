use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use thendock_core::{CoreError, CoreResult};

pub(crate) const DEFAULT_INSPECTION_TIMEOUT: Duration = Duration::from_secs(2);

/// Runs a potentially blocking OS inspection on a worker thread.
///
/// A timed-out Win32/UI Automation call can remain blocked inside the OS, but
/// the caller receives a bounded, explicit unavailable result instead of
/// hanging the restore item or turning an unknown state into a reuse claim.
pub(crate) fn run_with_timeout<T, F>(
    timeout: Duration,
    label: &'static str,
    operation: F,
) -> CoreResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> CoreResult<T> + Send + 'static,
{
    let (sender, receiver) = mpsc::sync_channel(1);
    let thread_name = format!("thendock-{label}");
    let spawn = thread::Builder::new().name(thread_name).spawn(move || {
        let result = catch_unwind(AssertUnwindSafe(operation)).unwrap_or_else(|_| {
            Err(CoreError::Unavailable(format!(
                "{label} worker panicked before returning a result"
            )))
        });
        let _ = sender.send(result);
    });
    if let Err(error) = spawn {
        return Err(CoreError::Unavailable(format!(
            "{label} worker could not start: {error}"
        )));
    }
    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(CoreError::Unavailable(format!(
            "{label} timed out after {} ms",
            timeout.as_millis()
        ))),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(CoreError::Unavailable(format!(
            "{label} worker stopped without returning a result"
        ))),
    }
}
