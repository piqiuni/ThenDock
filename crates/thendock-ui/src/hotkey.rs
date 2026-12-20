use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyModifier {
    Control,
    Alt,
    Shift,
    Super,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyKey {
    K,
    Space,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct GlobalHotkey {
    pub modifiers: Vec<HotkeyModifier>,
    pub key: HotkeyKey,
}

impl GlobalHotkey {
    pub fn quick_search() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Control, HotkeyModifier::Alt],
            key: HotkeyKey::K,
        }
    }
}

pub type HotkeyCallback = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum HotkeyError {
    #[error("global hotkeys are not supported on this platform")]
    Unsupported,
    #[error("could not register global hotkey: {0}")]
    RegistrationFailed(String),
    #[error("global hotkey thread could not be stopped: {0}")]
    UnregisterFailed(String),
}

pub trait HotkeyRegistration: Send + Sync {
    fn unregister(&self) -> Result<(), HotkeyError>;
    fn is_active(&self) -> bool;
}

pub trait GlobalHotkeyRegistrar: Send + Sync {
    fn register(
        &self,
        hotkey: GlobalHotkey,
        callback: HotkeyCallback,
    ) -> Result<Box<dyn HotkeyRegistration>, HotkeyError>;
}

#[derive(Debug, Default)]
pub struct UnsupportedHotkeyRegistrar;

impl GlobalHotkeyRegistrar for UnsupportedHotkeyRegistrar {
    fn register(
        &self,
        _hotkey: GlobalHotkey,
        _callback: HotkeyCallback,
    ) -> Result<Box<dyn HotkeyRegistration>, HotkeyError> {
        Err(HotkeyError::Unsupported)
    }
}

pub fn platform_hotkey_registrar() -> Arc<dyn GlobalHotkeyRegistrar> {
    #[cfg(windows)]
    {
        Arc::new(WindowsHotkeyRegistrar::default())
    }
    #[cfg(not(windows))]
    {
        Arc::new(UnsupportedHotkeyRegistrar)
    }
}

#[cfg(windows)]
mod windows {
    use std::{
        ffi::c_void,
        mem,
        panic::{self, AssertUnwindSafe},
        ptr,
        sync::{
            atomic::{AtomicBool, AtomicI32, Ordering},
            mpsc, Mutex,
        },
        thread::{self, JoinHandle},
        time::Duration,
    };

    use super::{
        GlobalHotkey, GlobalHotkeyRegistrar, HotkeyCallback, HotkeyError, HotkeyKey,
        HotkeyModifier, HotkeyRegistration,
    };

