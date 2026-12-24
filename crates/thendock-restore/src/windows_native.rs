use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};

use thendock_core::{CoreError, CoreResult, WindowBounds};
use windows::core::{IUnknown, BSTR, PCWSTR, PWSTR, VARIANT};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, BOOL, HANDLE, HLOCAL, HWND, LPARAM, RECT,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, WbemLocator, WBEM_FLAG_FORWARD_ONLY,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCondition, IUIAutomationElement,
    IUIAutomationSelectionItemPattern, IUIAutomationValuePattern, TreeScope_Descendants,
    UIA_AutomationIdPropertyId, UIA_ControlTypePropertyId, UIA_EditControlTypeId,
    UIA_NamePropertyId, UIA_SelectionItemPatternId, UIA_TabItemControlTypeId, UIA_ValuePatternId,
    UIA_PROPERTY_ID,
};
use windows::Win32::UI::Shell::CommandLineToArgvW;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindow, GetWindowLongW, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SetForegroundWindow,
    SetWindowPos, ShowWindowAsync, GWL_EXSTYLE, GW_OWNER, SWP_NOACTIVATE, SWP_NOZORDER, SW_RESTORE,
    SW_SHOW, WS_EX_TOOLWINDOW,
};

use crate::browser::{
    looks_like_url, BrowserKind, BrowserOsBackend, BrowserOsSnapshot, BrowserOsTab, BrowserOsWindow,
};
use crate::vscode::{
    EditorOsBackend, EditorOsProfile, EditorOsSnapshot, EditorOsWindow, EditorPosition,
    EditorWindowState, OpenEditorFile,
};

/// Read-only Win32/WMI/UI Automation backend.
///
/// Profile, workspace, tab URL and open-file facts are emitted only when they
/// are observable. Missing or ambiguous facts remain absent so the adapters
/// degrade instead of guessing.
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsNativeOsBackend;

struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    fn new() -> Self {
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self {
            initialized: result.is_ok(),
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() };
        }
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[derive(Debug, Clone)]
struct EnumeratedWindow {
    hwnd: usize,
    pid: u32,
    file_name: String,
    title: Option<String>,
}

fn window_locator(hwnd: usize, pid: u32) -> String {
    format!("hwnd:{hwnd:x}:pid:{pid}")
}

fn parse_window_locator(value: &str) -> Option<(usize, u32)> {
    let mut parts = value.split(':');
    if parts.next()? != "hwnd" {
        return None;
    }
    let hwnd = usize::from_str_radix(parts.next()?, 16).ok()?;
    if parts.next()? != "pid" {
        return None;
    }
    let pid = parts.next()?.parse().ok()?;
    (parts.next().is_none() && hwnd != 0 && pid != 0).then_some((hwnd, pid))
}

fn enumerate_windows() -> Vec<EnumeratedWindow> {
    let mut windows = Vec::new();
    let _ = unsafe {
        EnumWindows(
            Some(enum_window_proc),
            LPARAM((&mut windows as *mut Vec<EnumeratedWindow>) as isize),
        )
    };
    windows
}

unsafe extern "system" fn enum_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if lparam.0 == 0 || hwnd.0.is_null() {
        return true.into();
    }
    let windows = &mut *(lparam.0 as *mut Vec<EnumeratedWindow>);
    let visible = IsWindowVisible(hwnd).0 != 0;
    let minimized = IsIconic(hwnd).0 != 0;
    if !visible && !minimized {
        return true.into();
    }
    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if ex_style & WS_EX_TOOLWINDOW.0 != 0 {
        return true.into();
    }
    if GetWindow(hwnd, GW_OWNER).is_ok_and(|owner| !owner.0.is_null()) {
        return true.into();
    }
    let mut pid = 0_u32;
    let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 {
        return true.into();
    }
    let Some(executable) = query_process_image(pid) else {
        return true.into();
    };
    let Some(file_name) = executable
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
    else {
        return true.into();
    };
    windows.push(EnumeratedWindow {
        hwnd: hwnd.0 as usize,
        pid,
        file_name,
        title: get_window_title(hwnd),
    });
    true.into()
}

fn query_process_image(pid: u32) -> Option<PathBuf> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let _guard = OwnedHandle(handle);
    let mut buffer = vec![0_u16; 32_768];
    let mut length = buffer.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
    }
    .ok()?;
    (length > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buffer[..length as usize])))
}

fn get_window_title(hwnd: HWND) -> Option<String> {
    let length = unsafe { GetWindowTextLengthW(hwnd) };
    if length <= 0 {
        return None;
    }
    let mut buffer = vec![0_u16; (length as usize + 1).min(2049)];
    let written = unsafe { GetWindowTextW(hwnd, &mut buffer) };
    if written <= 0 {
        return None;
    }
    let title = String::from_utf16_lossy(&buffer[..written as usize]);
    let title = title.trim_end_matches('\0').trim();
    (!title.is_empty()).then(|| title.to_owned())
}

fn split_command_line(command_line: &str) -> Option<Vec<String>> {
    let wide: Vec<u16> = command_line.encode_utf16().chain(Some(0)).collect();
    let mut count = 0_i32;
    let argv = unsafe { CommandLineToArgvW(PCWSTR(wide.as_ptr()), &mut count) };
    if argv.is_null() {
        return None;
    }
    if count <= 0 {
        unsafe {
            LocalFree(HLOCAL(argv.cast::<c_void>()));
        }
        return None;
    }
    let args = (0..count)
        .map(|index| unsafe { (*argv.add(index as usize)).to_string().ok() })
        .collect::<Option<Vec<_>>>();
    unsafe {
        LocalFree(HLOCAL(argv.cast::<c_void>()));
    }
    args
}

