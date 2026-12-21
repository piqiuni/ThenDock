#[cfg(not(windows))]
use std::sync::Arc;

#[cfg(not(windows))]
use thendock_core::{CoreError, CoreResult};
#[cfg(not(windows))]
use tokio::sync::watch;

#[cfg(not(windows))]
use super::{NativeTrayController, TrayHostActions, TraySession};

#[cfg(not(windows))]
pub(crate) struct NativeTrayHost;

#[cfg(not(windows))]
impl NativeTrayHost {
    pub(crate) fn new(_ui_url: String, _shutdown: watch::Sender<bool>) -> Self {
        Self
    }
}

#[cfg(not(windows))]
impl TrayHostActions for NativeTrayHost {
    fn open_ui(&self) -> CoreResult<()> {
        Err(CoreError::Unavailable(
            "native_windows_tray_unavailable".into(),
        ))
    }

    fn request_exit(&self) -> CoreResult<()> {
        Ok(())
    }
}

#[cfg(not(windows))]
#[derive(Debug)]
pub(crate) struct TrayInstanceGuard;

#[cfg(not(windows))]
impl TrayInstanceGuard {
    pub(crate) fn acquire(_data_dir: &std::path::Path) -> CoreResult<Self> {
        Err(CoreError::Unavailable(
            "native_windows_tray_unavailable".into(),
        ))
    }
}

#[cfg(not(windows))]
pub(crate) struct NativeTrayHandle;

#[cfg(not(windows))]
impl NativeTrayHandle {
    pub(crate) fn spawn(
        _controller: Arc<NativeTrayController>,
        _shutdown: watch::Sender<bool>,
    ) -> Result<Self, String> {
        Err("native Windows tray is unavailable on this platform".into())
    }
}

#[cfg(not(windows))]
impl TraySession for NativeTrayHandle {
    fn request_exit(&self) {}

    fn join(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(windows)]
mod windows {
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use thendock_core::CoreError;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, WPARAM,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD,
        NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
        DispatchMessageW, GetCursorPos, GetMessageW, GetWindowLongPtrW, KillTimer, LoadCursorW,
        LoadIconW, PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW,
        SetForegroundWindow, SetTimer, SetWindowLongPtrW, TrackPopupMenuEx, TranslateMessage,
        UnregisterClassW, GWLP_USERDATA, IDC_ARROW, IDI_APPLICATION, MF_GRAYED, MF_SEPARATOR,
        MF_STRING, MSG, SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_CLOSE,
        WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONDBLCLK, WM_NCDESTROY, WM_NULL, WM_RBUTTONUP,
        WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
    };

    use crate::tray::{
        native_tray_command, native_tray_menu, NativeTrayCommand, NativeTrayController,
        NativeTrayMenuItem, TrayHostActions, TraySession,
    };

    const TRAY_ICON_ID: u32 = 1;
    const TRAY_CALLBACK_MESSAGE: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 1;
    const TRAY_TIMER_ID: usize = 1;
    const TRAY_TIMER_INTERVAL_MS: u32 = 1_000;

    pub(crate) struct NativeTrayHost {
        ui_url: String,
        shutdown: tokio::sync::watch::Sender<bool>,
    }

    impl NativeTrayHost {
        pub(crate) fn new(ui_url: String, shutdown: tokio::sync::watch::Sender<bool>) -> Self {
            Self { ui_url, shutdown }
        }
    }

    impl TrayHostActions for NativeTrayHost {
        fn open_ui(&self) -> thendock_core::CoreResult<()> {
            open_url(&self.ui_url)
        }

        fn request_exit(&self) -> thendock_core::CoreResult<()> {
            self.shutdown.send_replace(true);
            Ok(())
        }
    }

    #[derive(Debug)]
    pub(crate) struct TrayInstanceGuard {
        handle: isize,
    }