    type Bool = i32;

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: *mut c_void,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt: Point,
        private: u32,
    }

    const WM_HOTKEY: u32 = 0x0312;
    const WM_QUIT: u32 = 0x0012;
    const PM_NOREMOVE: u32 = 0x0000;
    const MOD_ALT: u32 = 0x0001;
    const MOD_CONTROL: u32 = 0x0002;
    const MOD_SHIFT: u32 = 0x0004;
    const MOD_WIN: u32 = 0x0008;
    const MOD_NOREPEAT: u32 = 0x4000;
    const VK_K: u32 = 0x4B;
    const VK_SPACE: u32 = 0x20;

    #[link(name = "user32")]
    extern "system" {
        fn RegisterHotKey(hwnd: *mut c_void, id: i32, fs_modifiers: u32, vk: u32) -> Bool;
        fn UnregisterHotKey(hwnd: *mut c_void, id: i32) -> Bool;
        fn PeekMessageW(
            lpmsg: *mut Msg,
            hwnd: *mut c_void,
            wmsgfiltermin: u32,
            wmsgfiltermax: u32,
            wremove_msg: u32,
        ) -> Bool;
        fn GetMessageW(
            lpmsg: *mut Msg,
            hwnd: *mut c_void,
            wmsgfiltermin: u32,
            wmsgfiltermax: u32,
        ) -> Bool;
        fn PostThreadMessageW(idthread: u32, msg: u32, wparam: usize, lparam: isize) -> Bool;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThreadId() -> u32;
    }

    #[derive(Debug, Default)]
    pub struct WindowsHotkeyRegistrar {
        next_id: AtomicI32,
    }

    struct WindowsHotkeyRegistration {
        thread_id: u32,
        active: AtomicBool,
        join: Mutex<Option<JoinHandle<()>>>,
    }

    impl GlobalHotkeyRegistrar for WindowsHotkeyRegistrar {
        fn register(
            &self,
            hotkey: GlobalHotkey,
            callback: HotkeyCallback,
        ) -> Result<Box<dyn HotkeyRegistration>, HotkeyError> {
            let id = self.allocate_id();
            let modifiers = hotkey_modifiers(&hotkey.modifiers);
            let virtual_key = match hotkey.key {
                HotkeyKey::K => VK_K,
                HotkeyKey::Space => VK_SPACE,
            };
            let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<u32, String>>(1);

            let handle = thread::Builder::new()
                .name("thendock-global-hotkey".to_owned())
                .spawn(move || {
                    let thread_id = unsafe { GetCurrentThreadId() };
                    let mut message: Msg = unsafe { mem::zeroed() };
                    unsafe {
                        PeekMessageW(&mut message, ptr::null_mut(), 0, 0, PM_NOREMOVE);
                    }
                    let registered =
                        unsafe { RegisterHotKey(ptr::null_mut(), id, modifiers, virtual_key) != 0 };
                    if !registered {
                        let error = std::io::Error::last_os_error().to_string();
                        let _ = ready_tx.send(Err(error));
                        return;
                    }
                    let _ = ready_tx.send(Ok(thread_id));

                    loop {
                        let result = unsafe { GetMessageW(&mut message, ptr::null_mut(), 0, 0) };
                        if result <= 0 {
                            break;
                        }
                        if message.message == WM_HOTKEY && message.w_param == id as usize {
                            let _ = panic::catch_unwind(AssertUnwindSafe(|| callback()));
                        }
                    }
                    unsafe {
                        UnregisterHotKey(ptr::null_mut(), id);
                    }
                })
                .map_err(|error| HotkeyError::RegistrationFailed(error.to_string()))?;

            match ready_rx.recv_timeout(Duration::from_secs(2)) {
                Ok(Ok(thread_id)) => Ok(Box::new(WindowsHotkeyRegistration {
                    thread_id,
                    active: AtomicBool::new(true),
                    join: Mutex::new(Some(handle)),
                })),
                Ok(Err(error)) => {
                    let _ = handle.join();
                    Err(HotkeyError::RegistrationFailed(error))
                }
                Err(error) => {
                    let _ = handle.join();
                    Err(HotkeyError::RegistrationFailed(format!(
                        "hotkey thread did not become ready: {error}"
                    )))
                }
            }
        }
    }

    impl WindowsHotkeyRegistrar {
        fn allocate_id(&self) -> i32 {
            let slot = self.next_id.fetch_add(1, Ordering::Relaxed) & 0x3fff;
            0x3000 + slot
        }
    }

    impl HotkeyRegistration for WindowsHotkeyRegistration {
        fn unregister(&self) -> Result<(), HotkeyError> {
            if !self.active.swap(false, Ordering::SeqCst) {
                return Ok(());
            }
            let posted = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
            if posted == 0 {
                self.active.store(true, Ordering::SeqCst);
                return Err(HotkeyError::UnregisterFailed(
                    std::io::Error::last_os_error().to_string(),
                ));
            }
            match self.join.lock() {
                Ok(mut guard) => {
                    if let Some(handle) = guard.take() {
                        let _ = handle.join();
                    }
                    Ok(())
                }
                Err(_) => Err(HotkeyError::UnregisterFailed(
                    "hotkey mutex was poisoned".to_owned(),
                )),
            }
        }

        fn is_active(&self) -> bool {
            self.active.load(Ordering::SeqCst)
        }
    }

    impl Drop for WindowsHotkeyRegistration {
        fn drop(&mut self) {
            let _ = self.unregister();
        }
    }

    fn hotkey_modifiers(modifiers: &[HotkeyModifier]) -> u32 {
        let mut result = MOD_NOREPEAT;
        for modifier in modifiers {
            result |= match modifier {
                HotkeyModifier::Control => MOD_CONTROL,
                HotkeyModifier::Alt => MOD_ALT,
                HotkeyModifier::Shift => MOD_SHIFT,
                HotkeyModifier::Super => MOD_WIN,
            };
        }
        result
    }
}

#[cfg(windows)]
pub use windows::WindowsHotkeyRegistrar;