fn query_command_lines(process_names: &[&str]) -> Option<HashMap<u32, String>> {
    unsafe {
        let locator: IWbemLocator =
            CoCreateInstance(&WbemLocator, None::<&IUnknown>, CLSCTX_INPROC_SERVER).ok()?;
        let namespace = BSTR::from("ROOT\\CIMV2");
        let empty = BSTR::new();
        let services = locator
            .ConnectServer(&namespace, &empty, &empty, &empty, 0, &empty, None)
            .ok()?;
        CoSetProxyBlanket(
            &services,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            PCWSTR::null(),
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )
        .ok()?;
        let mut result = HashMap::new();
        for name in process_names {
            let query =
                format!("SELECT ProcessId, CommandLine FROM Win32_Process WHERE Name = '{name}'");
            let enumerator = services
                .ExecQuery(
                    &BSTR::from("WQL"),
                    &BSTR::from(query.as_str()),
                    WBEM_FLAG_FORWARD_ONLY,
                    None,
                )
                .ok()?;
            loop {
                let mut objects = [None];
                let mut returned = 0_u32;
                let _ = enumerator.Next(1, &mut objects, &mut returned);
                if returned == 0 {
                    break;
                }
                let Some(object) = objects[0].as_ref() else {
                    continue;
                };
                let Some(pid) = wmi_u32(object, "ProcessId") else {
                    continue;
                };
                let Some(command_line) = wmi_string(object, "CommandLine") else {
                    continue;
                };
                if !command_line.trim().is_empty() {
                    result.insert(pid, command_line);
                }
            }
        }
        Some(result)
    }
}

unsafe fn wmi_string(object: &IWbemClassObject, field: &str) -> Option<String> {
    let wide: Vec<u16> = field.encode_utf16().chain(Some(0)).collect();
    let mut value = VARIANT::default();
    object
        .Get(PCWSTR(wide.as_ptr()), 0, &mut value, None, None)
        .ok()?;
    BSTR::try_from(&value).ok().map(|text| text.to_string())
}

unsafe fn wmi_u32(object: &IWbemClassObject, field: &str) -> Option<u32> {
    let wide: Vec<u16> = field.encode_utf16().chain(Some(0)).collect();
    let mut value = VARIANT::default();
    object
        .Get(PCWSTR(wide.as_ptr()), 0, &mut value, None, None)
        .ok()?;
    u32::try_from(&value)
        .ok()
        .or_else(|| {
            i32::try_from(&value)
                .ok()
                .and_then(|number| u32::try_from(number).ok())
        })
        .or_else(|| {
            u64::try_from(&value)
                .ok()
                .and_then(|number| u32::try_from(number).ok())
        })
}

fn split_option<'a>(arg: &'a str, name: &str) -> Option<Option<&'a str>> {
    if arg.eq_ignore_ascii_case(name) {
        return Some(None);
    }
    let prefix = arg.get(..name.len())?;
    if prefix.eq_ignore_ascii_case(name) && arg.as_bytes().get(name.len()) == Some(&b'=') {
        Some(Some(&arg[name.len() + 1..]))
    } else {
        None
    }
}

fn valid_browser_profile(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && !value.chars().any(char::is_control)
        && !value.contains('/')
        && !value.contains('\\')
        && value != "."
        && value != ".."
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct BrowserLaunchFacts {
    profile: Option<String>,
    private: bool,
    ambiguous_profile: bool,
}

fn parse_browser_launch_facts(args: &[String]) -> BrowserLaunchFacts {
    let mut facts = BrowserLaunchFacts::default();
    let mut profiles = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if ["--incognito", "--inprivate", "--guest"]
            .iter()
            .any(|flag| arg.eq_ignore_ascii_case(flag))
        {
            facts.private = true;
        }
        if let Some(inline) = split_option(arg, "--profile-directory") {
            let value = match inline {
                Some(value) => Some(value.to_owned()),
                None => {
                    index += 1;
                    args.get(index)
                        .filter(|value| !value.starts_with("--"))
                        .cloned()
                }
            };
            match value.filter(|value| valid_browser_profile(value)) {
                Some(value) => profiles.push(value.trim().to_owned()),
                None => facts.ambiguous_profile = true,
            }
        }
        index += 1;
    }
    let unique: HashSet<&str> = profiles.iter().map(String::as_str).collect();
    if !facts.private && !facts.ambiguous_profile && unique.len() == 1 {
        facts.profile = profiles.first().cloned();
    }
    facts
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EditorLaunchFacts {
    profile: EditorOsProfile,
    workspace_root: Option<PathBuf>,
    workspace_file: Option<PathBuf>,
}

fn is_workspace_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("code-workspace"))
}

fn title_confirms_workspace(title: Option<&str>, path: &Path, workspace_file: bool) -> bool {
    let Some(title) = title else {
        return false;
    };
    let Some(label) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let label = if workspace_file {
        path.file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or(label)
    } else {
        label
    };
    let trimmed = title.trim();
    let Some(body) = trimmed
        .strip_suffix(" - Visual Studio Code - Insiders")
        .or_else(|| trimmed.strip_suffix(" - Visual Studio Code"))
    else {
        return false;
    };
    let workspace_label = format!("{label} (Workspace)");
    body.split(" - ").map(str::trim).any(|segment| {
        let normalized = segment.trim_start_matches(['●', '•', '*', ' ']);
        normalized == label || normalized == workspace_label
    })
}

