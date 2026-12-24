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
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    Space,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
}

impl HotkeyKey {
    pub fn parse(token: &str) -> Result<Self, String> {
        let normalized = token.trim().to_ascii_uppercase();
        let key = match normalized.as_str() {
            "A" => Self::A,
            "B" => Self::B,
            "C" => Self::C,
            "D" => Self::D,
            "E" => Self::E,
            "F" => Self::F,
            "G" => Self::G,
            "H" => Self::H,
            "I" => Self::I,
            "J" => Self::J,
            "K" => Self::K,
            "L" => Self::L,
            "M" => Self::M,
            "N" => Self::N,
            "O" => Self::O,
            "P" => Self::P,
            "Q" => Self::Q,
            "R" => Self::R,
            "S" => Self::S,
            "T" => Self::T,
            "U" => Self::U,
            "V" => Self::V,
            "W" => Self::W,
            "X" => Self::X,
            "Y" => Self::Y,
            "Z" => Self::Z,
            "SPACE" => Self::Space,
            "F1" => Self::F1,
            "F2" => Self::F2,
            "F3" => Self::F3,
            "F4" => Self::F4,
            "F5" => Self::F5,
            "F6" => Self::F6,
            "F7" => Self::F7,
            "F8" => Self::F8,
            "F9" => Self::F9,
            "F10" => Self::F10,
            "F11" => Self::F11,
            "F12" => Self::F12,
            _ => {
                return Err(format!(
                    "unsupported hotkey key `{}`; expected A-Z, Space, or F1-F12",
                    token.trim()
                ))
            }
        };
        Ok(key)
    }

