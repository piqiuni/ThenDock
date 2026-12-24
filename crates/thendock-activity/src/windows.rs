use std::ffi::c_void;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use chrono::Duration;
use thendock_core::{DisplayInfo, Timestamp, WindowBounds};
use windows::core::{GUID, PWSTR};
use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_READOBJECTS, UOI_NAME,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EnumWindows, GetForegroundWindow, GetWindowLongW, GetWindowPlacement,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, PeekMessageW, TranslateMessage, EVENT_SYSTEM_FOREGROUND, GWL_EXSTYLE,
    MONITORINFOF_PRIMARY, MSG, PM_REMOVE, WINDOWPLACEMENT, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WS_EX_TOOLWINDOW,
};

use crate::context::ForegroundContextEnricher;
use crate::{
    ActivityError, ActivityProvider, ActivityResult, ProviderEvent, ProviderEventSender,
    ProviderSample, WindowInfo, WindowMatchingHints, WorkspaceState,
};

static HOOK_EVENT_SENDER: OnceLock<Mutex<Option<ProviderEventSender>>> = OnceLock::new();

/// Best-effort Win32 provider for foreground, idle, lock and workspace state.
pub struct WindowsActivityProvider {
    hook_sender: Option<ProviderEventSender>,
    hook: Option<usize>,
    com_initialized: bool,
    enricher: ForegroundContextEnricher,
}

impl Default for WindowsActivityProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsActivityProvider {
    pub fn new() -> Self {
        Self {
            hook_sender: None,
            hook: None,
            com_initialized: false,
            enricher: ForegroundContextEnricher::new(),
        }
    }

    fn cleanup(&mut self) {
        if let Some(hook) = self.hook.take() {
            unsafe {
                let _ = UnhookWinEvent(HWINEVENTHOOK(hook as *mut c_void));
            }
        }
        if let Some(lock) = HOOK_EVENT_SENDER.get() {
            if let Ok(mut slot) = lock.lock() {
                *slot = None;
            }
        }
        self.hook_sender = None;
        if self.com_initialized {
            unsafe {
                CoUninitialize();
            }
            self.com_initialized = false;
        }
    }
}

impl Drop for WindowsActivityProvider {
    fn drop(&mut self) {
        self.cleanup();
    }
}

impl ActivityProvider for WindowsActivityProvider {
    fn start(&mut self, events: ProviderEventSender) -> ActivityResult<()> {
        unsafe {
            let result = CoInitializeEx(None, COINIT_MULTITHREADED);
            self.com_initialized = result.is_ok();
            pump_messages();
            let slot = HOOK_EVENT_SENDER.get_or_init(|| Mutex::new(None));
            *slot
                .lock()
                .map_err(|_| ActivityError::provider("hook sender lock poisoned"))? =
                Some(events.clone());
            let hook = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None::<&windows::Win32::Foundation::HMODULE>,
                Some(foreground_hook_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            if !hook.0.is_null() {
                self.hook = Some(hook.0 as usize);
            }
        }
        self.hook_sender = Some(events);
        Ok(())
    }

    fn poll(&mut self, now: Timestamp) -> ActivityResult<ProviderSample> {
        unsafe {
            pump_messages();
        }
        let desktop_manager = unsafe { create_desktop_manager() };
        let foreground =
            unsafe { current_foreground(desktop_manager.as_ref(), Some(&mut self.enricher)) };
        let last_input_at = unsafe { last_input_at(now) };
        let locked = unsafe { session_is_locked() };
        Ok(ProviderSample {
            foreground,
            last_input_at,
            locked,
        })
    }

    fn capture_workspace(&mut self, _now: Timestamp) -> ActivityResult<Option<WorkspaceState>> {
        let workspace = unsafe { capture_workspace_state(&mut self.enricher) };
        Ok(Some(workspace))
    }

    fn stop(&mut self) -> ActivityResult<()> {
        self.cleanup();
        Ok(())
    }
}

unsafe extern "system" fn foreground_hook_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _object_id: i32,
    _child_id: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if hwnd.is_invalid() {
        return;
    }
    if let Some(lock) = HOOK_EVENT_SENDER.get() {
        if let Ok(slot) = lock.lock() {
            if let Some(sender) = slot.as_ref() {
                let _ = sender.send(ProviderEvent::ForegroundInvalidated);
            }
        }
    }
}

unsafe fn pump_messages() {
    let mut message = MSG::default();
    while PeekMessageW(&mut message, HWND::default(), 0, 0, PM_REMOVE).0 != 0 {
        let _ = TranslateMessage(&message);
        let _ = DispatchMessageW(&message);
    }
}

unsafe fn create_desktop_manager() -> Option<IVirtualDesktopManager> {
    CoCreateInstance(
        &VirtualDesktopManager,
        None::<&windows::core::IUnknown>,
        CLSCTX_INPROC_SERVER,
    )
    .ok()
}