fn parse_editor_launch_facts(args: &[String], single_window: bool) -> EditorLaunchFacts {
    const VALUE_FLAGS: &[&str] = &[
        "--user-data-dir",
        "--extensions-dir",
        "--remote",
        "--locale",
        "--goto",
        "--folder-uri",
        "--file-uri",
        "--command",
        "--log",
        "--extensionDevelopmentPath",
        "--extensionTestsPath",
    ];
    let mut profiles = Vec::new();
    let mut profile_invalid = false;
    let mut custom_user_data = false;
    let mut roots = Vec::new();
    let mut workspace_files = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if let Some(inline) = split_option(arg, "--profile") {
            let value = match inline {
                Some(value) => Some(value.to_owned()),
                None => {
                    index += 1;
                    args.get(index)
                        .filter(|value| !value.starts_with("--"))
                        .cloned()
                }
            };
            match value
                .filter(|value| !value.trim().is_empty() && !value.chars().any(char::is_control))
            {
                Some(value) => profiles.push(value.trim().to_owned()),
                None => profile_invalid = true,
            }
            index += 1;
            continue;
        }
        if let Some(inline) = split_option(arg, "--user-data-dir") {
            custom_user_data = true;
            let inline_value = inline.is_some();
            if !inline_value {
                index += 1;
            }
            index += 1;
            continue;
        }
        if VALUE_FLAGS
            .iter()
            .any(|flag| split_option(arg, flag).is_some())
        {
            if !arg.contains('=') {
                index += 1;
            }
            index += 1;
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        let path = PathBuf::from(arg);
        if path.is_absolute() {
            if let Ok(metadata) = fs::metadata(&path) {
                if metadata.is_dir() {
                    push_path_unique(&mut roots, path);
                } else if is_workspace_file(&path) {
                    push_path_unique(&mut workspace_files, path);
                }
            }
        }
        index += 1;
    }

    // Process-level flags are only trusted when this PID owns one window.
    // Multiple windows in one process can use different profiles.
    let profile = if !single_window || profile_invalid || custom_user_data {
        EditorOsProfile::Unknown
    } else {
        let unique: HashSet<&str> = profiles.iter().map(String::as_str).collect();
        if profiles.is_empty() {
            EditorOsProfile::Default
        } else if unique.len() == 1 {
            EditorOsProfile::Named(profiles[0].clone())
        } else {
            EditorOsProfile::Unknown
        }
    };
    EditorLaunchFacts {
        profile,
        workspace_root: single_path(roots),
        workspace_file: single_path(workspace_files),
    }
}

fn single_path(paths: Vec<PathBuf>) -> Option<PathBuf> {
    (paths.len() == 1)
        .then(|| paths.into_iter().next())
        .flatten()
}

fn push_path_unique(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.iter().any(|existing| path_eq(existing, &path)) {
        paths.push(path);
    }
}

fn path_eq(left: &Path, right: &Path) -> bool {
    left.to_string_lossy()
        .eq_ignore_ascii_case(&right.to_string_lossy())
}

const MAX_UIA_ELEMENTS: i32 = 256;

struct UiaSession {
    automation: IUIAutomation,
}

impl UiaSession {
    fn new() -> Option<Self> {
        let automation =
            unsafe { CoCreateInstance(&CUIAutomation, None::<&IUnknown>, CLSCTX_INPROC_SERVER) }
                .ok()?;
        Some(Self { automation })
    }
}

fn property_condition(
    automation: &IUIAutomation,
    property: UIA_PROPERTY_ID,
    value: VARIANT,
) -> Option<IUIAutomationCondition> {
    unsafe { automation.CreatePropertyCondition(property, &value) }.ok()
}

fn element_value(element: &IUIAutomationElement) -> Option<String> {
    let pattern =
        unsafe { element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
            .ok()?;
    let value = unsafe { pattern.CurrentValue() }.ok()?.to_string();
    let value = value.trim();
    (!value.is_empty() && !value.chars().any(char::is_control)).then(|| value.to_owned())
}

fn valid_ui_url(value: &str) -> Option<String> {
    let value = value.trim();
    (looks_like_url(value) && !value.chars().any(char::is_control)).then(|| value.to_owned())
}

fn known_address_bar_name(value: &str) -> bool {
    let normalized = value.trim().to_ascii_lowercase();
    normalized == "address and search bar"
        || normalized == "address bar"
        || normalized == "search or enter web address"
        || value.trim() == "\u{5730}\u{5740}\u{548c}\u{641c}\u{7d22}\u{680f}"
        || value.trim() == "\u{5730}\u{5740}\u{680f}"
}

fn normalize_ui_address(value: &str) -> Option<String> {
    let value = value.trim();
    if let Some(url) = valid_ui_url(value) {
        return Some(url);
    }
    if value.chars().any(char::is_control) || value.chars().any(char::is_whitespace) {
        return None;
    }
    let lower = value.to_ascii_lowercase();
    let host_end = lower.find(['/', '?', '#']).unwrap_or(lower.len());
    let authority = &lower[..host_end];
    let loopback = authority == "localhost"
        || authority.starts_with("localhost:")
        || authority == "127.0.0.1"
        || authority.starts_with("127.0.0.1:")
        || authority == "[::1]"
        || authority.starts_with("[::1]:");
    let scheme = if loopback { "http://" } else { "https://" };
    valid_ui_url(&format!("{scheme}{value}"))
}

fn private_window_marker(value: &str) -> bool {
    let lowered = value.to_ascii_lowercase();
    lowered.contains("incognito")
        || lowered.contains("inprivate")
        || value.contains("\u{65e0}\u{75d5}")
        || value.contains("\u{9690}\u{79c1}\u{6a21}\u{5f0f}")
        || value.contains("\u{9690}\u{79c1}\u{6d4f}\u{89c8}")
        || value.contains("\u{9690}\u{79c1}\u{7a97}\u{53e3}")
        || value.contains("\u{79c1}\u{5bc6}\u{6d4f}\u{89c8}")
}

fn uia_indicates_private(automation: &IUIAutomation, root: &IUIAutomationElement) -> bool {
    if unsafe { root.CurrentName() }
        .ok()
        .is_some_and(|name| private_window_marker(&name.to_string()))
    {
        return true;
    }
    [
        "Incognito",
        "InPrivate",
        "\u{65e0}\u{75d5}",
        "\u{9690}\u{79c1}\u{6a21}\u{5f0f}",
        "\u{9690}\u{79c1}\u{6d4f}\u{89c8}",
        "\u{9690}\u{79c1}\u{7a97}\u{53e3}",
        "\u{79c1}\u{5bc6}\u{6d4f}\u{89c8}",
    ]
    .iter()
    .any(|marker| {
        let Some(condition) =
            property_condition(automation, UIA_NamePropertyId, VARIANT::from(*marker))
        else {
            return false;
        };
        unsafe { root.FindFirst(TreeScope_Descendants, &condition) }.is_ok()
    })
}

fn address_bar_url(automation: &IUIAutomation, root: &IUIAutomationElement) -> Option<String> {
    let edit = property_condition(
        automation,
        UIA_ControlTypePropertyId,
        VARIANT::from(UIA_EditControlTypeId.0),
    )?;
    let elements = unsafe { root.FindAll(TreeScope_Descendants, &edit) }.ok()?;
    let count = unsafe { elements.Length() }.ok()?;
    if count <= 0 || count > MAX_UIA_ELEMENTS {
        return None;
    }
    let mut candidates = Vec::new();
    // Web content can also contain Edit controls, so accept only known
    // omnibox automation identifiers or current localized browser labels.
    let identifiers = ["omnibox", "addressbar-input", "address-bar", "addressbar"];
    for index in 0..count {
        let Ok(element) = (unsafe { elements.GetElement(index) }) else {
            continue;
        };
        let automation_id = unsafe { element.CurrentAutomationId() }
            .ok()
            .map(|value| value.to_string())
            .unwrap_or_default();
        let name = unsafe { element.CurrentName() }
            .ok()
            .map(|value| value.to_string())
            .unwrap_or_default();
        if !identifiers
            .iter()
            .any(|known| automation_id.eq_ignore_ascii_case(known))
            && !known_address_bar_name(&name)
        {
            continue;
        }
        if let Some(url) = element_value(&element).and_then(|value| normalize_ui_address(&value)) {
            if !candidates.contains(&url) {
                candidates.push(url);
            }
        }
    }
    (candidates.len() == 1).then(|| candidates.remove(0))
}

fn browser_uia_tabs(
    automation: &IUIAutomation,
    hwnd: usize,
    title: Option<&str>,
) -> Option<Vec<BrowserOsTab>> {
    if title.is_some_and(private_window_marker) {
        return None;
    }
    let root = unsafe { automation.ElementFromHandle(HWND(hwnd as *mut c_void)) }.ok()?;
    if uia_indicates_private(automation, &root) {
        return None;
    }
    let condition = property_condition(
        automation,
        UIA_ControlTypePropertyId,
        VARIANT::from(UIA_TabItemControlTypeId.0),
    )?;
    let elements = unsafe { root.FindAll(TreeScope_Descendants, &condition) }.ok()?;
    let count = unsafe { elements.Length() }.ok()?;
    if count <= 0 || count > MAX_UIA_ELEMENTS {
        return None;
    }
    let address_url = address_bar_url(automation, &root);
    let mut selected_index = None;
    let mut selected_count = 0_usize;
    let mut tabs = Vec::with_capacity(count as usize);
    for index in 0..count {
        let element = unsafe { elements.GetElement(index) }.ok()?;
        let selected = unsafe {
            element.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                UIA_SelectionItemPatternId,
            )
        }
        .ok()
        .and_then(|pattern| unsafe { pattern.CurrentIsSelected() }.ok())
        .is_some_and(|selected| selected.0 != 0);
        if selected {
            selected_count += 1;
            selected_index = Some(index as usize);
        }
        tabs.push(BrowserOsTab {
            tab_id: format!("uia-tab-{index}"),
            url: None,
            tab_group: None,
        });
    }
    if let Some(index) = selected_index.filter(|_| selected_count == 1) {
        if tabs[index].url.is_none() {
            tabs[index].url = address_url;
        }
    } else if tabs.len() == 1 && tabs[0].url.is_none() {
        tabs[0].url = address_url;
    }
    Some(tabs)
}

