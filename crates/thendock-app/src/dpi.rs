//! Process-level DPI awareness setup for Windows entry points.

#[cfg(windows)]
pub(crate) fn enable_per_monitor_dpi_awareness() {
    use std::sync::Once;
    use windows_sys::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };

    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // Ignore failure when a host/runtime has already locked the process DPI
        // awareness context or on older Windows versions lacking PMv2.
        let _ =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    });
}

#[cfg(not(windows))]
pub(crate) fn enable_per_monitor_dpi_awareness() {}