unsafe fn current_foreground(
    desktop_manager: Option<&IVirtualDesktopManager>,
    enricher: Option<&mut ForegroundContextEnricher>,
) -> Option<WindowInfo> {
    let hwnd = GetForegroundWindow();
    if hwnd.is_invalid() {
        return None;
    }
    describe_window(hwnd, hwnd, true, desktop_manager, enricher)
}

unsafe fn capture_workspace_state(enricher: &mut ForegroundContextEnricher) -> WorkspaceState {
    let desktop_manager = create_desktop_manager();
    let foreground = current_foreground(desktop_manager.as_ref(), Some(enricher));
    let foreground_hwnd = GetForegroundWindow();
    let mut context = EnumContext {
        foreground: if foreground_hwnd.is_invalid() {
            None
        } else {
            Some(foreground_hwnd)
        },
        windows: Vec::new(),
        desktop_manager: desktop_manager.as_ref(),
    };
    let _ = EnumWindows(
        Some(enum_window_proc),
        LPARAM((&mut context as *mut EnumContext<'_>) as isize),
    );
    let displays = enumerate_displays();
    let virtual_desktop = foreground
        .as_ref()
        .and_then(|window| window.virtual_desktop.clone());
    WorkspaceState {
        foreground,
        windows: context.windows,
        displays,
        virtual_desktop,
    }
}

struct EnumContext<'a> {
    foreground: Option<HWND>,
    windows: Vec<WindowInfo>,
    desktop_manager: Option<&'a IVirtualDesktopManager>,
}

unsafe extern "system" fn enum_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if lparam.0 == 0 {
        return BOOL(1);
    }
    let context = &mut *(lparam.0 as *mut EnumContext<'_>);
    let visible = IsWindowVisible(hwnd).0 != 0;
    let minimized = IsIconic(hwnd).0 != 0;
    if !visible && !minimized {
        return BOOL(1);
    }
    let is_foreground = context
        .foreground
        .is_some_and(|foreground| foreground.0 == hwnd.0);
    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if ex_style & WS_EX_TOOLWINDOW.0 != 0 && !is_foreground {
        return BOOL(1);
    }
    let title = get_window_title(hwnd);
    if title.is_none() && !is_foreground {
        return BOOL(1);
    }
    if let Some(window) = describe_window(
        hwnd,
        context.foreground.unwrap_or_default(),
        is_foreground,
        context.desktop_manager,
        None,
    ) {
        context.windows.push(window);
    }
    BOOL(1)
}

unsafe fn describe_window(
    hwnd: HWND,
    foreground: HWND,
    focused: bool,
    desktop_manager: Option<&IVirtualDesktopManager>,
    enricher: Option<&mut ForegroundContextEnricher>,
) -> Option<WindowInfo> {
    let mut pid = 0u32;
    let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid as *mut u32));
    if pid == 0 {
        return None;
    }
    let (app, stable_id) = process_identity(pid);
    let visible = IsWindowVisible(hwnd).0 != 0;
    let minimized = IsIconic(hwnd).0 != 0;
    let bounds = window_bounds(hwnd, minimized);
    let virtual_desktop = desktop_manager
        .and_then(|manager| manager.GetWindowDesktopId(hwnd).ok())
        .map(format_guid);
    let title = get_window_title(hwnd);
    let is_focused = focused || (!foreground.is_invalid() && foreground.0 == hwnd.0);
    let enriched = if is_focused {
        enricher
            .map(|state| state.enrich(hwnd, pid, &app, title.as_deref()))
            .unwrap_or_default()
    } else {
        crate::context::EnrichedForegroundContext::default()
    };
    Some(WindowInfo {
        app,
        title,
        stable_id,
        matching_hints: WindowMatchingHints {
            hwnd: Some(hwnd.0 as usize as u64),
            pid: Some(pid),
        },
        focused: is_focused,
        minimized,
        visible,
        bounds,
        virtual_desktop,
        restore: enriched.restore,
        project: enriched.project,
        version: enriched.version,
        git: enriched.git,
    })
}

unsafe fn process_identity(pid: u32) -> (String, Option<String>) {
    let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
        return ("unknown".to_owned(), None);
    };
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    let query = QueryFullProcessImageNameW(
        handle,
        PROCESS_NAME_FORMAT(0),
        PWSTR(buffer.as_mut_ptr()),
        &mut length,
    );
    let _ = CloseHandle(handle);
    if query.is_err() || length == 0 {
        return ("unknown".to_owned(), None);
    }
    let path = String::from_utf16_lossy(&buffer[..length as usize]);
    let app = Path::new(&path)
        .file_stem()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("unknown")
        .to_owned();
    let normalized = path.to_ascii_lowercase();
    let stable_id = format!("exe:{normalized}");
    (app, Some(stable_id))
}

unsafe fn get_window_title(hwnd: HWND) -> Option<String> {
    let length = GetWindowTextLengthW(hwnd);
    if length <= 0 {
        return None;
    }
    let count = (length as usize + 1).min(1025);
    let mut buffer = vec![0u16; count];
    let written = GetWindowTextW(hwnd, &mut buffer);
    if written <= 0 {
        return None;
    }
    let title = String::from_utf16_lossy(&buffer[..written as usize]);
    let title = title.trim_end_matches('\0').trim();
    (!title.is_empty()).then(|| title.to_owned())
}