#[derive(Default)]
struct EditorUiaReadback {
    open_files: Vec<OpenEditorFile>,
}

fn editor_element_text_candidates(element: &IUIAutomationElement) -> Vec<String> {
    let mut candidates = Vec::new();
    if let Ok(name) = unsafe { element.CurrentName() } {
        candidates.push(name.to_string());
    }
    if let Ok(help) = unsafe { element.CurrentHelpText() } {
        candidates.push(help.to_string());
    }
    if let Some(value) = element_value(element) {
        candidates.push(value);
    }
    candidates
}

fn parse_editor_status_position(value: &str) -> Option<EditorPosition> {
    let normalized = value.trim().replace(['\u{ff0c}', '\u{3001}'], ",");
    if normalized.len() > 80 {
        return None;
    }
    let (line_part, column_part) = normalized.split_once(',')?;
    let line = parse_editor_status_component(line_part, &["line", "ln", "\u{884c}"])?;
    let column = parse_editor_status_component(column_part, &["column", "col", "\u{5217}"])?;
    (line > 0 && column > 0).then_some(EditorPosition { line, column })
}

fn parse_editor_status_component(value: &str, prefixes: &[&str]) -> Option<u32> {
    let value = value.trim();
    let lower = value.to_ascii_lowercase();
    let mut remainder = None;
    for prefix in prefixes {
        if lower.starts_with(prefix) {
            remainder = Some(value.get(prefix.len()..)?.trim());
            break;
        }
    }
    let remainder = remainder?;
    (!remainder.is_empty() && remainder.chars().all(|ch| ch.is_ascii_digit()))
        .then(|| remainder.parse().ok())
        .flatten()
}

const EDITOR_STATUS_ITEM_AUTOMATION_ID: &str = "status.editor.selection";

struct EditorStatusItem {
    automation_id: String,
    in_bottom_region: bool,
    texts: Vec<String>,
}

fn editor_status_item_in_bottom_region(root: &RECT, item: &RECT) -> bool {
    let root_width = i64::from(root.right) - i64::from(root.left);
    let root_height = i64::from(root.bottom) - i64::from(root.top);
    let item_width = i64::from(item.right) - i64::from(item.left);
    let item_height = i64::from(item.bottom) - i64::from(item.top);
    if root_width <= 0 || root_height <= 0 || item_width <= 0 || item_height <= 0 {
        return false;
    }
    let bottom_strip = (root_height / 10).max(48);
    let maximum_height = (root_height / 20).max(32);
    i64::from(item.left) >= i64::from(root.left)
        && i64::from(item.right) <= i64::from(root.right)
        && i64::from(item.top) >= i64::from(root.bottom) - bottom_strip
        && i64::from(item.bottom) <= i64::from(root.bottom) + 2
        && item_height <= maximum_height
}