    pub const fn as_label(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
            Self::D => "D",
            Self::E => "E",
            Self::F => "F",
            Self::G => "G",
            Self::H => "H",
            Self::I => "I",
            Self::J => "J",
            Self::K => "K",
            Self::L => "L",
            Self::M => "M",
            Self::N => "N",
            Self::O => "O",
            Self::P => "P",
            Self::Q => "Q",
            Self::R => "R",
            Self::S => "S",
            Self::T => "T",
            Self::U => "U",
            Self::V => "V",
            Self::W => "W",
            Self::X => "X",
            Self::Y => "Y",
            Self::Z => "Z",
            Self::Space => "Space",
            Self::F1 => "F1",
            Self::F2 => "F2",
            Self::F3 => "F3",
            Self::F4 => "F4",
            Self::F5 => "F5",
            Self::F6 => "F6",
            Self::F7 => "F7",
            Self::F8 => "F8",
            Self::F9 => "F9",
            Self::F10 => "F10",
            Self::F11 => "F11",
            Self::F12 => "F12",
        }
    }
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

    /// Parses a chord string like `Ctrl+Alt+K`, `Ctrl+Shift+Space`, or `Alt+F9`.
    /// Requires at least one modifier, rejects duplicates, and requires one valid key.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let trimmed = spec.trim();
        if trimmed.is_empty() || trimmed.len() > 64 || trimmed.chars().any(char::is_control) {
            return Err("quick_search_hotkey must be 1..=64 printable characters".to_owned());
        }
        let mut modifiers = Vec::new();
        let mut key: Option<HotkeyKey> = None;
        for raw_part in trimmed.split('+') {
            let part = raw_part.trim();
            if part.is_empty() {
                return Err("hotkey chord contains an empty segment".to_owned());
            }
            let lower = part.to_ascii_lowercase();
            let modifier = match lower.as_str() {
                "ctrl" | "control" => Some(HotkeyModifier::Control),
                "alt" => Some(HotkeyModifier::Alt),
                "shift" => Some(HotkeyModifier::Shift),
                "win" | "super" | "meta" => Some(HotkeyModifier::Super),
                _ => None,
            };
            if let Some(m) = modifier {
                if modifiers.contains(&m) {
                    return Err(format!("duplicate modifier `{part}` in hotkey chord"));
                }
                modifiers.push(m);
            } else if key.is_some() {
                return Err(format!(
                    "hotkey chord must contain exactly one key, got extra `{part}`"
                ));
            } else {
                key = Some(HotkeyKey::parse(part)?);
            }
        }
        if modifiers.is_empty() {
            return Err(
                "hotkey chord requires at least one modifier (Ctrl, Alt, Shift, Win)".to_owned(),
            );
        }
        let Some(key) = key else {
            return Err("hotkey chord requires a key (A-Z, Space, or F1-F12)".to_owned());
        };
        Ok(Self { modifiers, key })
    }

    pub fn to_chord_string(&self) -> String {
        let mut parts: Vec<&'static str> = self
            .modifiers
            .iter()
            .map(|modifier| match modifier {
                HotkeyModifier::Control => "Ctrl",
                HotkeyModifier::Alt => "Alt",
                HotkeyModifier::Shift => "Shift",
                HotkeyModifier::Super => "Win",
            })
            .collect();
        parts.push(self.key.as_label());
        parts.join("+")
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
            let virtual_key = virtual_key_code(hotkey.key);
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

    fn virtual_key_code(key: HotkeyKey) -> u32 {
        match key {
            HotkeyKey::A => 0x41,
            HotkeyKey::B => 0x42,
            HotkeyKey::C => 0x43,
            HotkeyKey::D => 0x44,
            HotkeyKey::E => 0x45,
            HotkeyKey::F => 0x46,
            HotkeyKey::G => 0x47,
            HotkeyKey::H => 0x48,
            HotkeyKey::I => 0x49,
            HotkeyKey::J => 0x4A,
            HotkeyKey::K => VK_K,
            HotkeyKey::L => 0x4C,
            HotkeyKey::M => 0x4D,
            HotkeyKey::N => 0x4E,
            HotkeyKey::O => 0x4F,
            HotkeyKey::P => 0x50,
            HotkeyKey::Q => 0x51,
            HotkeyKey::R => 0x52,
            HotkeyKey::S => 0x53,
            HotkeyKey::T => 0x54,
            HotkeyKey::U => 0x55,
            HotkeyKey::V => 0x56,
            HotkeyKey::W => 0x57,
            HotkeyKey::X => 0x58,
            HotkeyKey::Y => 0x59,
            HotkeyKey::Z => 0x5A,
            HotkeyKey::Space => VK_SPACE,
            HotkeyKey::F1 => 0x70,
            HotkeyKey::F2 => 0x71,
            HotkeyKey::F3 => 0x72,
            HotkeyKey::F4 => 0x73,
            HotkeyKey::F5 => 0x74,
            HotkeyKey::F6 => 0x75,
            HotkeyKey::F7 => 0x76,
            HotkeyKey::F8 => 0x77,
            HotkeyKey::F9 => 0x78,
            HotkeyKey::F10 => 0x79,
            HotkeyKey::F11 => 0x7A,
            HotkeyKey::F12 => 0x7B,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_valid_and_invalid_hotkey_chords() {
        let default = GlobalHotkey::parse("Ctrl+Alt+K").expect("default chord");
        assert_eq!(default, GlobalHotkey::quick_search());
        assert_eq!(default.to_chord_string(), "Ctrl+Alt+K");

        let space = GlobalHotkey::parse(" control + shift + space ").expect("space chord");
        assert_eq!(space.to_chord_string(), "Ctrl+Shift+Space");

        let fn_key = GlobalHotkey::parse("Alt+F9").expect("function key chord");
        assert_eq!(fn_key.to_chord_string(), "Alt+F9");

        for invalid in [
            "",
            "K",
            "Ctrl+Ctrl+K",
            "Ctrl+",
            "Ctrl+K+J",
            "Ctrl+UnknownKey",
            "Ctrl+Alt",
        ] {
            assert!(
                GlobalHotkey::parse(invalid).is_err(),
                "expected `{invalid}` to be rejected"
            );
        }
    }
}