    impl TrayInstanceGuard {
        pub(crate) fn acquire(data_dir: &std::path::Path) -> thendock_core::CoreResult<Self> {
            let normalized = std::fs::canonicalize(data_dir)
                .unwrap_or_else(|_| data_dir.to_path_buf())
                .to_string_lossy()
                .replace('/', "\\")
                .to_ascii_lowercase();
            let mut hash = 0xcbf2_9ce4_8422_2325_u64;
            for byte in normalized.as_bytes() {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            let name = wide(&format!("Local\\ThenDock.Tray.{hash:016x}"));
            let handle = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
            if handle.is_null() {
                return Err(thendock_core::CoreError::Unavailable(format!(
                    "win32_tray_instance_lock_failed_{}",
                    unsafe { GetLastError() }
                )));
            }
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                unsafe {
                    CloseHandle(handle);
                }
                return Err(thendock_core::CoreError::Unavailable(
                    "thendock_native_tray_already_running".into(),
                ));
            }
            Ok(Self {
                handle: handle as isize,
            })
        }
    }

    impl Drop for TrayInstanceGuard {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.handle as _);
            }
        }
    }

    pub(crate) struct NativeTrayHandle {
        hwnd: Arc<AtomicUsize>,
        join: Option<JoinHandle<Result<(), String>>>,
    }

    impl NativeTrayHandle {
        pub(crate) fn spawn(
            controller: Arc<NativeTrayController>,
            shutdown: tokio::sync::watch::Sender<bool>,
        ) -> Result<Self, String> {
            let hwnd = Arc::new(AtomicUsize::new(0));
            let thread_hwnd = hwnd.clone();
            let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
            let join = std::thread::Builder::new()
                .name("thendock-native-tray".into())
                .spawn(move || {
                    let result =
                        run_tray_thread(controller, shutdown.clone(), thread_hwnd, ready_tx);
                    let _ = shutdown.send_replace(true);
                    result
                })
                .map_err(|_| "could not start native tray thread".to_owned())?;
            match ready_rx.recv_timeout(Duration::from_secs(5)) {
                Ok(Ok(())) => Ok(Self {
                    hwnd,
                    join: Some(join),
                }),
                Ok(Err(error)) => {
                    let _ = join.join();
                    Err(error)
                }
                Err(_) => {
                    unsafe {
                        let _ = PostMessageW(hwnd.load(Ordering::SeqCst) as HWND, WM_CLOSE, 0, 0);
                    }
                    let _ = join.join();
                    Err("native tray thread did not become ready within five seconds".into())
                }
            }
        }

        fn join_blocking(mut self) -> Result<(), String> {
            let join = self
                .join
                .take()
                .ok_or_else(|| "native tray thread already joined".to_owned())?;
            join.join()
                .map_err(|_| "native tray thread panicked".to_owned())?
        }
    }

    impl TraySession for NativeTrayHandle {
        fn request_exit(&self) {
            let hwnd = self.hwnd.load(Ordering::SeqCst) as HWND;
            if !hwnd.is_null() {
                unsafe {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
            }
        }

        fn join(self: Box<Self>) -> Result<(), String> {
            self.join_blocking()
        }
    }

    struct WindowContext {
        controller: Arc<NativeTrayController>,
        icon: isize,
        taskbar_created: u32,
        hwnd_slot: Arc<AtomicUsize>,
    }

    fn wide(value: &str) -> Vec<u16> {
        std::ffi::OsStr::new(value)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn copy_wide(destination: &mut [u16], value: &str) {
        destination.fill(0);
        let limit = destination.len().saturating_sub(1);
        for (slot, unit) in destination.iter_mut().take(limit).zip(value.encode_utf16()) {
            *slot = unit;
        }
    }

    fn notify_template(hwnd: HWND, icon: isize) -> NOTIFYICONDATAW {
        let mut data: NOTIFYICONDATAW = unsafe { zeroed() };
        data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = TRAY_ICON_ID;
        data.hIcon = icon as _;
        data
    }

    fn add_icon(hwnd: HWND, icon: isize, tooltip: &str) -> Result<(), String> {
        let mut data = notify_template(hwnd, icon);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = TRAY_CALLBACK_MESSAGE;
        copy_wide(&mut data.szTip, tooltip);
        if unsafe { Shell_NotifyIconW(NIM_ADD, &data) } == 0 {
            return Err(format!("win32_shell_notify_add_failed_{}", unsafe {
                GetLastError()
            }));
        }
        Ok(())
    }

    fn update_icon(hwnd: HWND, icon: isize, tooltip: &str) {
        let mut data = notify_template(hwnd, icon);
        data.uFlags = NIF_ICON | NIF_TIP;
        copy_wide(&mut data.szTip, tooltip);
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    fn remove_icon(hwnd: HWND) {
        let data = notify_template(hwnd, 0);
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &data);
        }
    }

    fn show_message_balloon(hwnd: HWND, icon: isize, text: &str) {
        let mut data = notify_template(hwnd, icon);
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_WARNING;
        copy_wide(&mut data.szInfoTitle, "ThenDock");
        copy_wide(&mut data.szInfo, text);
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    fn open_url(url: &str) -> thendock_core::CoreResult<()> {
        let operation = wide("open");
        let target = wide(url);
        let result = unsafe {
            windows_sys::Win32::UI::Shell::ShellExecuteW(
                null_mut(),
                operation.as_ptr(),
                target.as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            )
        };
        if (result as isize) <= 32 {
            Err(CoreError::Unavailable(format!(
                "native_ui_open_failed_{}",
                result as isize
            )))
        } else {
            Ok(())
        }
    }

    fn context(hwnd: HWND) -> *mut WindowContext {
        unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowContext }
    }

    fn append_action(menu: *mut std::ffi::c_void, id: u16, label: &str, enabled: bool) {
        let label = wide(label);
        let flags = MF_STRING | if enabled { 0 } else { MF_GRAYED };
        unsafe {
            AppendMenuW(menu, flags, id as usize, label.as_ptr());
        }
    }

    fn popup_menu(hwnd: HWND, context: &WindowContext) -> Option<u16> {
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return None;
        }
        for item in native_tray_menu(&context.controller.status()) {
            match item {
                NativeTrayMenuItem::Separator => unsafe {
                    AppendMenuW(menu, MF_SEPARATOR, 0, null());
                },
                NativeTrayMenuItem::Status(label) => {
                    let label = wide(&label);
                    unsafe {
                        AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, label.as_ptr());
                    }
                }
                NativeTrayMenuItem::Action { id, label, enabled } => {
                    append_action(menu, id, label, enabled)
                }
            };
        }
        let mut point = POINT { x: 0, y: 0 };
        unsafe {
            GetCursorPos(&mut point);
            SetForegroundWindow(hwnd);
        }
        let selected = unsafe {
            TrackPopupMenuEx(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
                point.x,
                point.y,
                hwnd,
                null(),
            )
        };
        unsafe {
            DestroyMenu(menu);
            PostMessageW(hwnd, WM_NULL, 0, 0);
        }
        u16::try_from(selected).ok().filter(|id| *id != 0)
    }

    fn execute_command(hwnd: HWND, context: &WindowContext, id: u16) {
        let Some(command) = native_tray_command(id, context.controller.timed_pause()) else {
            return;
        };
        if let Err(error) = context.controller.execute(command) {
            eprintln!("native tray command failed: {error}");
            show_message_balloon(
                hwnd,
                context.icon,
                "The requested action could not be completed.",
            );
        }
        if command == NativeTrayCommand::Exit {
            unsafe {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
        } else {
            update_icon(hwnd, context.icon, context.controller.status().summary());
        }
    }

    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let context_ptr = context(hwnd);
        if message == WM_NCDESTROY {
            if !context_ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(context_ptr));
            }
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        if !context_ptr.is_null() {
            let context = &mut *context_ptr;
            if message == context.taskbar_created {
                let _ = add_icon(hwnd, context.icon, context.controller.status().summary());
                return 0;
            }
            match message {
                TRAY_CALLBACK_MESSAGE => {
                    let event = (lparam as u32) & 0xffff;
                    if matches!(
                        event,
                        WM_LBUTTONDBLCLK
                            | WM_RBUTTONUP
                            | WM_CONTEXTMENU
                            | windows_sys::Win32::UI::Shell::NIN_SELECT
                    ) {
                        if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
                            if let Some(id) = popup_menu(hwnd, context) {
                                execute_command(hwnd, context, id);
                            }
                        } else {
                            execute_command(hwnd, context, crate::tray::MENU_OPEN);
                        }
                    }
                    return 0;
                }
                WM_TIMER if wparam == TRAY_TIMER_ID => {
                    update_icon(hwnd, context.icon, context.controller.status().summary());
                    return 0;
                }
                WM_CLOSE => {
                    DestroyWindow(hwnd);
                    return 0;
                }
                WM_DESTROY => {
                    KillTimer(hwnd, TRAY_TIMER_ID);
                    remove_icon(hwnd);
                    context.hwnd_slot.store(0, Ordering::SeqCst);
                    PostQuitMessage(0);
                    return 0;
                }
                _ => {}
            }
        }
        DefWindowProcW(hwnd, message, wparam, lparam)
    }

    fn run_tray_thread(
        controller: Arc<NativeTrayController>,
        shutdown: tokio::sync::watch::Sender<bool>,
        hwnd_slot: Arc<AtomicUsize>,
        ready: mpsc::SyncSender<Result<(), String>>,
    ) -> Result<(), String> {
        let class_name = wide("ThenDockNativeTrayHost");
        let window_name = wide("ThenDock");
        let taskbar_name = wide("TaskbarCreated");
        let icon = unsafe { LoadIconW(null_mut(), IDI_APPLICATION) };
        if icon.is_null() {
            let error = format!("win32_load_icon_failed_{}", unsafe { GetLastError() });
            let _ = ready.send(Err(error.clone()));
            return Err(error);
        }
        let instance = unsafe { GetModuleHandleW(null()) };
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: icon as _,
            hCursor: unsafe { LoadCursorW(instance, IDC_ARROW) },
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: icon as _,
        };
        let atom = unsafe { RegisterClassExW(&class) };
        if atom == 0 {
            let code = unsafe { GetLastError() };
            let error = format!("win32_register_tray_class_failed_{code}");
            let _ = ready.send(Err(error.clone()));
            return Err(error);
        }

        let context = Box::new(WindowContext {
            controller: controller.clone(),
            icon: icon as isize,
            taskbar_created: unsafe { RegisterWindowMessageW(taskbar_name.as_ptr()) },
            hwnd_slot: hwnd_slot.clone(),
        });
        let context_ptr = Box::into_raw(context);
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class_name.as_ptr(),
                window_name.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                null(),
            )
        };
        if hwnd.is_null() {
            unsafe {
                drop(Box::from_raw(context_ptr));
                UnregisterClassW(class_name.as_ptr(), instance);
            }
            let error = format!("win32_create_tray_window_failed_{}", unsafe {
                GetLastError()
            });
            let _ = ready.send(Err(error.clone()));
            return Err(error);
        }
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, context_ptr as isize);
        }
        if let Err(error) = add_icon(hwnd, icon as isize, controller.status().summary()) {
            unsafe {
                DestroyWindow(hwnd);
                UnregisterClassW(class_name.as_ptr(), instance);
            }
            let _ = ready.send(Err(error.clone()));
            return Err(error);
        }
        if unsafe { SetTimer(hwnd, TRAY_TIMER_ID, TRAY_TIMER_INTERVAL_MS, None) } == 0 {
            unsafe {
                DestroyWindow(hwnd);
                UnregisterClassW(class_name.as_ptr(), instance);
            }
            let error = format!("win32_set_tray_timer_failed_{}", unsafe { GetLastError() });
            let _ = ready.send(Err(error.clone()));
            return Err(error);
        }
        hwnd_slot.store(hwnd as usize, Ordering::SeqCst);
        if ready.send(Ok(())).is_err() {
            unsafe {
                DestroyWindow(hwnd);
                UnregisterClassW(class_name.as_ptr(), instance);
            }
            return Ok(());
        }

        let mut message: MSG = unsafe { zeroed() };
        let result = loop {
            let status = unsafe { GetMessageW(&mut message, null_mut(), 0, 0) };
            if status == 0 {
                break Ok(());
            }
            if status == -1 {
                let failure = format!("win32_get_tray_message_failed_{}", unsafe {
                    GetLastError()
                });
                unsafe {
                    DestroyWindow(hwnd);
                }
                break Err(failure);
            }
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        };
        unsafe {
            UnregisterClassW(class_name.as_ptr(), instance);
        }
        let _ = shutdown.send_replace(true);
        result
    }
}

#[cfg(windows)]
pub(crate) use windows::{NativeTrayHandle, NativeTrayHost, TrayInstanceGuard};