fn unique_editor_status_position(items: &[EditorStatusItem]) -> Option<EditorPosition> {
    let mut recognized = items.iter().filter(|item| {
        item.automation_id == EDITOR_STATUS_ITEM_AUTOMATION_ID && item.in_bottom_region
    });
    let item = recognized.next()?;
    if recognized.next().is_some() {
        return None;
    }
    let mut positions = Vec::new();
    for text in &item.texts {
        if let Some(position) = parse_editor_status_position(text) {
            if !positions.contains(&position) {
                positions.push(position);
            }
        }
    }
    (positions.len() == 1).then(|| positions.remove(0))
}

fn editor_uia_status_position(
    automation: &IUIAutomation,
    root: &IUIAutomationElement,
) -> Option<EditorPosition> {
    let root_rect = unsafe { root.CurrentBoundingRectangle() }.ok()?;
    let condition = property_condition(
        automation,
        UIA_AutomationIdPropertyId,
        VARIANT::from(EDITOR_STATUS_ITEM_AUTOMATION_ID),
    )?;
    let elements = unsafe { root.FindAll(TreeScope_Descendants, &condition) }.ok()?;
    let count = unsafe { elements.Length() }.ok()?;
    if count <= 0 || count > 8 {
        return None;
    }
    let mut items = Vec::with_capacity(count as usize);
    for index in 0..count {
        let element = unsafe { elements.GetElement(index) }.ok()?;
        let automation_id = unsafe { element.CurrentAutomationId() }.ok()?.to_string();
        let rect = unsafe { element.CurrentBoundingRectangle() }.ok()?;
        items.push(EditorStatusItem {
            automation_id,
            in_bottom_region: editor_status_item_in_bottom_region(&root_rect, &rect),
            texts: editor_element_text_candidates(&element),
        });
    }
    unique_editor_status_position(&items)
}

fn assign_editor_uia_position(
    files: &mut [OpenEditorFile],
    selected_paths: &[PathBuf],
    selected_tab_count: usize,
    selected_path_unresolved: bool,
    position: EditorPosition,
) -> bool {
    if selected_tab_count != 1 || selected_path_unresolved || selected_paths.len() != 1 {
        return false;
    }
    let active_path = &selected_paths[0];
    let Some(file) = files
        .iter_mut()
        .find(|file| path_eq(&file.path, active_path))
    else {
        return false;
    };
    file.position = Some(position);
    true
}

fn editor_uia_open_files(automation: &IUIAutomation, hwnd: usize) -> EditorUiaReadback {
    let Ok(root) = (unsafe { automation.ElementFromHandle(HWND(hwnd as *mut c_void)) }) else {
        return EditorUiaReadback::default();
    };
    let Some(condition) = property_condition(
        automation,
        UIA_ControlTypePropertyId,
        VARIANT::from(UIA_TabItemControlTypeId.0),
    ) else {
        return EditorUiaReadback::default();
    };
    let Ok(elements) = (unsafe { root.FindAll(TreeScope_Descendants, &condition) }) else {
        return EditorUiaReadback::default();
    };
    let Ok(count) = (unsafe { elements.Length() }) else {
        return EditorUiaReadback::default();
    };
    if count <= 0 || count > MAX_UIA_ELEMENTS {
        return EditorUiaReadback::default();
    }
    let mut files = Vec::new();
    let mut selected_paths = Vec::new();
    let mut selected_tab_count = 0_usize;
    let mut selected_path_unresolved = false;
    for index in 0..count {
        let Ok(element) = (unsafe { elements.GetElement(index) }) else {
            continue;
        };
        let mut tab_paths = Vec::new();
        for candidate in editor_element_text_candidates(&element) {
            let path = PathBuf::from(candidate.trim());
            if path.is_absolute()
                && fs::metadata(&path).is_ok_and(|metadata| metadata.is_file())
                && !tab_paths
                    .iter()
                    .any(|existing: &PathBuf| path_eq(existing, &path))
            {
                tab_paths.push(path);
            }
        }
        let selected = unsafe {
            element.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                UIA_SelectionItemPatternId,
            )
        }
        .ok()
        .and_then(|pattern| unsafe { pattern.CurrentIsSelected() }.ok())
        .is_some_and(|selected| selected.0 != 0);
        if selected {
            selected_tab_count = selected_tab_count.saturating_add(1);
            if tab_paths.len() == 1 {
                let path = tab_paths[0].clone();
                if !selected_paths
                    .iter()
                    .any(|existing: &PathBuf| path_eq(existing, &path))
                {
                    selected_paths.push(path);
                }
            } else {
                selected_path_unresolved = true;
            }
        }
        for path in tab_paths {
            if !files
                .iter()
                .any(|file: &OpenEditorFile| path_eq(&file.path, &path))
            {
                files.push(OpenEditorFile {
                    path,
                    position: None,
                });
            }
        }
    }
    if let Some(position) = editor_uia_status_position(automation, &root) {
        assign_editor_uia_position(
            &mut files,
            &selected_paths,
            selected_tab_count,
            selected_path_unresolved,
            position,
        );
    }
    EditorUiaReadback { open_files: files }
}

impl WindowsNativeOsBackend {
    fn inspect_browser(self, browser: BrowserKind) -> CoreResult<BrowserOsSnapshot> {
        let _com = ComGuard::new();
        let expected = match browser {
            BrowserKind::Chrome => "chrome.exe",
            BrowserKind::Edge => "msedge.exe",
            BrowserKind::Doubao => "doubaobrowser.exe",
        };
        let windows: Vec<EnumeratedWindow> = enumerate_windows()
            .into_iter()
            .filter(|window| window.file_name == expected)
            .collect();
        if windows.is_empty() {
            return Ok(BrowserOsSnapshot::default());
        }
        let command_lines = query_command_lines(&[expected]).unwrap_or_default();
        let mut by_pid: HashMap<u32, usize> = HashMap::new();
        for window in &windows {
            *by_pid.entry(window.pid).or_default() += 1;
        }
        let uia = UiaSession::new();
        let mut snapshot = BrowserOsSnapshot::default();
        for window in windows {
            let facts = command_lines
                .get(&window.pid)
                .and_then(|command_line| split_command_line(command_line))
                .map(|args| parse_browser_launch_facts(args.get(1..).unwrap_or_default()))
                .unwrap_or_default();
            let single_window = by_pid.get(&window.pid).copied() == Some(1);
            let private =
                facts.private || window.title.as_deref().is_some_and(private_window_marker);
            let profile = (single_window && !private)
                .then_some(facts.profile)
                .flatten();
            let tabs = if profile.is_some() && !private {
                uia.as_ref().and_then(|uia| {
                    browser_uia_tabs(&uia.automation, window.hwnd, window.title.as_deref())
                })
            } else {
                None
            };
            if !unsafe { IsWindow(HWND(window.hwnd as *mut c_void)) }.as_bool() {
                continue;
            }
            snapshot.windows.push(BrowserOsWindow {
                browser: Some(browser),
                window_id: window_locator(window.hwnd, window.pid),
                profile,
                tabs,
            });
        }
        Ok(snapshot)
    }
}