unsafe fn window_bounds(hwnd: HWND, minimized: bool) -> Option<WindowBounds> {
    if minimized {
        let mut placement = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        if GetWindowPlacement(hwnd, &mut placement).is_ok() {
            if let Some(bounds) = rect_to_bounds(placement.rcNormalPosition) {
                return Some(bounds);
            }
        }
    }
    let mut rect = RECT::default();
    if GetWindowRect(hwnd, &mut rect).is_ok() {
        rect_to_bounds(rect)
    } else {
        None
    }
}

fn rect_to_bounds(rect: RECT) -> Option<WindowBounds> {
    let width = rect.right.saturating_sub(rect.left);
    let height = rect.bottom.saturating_sub(rect.top);
    if width <= 0 || height <= 0 {
        return None;
    }
    Some(WindowBounds {
        x: rect.left,
        y: rect.top,
        width: width as u32,
        height: height as u32,
    })
}

fn format_guid(guid: GUID) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        guid.data1,
        guid.data2,
        guid.data3,
        guid.data4[0],
        guid.data4[1],
        guid.data4[2],
        guid.data4[3],
        guid.data4[4],
        guid.data4[5],
        guid.data4[6],
        guid.data4[7],
    )
}

unsafe fn enumerate_displays() -> Vec<DisplayInfo> {
    let mut displays = Vec::new();
    let _ = EnumDisplayMonitors(
        None::<&HDC>,
        None,
        Some(monitor_enum_proc),
        LPARAM((&mut displays as *mut Vec<DisplayInfo>) as isize),
    );
    displays
}

unsafe extern "system" fn monitor_enum_proc(
    monitor: HMONITOR,
    _device_context: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    if lparam.0 == 0 {
        return BOOL(1);
    }
    let displays = &mut *(lparam.0 as *mut Vec<DisplayInfo>);
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    let info_ptr = &mut info.monitorInfo as *mut MONITORINFO;
    if GetMonitorInfoW(monitor, info_ptr).0 == 0 {
        return BOOL(1);
    }
    let device_name = utf16_nul(&info.szDevice);
    let id = if device_name.is_empty() {
        format!("monitor-{}", displays.len() + 1)
    } else {
        device_name
    };
    displays.push(DisplayInfo {
        id,
        bounds: rect_to_bounds(info.monitorInfo.rcMonitor),
        scale_factor: monitor_scale_factor(monitor),
        primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
    });
    BOOL(1)
}

fn scale_factor_from_dpi(dpi_x: u32) -> Option<f64> {
    (dpi_x > 0).then(|| f64::from(dpi_x) / 96.0)
}

unsafe fn monitor_scale_factor(monitor: HMONITOR) -> Option<f64> {
    let mut dpi_x = 0_u32;
    let mut dpi_y = 0_u32;
    GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).ok()?;
    scale_factor_from_dpi(dpi_x)
}

unsafe fn last_input_at(now: Timestamp) -> Option<Timestamp> {
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    if GetLastInputInfo(&mut info).0 == 0 {
        return None;
    }
    let idle_ms = GetTickCount().wrapping_sub(info.dwTime) as i64;
    Some(now - Duration::milliseconds(idle_ms))
}

unsafe fn session_is_locked() -> Option<bool> {
    let desktop = match OpenInputDesktop(
        windows::Win32::System::StationsAndDesktops::DESKTOP_CONTROL_FLAGS(0),
        false,
        DESKTOP_READOBJECTS,
    ) {
        Ok(desktop) => desktop,
        Err(_) => return Some(true),
    };
    let mut buffer = [0u16; 256];
    let result = GetUserObjectInformationW(
        HANDLE(desktop.0),
        UOI_NAME,
        Some(buffer.as_mut_ptr() as *mut c_void),
        (buffer.len() * std::mem::size_of::<u16>()) as u32,
        None,
    );
    let _ = CloseDesktop(desktop);
    if result.is_err() {
        return None;
    }
    let name = utf16_nul(&buffer);
    if name.is_empty() {
        None
    } else {
        Some(!name.eq_ignore_ascii_case("Default"))
    }
}

fn utf16_nul(buffer: &[u16]) -> String {
    let length = buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..length])
}

#[cfg(test)]
mod tests {
    use super::scale_factor_from_dpi;

    #[test]
    fn scale_factor_maps_standard_windows_dpi_values() {
        assert_eq!(scale_factor_from_dpi(0), None);
        assert_eq!(scale_factor_from_dpi(96), Some(1.0));
        assert_eq!(scale_factor_from_dpi(120), Some(1.25));
        assert_eq!(scale_factor_from_dpi(144), Some(1.5));
        assert_eq!(scale_factor_from_dpi(168), Some(1.75));
        assert_eq!(scale_factor_from_dpi(192), Some(2.0));
    }
}