impl BrowserOsBackend for WindowsNativeOsBackend {
    fn inspect(&self, browser: BrowserKind) -> CoreResult<BrowserOsSnapshot> {
        self.inspect_browser(browser)
    }
}

fn is_vscode_executable_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("code.exe") || name.eq_ignore_ascii_case("code - insiders.exe")
}

impl WindowsNativeOsBackend {
    fn inspect_editor_windows(self) -> CoreResult<Vec<EditorOsWindow>> {
        let _com = ComGuard::new();
        let windows: Vec<EnumeratedWindow> = enumerate_windows()
            .into_iter()
            .filter(|window| is_vscode_executable_name(&window.file_name))
            .collect();
        if windows.is_empty() {
            return Ok(Vec::new());
        }
        let command_lines =
            query_command_lines(&["Code.exe", "Code - Insiders.exe"]).unwrap_or_default();
        let mut by_pid: HashMap<u32, usize> = HashMap::new();
        for window in &windows {
            *by_pid.entry(window.pid).or_default() += 1;
        }
        let uia = UiaSession::new();
        let mut result = Vec::new();
        for window in windows {
            let single_window = by_pid.get(&window.pid).copied() == Some(1);
            let args = command_lines
                .get(&window.pid)
                .and_then(|command_line| split_command_line(command_line));
            let facts = args
                .map(|args| {
                    parse_editor_launch_facts(args.get(1..).unwrap_or_default(), single_window)
                })
                .unwrap_or(EditorLaunchFacts {
                    profile: EditorOsProfile::Unknown,
                    workspace_root: None,
                    workspace_file: None,
                });
            let profile_verified = !matches!(facts.profile, EditorOsProfile::Unknown);
            let workspace_root = facts
                .workspace_root
                .filter(|path| title_confirms_workspace(window.title.as_deref(), path, false));
            let workspace_file = facts
                .workspace_file
                .filter(|path| title_confirms_workspace(window.title.as_deref(), path, true));
            let mut open_files: Vec<OpenEditorFile> = Vec::new();
            if profile_verified {
                if let Some(uia) = uia.as_ref() {
                    for file in editor_uia_open_files(&uia.automation, window.hwnd).open_files {
                        if !open_files
                            .iter()
                            .any(|existing| path_eq(&existing.path, &file.path))
                        {
                            open_files.push(file);
                        }
                    }
                }
            }
            if !unsafe { IsWindow(HWND(window.hwnd as *mut c_void)) }.as_bool() {
                continue;
            }
            result.push(EditorOsWindow {
                window_id: window_locator(window.hwnd, window.pid),
                profile: facts.profile,
                workspace_root,
                workspace_file,
                open_files,
            });
        }
        Ok(result)
    }
}

fn same_editor_window(left: &EditorWindowState, right: &EditorWindowState) -> bool {
    left.window_id == right.window_id
        && left.profile == right.profile
        && match (&left.workspace_root, &right.workspace_root) {
            (None, None) => true,
            (Some(left), Some(right)) => path_eq(left, right),
            _ => false,
        }
        && match (&left.workspace_file, &right.workspace_file) {
            (None, None) => true,
            (Some(left), Some(right)) => path_eq(left, right),
            _ => false,
        }
        && left.open_files.iter().all(|expected| {
            right.open_files.iter().any(|actual| {
                path_eq(&expected.path, &actual.path)
                    && match (expected.position, actual.position) {
                        (Some(expected), Some(actual)) => expected == actual,
                        (Some(_), None) => false,
                        (None, _) => true,
                    }
            })
        })
}

impl WindowsNativeOsBackend {
    fn verified_editor_hwnd(&self, expected: &EditorWindowState) -> CoreResult<HWND> {
        let current = self.inspect_editor_windows()?;
        let Some(window) = current.into_iter().find(|candidate| {
            candidate.window_id == expected.window_id
                && candidate.profile
                    == match expected.profile.as_deref() {
                        Some(profile) => EditorOsProfile::Named(profile.to_owned()),
                        None => EditorOsProfile::Default,
                    }
        }) else {
            return Err(CoreError::NotFound(
                "the matched Visual Studio Code window disappeared".into(),
            ));
        };
        let current_state = EditorWindowState {
            window_id: window.window_id,
            profile: expected.profile.clone(),
            workspace_root: window.workspace_root,
            workspace_file: window.workspace_file,
            open_files: window.open_files,
        };
        if !same_editor_window(expected, &current_state) {
            return Err(CoreError::NotFound(
                "the matched Visual Studio Code window changed before reuse".into(),
            ));
        }
        let (hwnd, pid) = parse_window_locator(&expected.window_id)
            .ok_or_else(|| CoreError::InvalidInput("editor window locator is invalid".into()))?;
        let hwnd = HWND(hwnd as *mut c_void);
        if !unsafe { IsWindow(hwnd) }.as_bool() {
            return Err(CoreError::NotFound(
                "the matched Visual Studio Code window disappeared".into(),
            ));
        }
        let mut live_pid = 0_u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut live_pid));
        }
        let executable_matches = query_process_image(live_pid).is_some_and(|path| {
            path.file_name()
                .is_some_and(|name| is_vscode_executable_name(&name.to_string_lossy()))
        });
        if live_pid != pid || !executable_matches {
            return Err(CoreError::NotFound(
                "the matched Visual Studio Code window no longer refers to the same process".into(),
            ));
        }
        Ok(hwnd)
    }

    fn focus_editor_window(&self, expected: &EditorWindowState) -> CoreResult<()> {
        let hwnd = self.verified_editor_hwnd(expected)?;
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindowAsync(hwnd, SW_RESTORE);
            } else if !IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindowAsync(hwnd, SW_SHOW);
            }
            if !SetForegroundWindow(hwnd).as_bool() {
                if !IsWindow(hwnd).as_bool() {
                    return Err(CoreError::NotFound(
                        "the matched Visual Studio Code window disappeared before focus".into(),
                    ));
                }
                return Err(CoreError::Unavailable(
                    "Windows rejected focusing the verified Visual Studio Code window".into(),
                ));
            }
        }
        Ok(())
    }

    fn place_editor_window(
        &self,
        expected: &EditorWindowState,
        bounds: WindowBounds,
    ) -> CoreResult<()> {
        if bounds.width == 0 || bounds.height == 0 {
            return Err(CoreError::InvalidInput(
                "window bounds must have positive dimensions".into(),
            ));
        }
        let width = i32::try_from(bounds.width)
            .map_err(|_| CoreError::InvalidInput("window width exceeds the Win32 range".into()))?;
        let height = i32::try_from(bounds.height)
            .map_err(|_| CoreError::InvalidInput("window height exceeds the Win32 range".into()))?;
        let hwnd = self.verified_editor_hwnd(expected)?;
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindowAsync(hwnd, SW_RESTORE);
            } else if !IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindowAsync(hwnd, SW_SHOW);
            }
            let positioned = SetWindowPos(
                hwnd,
                HWND::default(),
                bounds.x,
                bounds.y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if let Err(error) = positioned {
                if !IsWindow(hwnd).as_bool() {
                    return Err(CoreError::NotFound(
                        "the matched Visual Studio Code window disappeared before placement".into(),
                    ));
                }
                return Err(CoreError::Unavailable(format!(
                    "Windows rejected positioning the verified Visual Studio Code window: {error}"
                )));
            }
            Ok(())
        }
    }
}

impl EditorOsBackend for WindowsNativeOsBackend {
    fn inspect(&self) -> CoreResult<EditorOsSnapshot> {
        Ok(EditorOsSnapshot {
            windows: self.inspect_editor_windows()?,
        })
    }

    fn focus_window(&self, window: &EditorWindowState) -> CoreResult<()> {
        self.focus_editor_window(window)
    }

    fn place_window(&self, window: &EditorWindowState, bounds: WindowBounds) -> CoreResult<()> {
        self.place_editor_window(window, bounds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_status_readback_parses_only_bounded_english_and_chinese_coordinates() {
        assert_eq!(
            parse_editor_status_position("Ln 12, Col 4"),
            Some(EditorPosition {
                line: 12,
                column: 4
            })
        );
        assert_eq!(
            parse_editor_status_position("Line 7, Column 2"),
            Some(EditorPosition { line: 7, column: 2 })
        );
        assert_eq!(
            parse_editor_status_position("\u{884c} 9\u{ff0c}\u{5217} 3"),
            Some(EditorPosition { line: 9, column: 3 })
        );
        for invalid in [
            "",
            "Ln 0, Col 1",
            "Ln 1, Col 0",
            "prefix Ln 1, Col 2",
            "Ln 1, Col 2 suffix",
            "Ln -1, Col 2",
        ] {
            assert_eq!(parse_editor_status_position(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn editor_position_is_attached_only_to_one_uniquely_selected_tab() {
        let first = PathBuf::from("C:/synthetic/first.rs");
        let second = PathBuf::from("C:/synthetic/second.rs");
        let mut files = vec![
            OpenEditorFile {
                path: first.clone(),
                position: None,
            },
            OpenEditorFile {
                path: second.clone(),
                position: None,
            },
        ];
        let position = EditorPosition { line: 8, column: 3 };

        assert!(!assign_editor_uia_position(
            &mut files,
            &[first.clone(), second.clone()],
            2,
            false,
            position
        ));
        assert!(files.iter().all(|file| file.position.is_none()));

        assert!(assign_editor_uia_position(
            &mut files,
            std::slice::from_ref(&second),
            1,
            false,
            position
        ));
        assert!(files[0].position.is_none());
        assert_eq!(files[1].position, Some(position));

        let mut single = vec![OpenEditorFile {
            path: first.clone(),
            position: None,
        }];
        assert!(!assign_editor_uia_position(
            &mut single,
            &[],
            0,
            false,
            position
        ));
        assert!(!assign_editor_uia_position(
            &mut single,
            &[],
            1,
            true,
            position
        ));
        assert!(single[0].position.is_none());

        assert!(assign_editor_uia_position(
            &mut single,
            std::slice::from_ref(&first),
            1,
            false,
            position
        ));
        assert_eq!(single[0].position, Some(position));

        single.push(OpenEditorFile {
            path: second,
            position: None,
        });
        single[0].position = None;
        assert!(!assign_editor_uia_position(
            &mut single,
            &[],
            0,
            false,
            position
        ));
        assert!(single.iter().all(|file| file.position.is_none()));
    }

    #[test]
    fn editor_status_readback_rejects_content_decoys_and_ambiguous_items() {
        let root = RECT {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 800,
        };
        let editor_content = RECT {
            left: 100,
            top: 300,
            right: 500,
            bottom: 320,
        };
        let status_bar = RECT {
            left: 900,
            top: 778,
            right: 1000,
            bottom: 800,
        };
        assert!(!editor_status_item_in_bottom_region(&root, &editor_content));
        assert!(editor_status_item_in_bottom_region(&root, &status_bar));

        let decoy = EditorStatusItem {
            automation_id: "editor.content".into(),
            in_bottom_region: true,
            texts: vec!["Ln 4, Col 2".into()],
        };
        assert_eq!(unique_editor_status_position(&[decoy]), None);

        let wrong_region = EditorStatusItem {
            automation_id: EDITOR_STATUS_ITEM_AUTOMATION_ID.into(),
            in_bottom_region: false,
            texts: vec!["Ln 4, Col 2".into()],
        };
        assert_eq!(unique_editor_status_position(&[wrong_region]), None);

        let valid = EditorStatusItem {
            automation_id: EDITOR_STATUS_ITEM_AUTOMATION_ID.into(),
            in_bottom_region: true,
            texts: vec!["Ln 4, Col 2".into()],
        };
        assert_eq!(
            unique_editor_status_position(&[valid]),
            Some(EditorPosition { line: 4, column: 2 })
        );

        let first = EditorStatusItem {
            automation_id: EDITOR_STATUS_ITEM_AUTOMATION_ID.into(),
            in_bottom_region: true,
            texts: vec!["Ln 4, Col 2".into()],
        };
        let second = EditorStatusItem {
            automation_id: EDITOR_STATUS_ITEM_AUTOMATION_ID.into(),
            in_bottom_region: true,
            texts: vec!["Ln 7, Col 3".into()],
        };
        assert_eq!(unique_editor_status_position(&[first, second]), None);

        let conflicting_attributes = EditorStatusItem {
            automation_id: EDITOR_STATUS_ITEM_AUTOMATION_ID.into(),
            in_bottom_region: true,
            texts: vec!["Ln 4, Col 2".into(), "Ln 9, Col 1".into()],
        };
        assert_eq!(
            unique_editor_status_position(&[conflicting_attributes]),
            None
        );
    }

    #[test]
    fn window_locator_round_trips_and_rejects_malformed_values() {
        let locator = window_locator(0xabc, 4321);
        assert_eq!(locator, "hwnd:abc:pid:4321");
        assert_eq!(parse_window_locator(&locator), Some((0xabc, 4321)));
        for invalid in [
            "",
            "hwnd:0:pid:1",
            "hwnd:abc:pid:0",
            "hwnd:xyz:pid:1",
            "window:abc:pid:1",
            "hwnd:abc:pid:1:extra",
        ] {
            assert_eq!(parse_window_locator(invalid), None);
        }
    }

    #[test]
    fn synthetic_command_line_parses_quoted_arguments() {
        let args = split_command_line(
            r#""C:\Synthetic\Chrome\chrome.exe" --profile-directory="Work Profile" --new-tab "https://example.test/a b""#,
        )
        .unwrap();
        assert_eq!(args[0], r"C:\Synthetic\Chrome\chrome.exe");
        assert_eq!(args[1], "--profile-directory=Work Profile");
        assert_eq!(args[3], "https://example.test/a b");
    }

    #[test]
    fn browser_launch_facts_require_one_explicit_safe_profile() {
        let work = vec![
            "--profile-directory".to_owned(),
            "Work".to_owned(),
            "--new-tab".to_owned(),
        ];
        let facts = parse_browser_launch_facts(&work);
        assert_eq!(facts.profile.as_deref(), Some("Work"));
        assert!(!facts.private);

        let conflicting = vec![
            "--profile-directory=Work".to_owned(),
            "--profile-directory=Personal".to_owned(),
        ];
        assert_eq!(parse_browser_launch_facts(&conflicting).profile, None);

        let private = vec![
            "--profile-directory=Work".to_owned(),
            "--incognito".to_owned(),
        ];
        let facts = parse_browser_launch_facts(&private);
        assert!(facts.private);
        assert_eq!(facts.profile, None);
    }

    #[test]
    fn current_edge_omnibox_values_and_localized_labels_are_normalized() {
        assert_eq!(
            normalize_ui_address("127.0.0.1:48123/synthetic-edge").as_deref(),
            Some("http://127.0.0.1:48123/synthetic-edge")
        );
        assert_eq!(
            normalize_ui_address("localhost:9000/page").as_deref(),
            Some("http://localhost:9000/page")
        );
        assert_eq!(
            normalize_ui_address("example.test/path").as_deref(),
            Some("https://example.test/path")
        );
        assert_eq!(
            normalize_ui_address("https://example.test/path").as_deref(),
            Some("https://example.test/path")
        );
        assert_eq!(normalize_ui_address("not a URL"), None);
        assert!(known_address_bar_name("Address and search bar"));
        assert!(known_address_bar_name(
            "\u{5730}\u{5740}\u{548c}\u{641c}\u{7d22}\u{680f}"
        ));
        assert!(!known_address_bar_name("synthetic web form input"));
    }

    #[test]
    fn editor_launch_facts_only_use_existing_explicit_paths_for_single_window() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("main.rs");
        fs::write(&file, "fn main() {}\n").unwrap();
        let workspace_file = temp.path().join("demo.code-workspace");
        fs::write(&workspace_file, "{}").unwrap();
        let root_arg = root.to_string_lossy().into_owned();
        let file_arg = file.to_string_lossy().into_owned();
        let workspace_arg = workspace_file.to_string_lossy().into_owned();
        let args = vec![
            "--profile".to_owned(),
            "Work".to_owned(),
            "--new-window".to_owned(),
            root_arg.clone(),
            file_arg,
        ];
        let facts = parse_editor_launch_facts(&args, true);
        assert_eq!(facts.profile, EditorOsProfile::Named("Work".into()));
        assert!(facts
            .workspace_root
            .as_deref()
            .is_some_and(|path| path_eq(path, &root)));
        assert!(title_confirms_workspace(
            Some("main.rs - workspace - Visual Studio Code"),
            &root,
            false
        ));
        assert!(!title_confirms_workspace(
            Some("main.rs - other - Visual Studio Code"),
            &root,
            false
        ));

        assert_eq!(
            parse_editor_launch_facts(&args, false).profile,
            EditorOsProfile::Unknown
        );
        let custom = vec!["--user-data-dir".to_owned(), root_arg];
        assert_eq!(
            parse_editor_launch_facts(&custom, true).profile,
            EditorOsProfile::Unknown
        );
        let workspace = parse_editor_launch_facts(&[workspace_arg], true);
        assert!(workspace
            .workspace_file
            .as_deref()
            .is_some_and(|path| path_eq(path, &workspace_file)));
        assert!(title_confirms_workspace(
            Some("main.rs - demo (Workspace) - Visual Studio Code"),
            &workspace_file,
            true
        ));
    }
}
