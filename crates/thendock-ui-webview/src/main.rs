#![forbid(unsafe_code)]

use std::{
    ffi::OsString,
    fs, io,
    io::BufRead,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget},
    platform::run_return::EventLoopExtRunReturn,
    window::{Theme as NativeTheme, Window, WindowBuilder, WindowId},
};
use thendock_ui::{
    QuickSearchTarget, ThemePreference, UiPresentation, UiSessionLaunch, UiShellCommand,
};
use wry::{NewWindowResponse, Theme as WebViewTheme, WebContext, WebView, WebViewBuilder};

#[cfg(windows)]
use wry::WebViewExtWindows;

const WINDOW_TITLE: &str = "ThenDock · 时光坞";
const QUICK_SEARCH_TITLE: &str = "ThenDock 快捷搜索";
const PROFILE_PREFIX: &str = "thendock-ui-session-";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowRole {
    Main,
    QuickSearch,
}

enum UserEvent {
    SetTheme(ThemePreference),
    CloseWindow(WindowId),
    SelectTarget(QuickSearchTarget),
    CloseQuickSearch,
    Command(UiShellCommand),
}

enum IpcAction {
    SetTheme(ThemePreference),
    CloseWindow,
    CloseQuickSearch,
    SelectTarget(QuickSearchTarget),
}

struct ShellWindow {
    window: Window,
    webview: WebView,
}

struct ProfileDirectory {
    path: PathBuf,
}

impl ProfileDirectory {
    fn create() -> io::Result<Self> {
        let parent = std::env::temp_dir();
        for _ in 0..16 {
            let mut random = [0_u8; 16];
            getrandom::getrandom(&mut random)
                .map_err(|error| io::Error::other(error.to_string()))?;
            let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
            let path = parent.join(format!("{PROFILE_PREFIX}{}-{suffix}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate an isolated UI profile directory",
        ))
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn cleanup(mut self) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match fs::remove_dir_all(&self.path) {
                Ok(()) => {
                    self.path.clear();
                    return Ok(());
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    self.path.clear();
                    return Ok(());
                }
                Err(error) if Instant::now() >= deadline => return Err(error),
                Err(_) => std::thread::sleep(Duration::from_millis(25)),
            }
        }
    }
}

impl Drop for ProfileDirectory {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn handle_process_args(mut args: impl Iterator<Item = OsString>) -> Result<bool, &'static str> {
    match (args.next(), args.next()) {
        (None, None) => Ok(false),
        (Some(argument), None) if argument == "--help" || argument == "-h" => Ok(true),
        _ => Err(
            "thendock-ui accepts no launch arguments; the trusted parent must provide the session over stdin",
        ),
    }
}

fn initialization_script(launch: &UiSessionLaunch) -> Result<String, serde_json::Error> {
    let endpoint = serde_json::to_string(launch.endpoint())?;
    let bearer = serde_json::to_string(launch.bearer_token())?;
    let csrf = serde_json::to_string(launch.csrf_token())?;
    Ok(format!(
        "Object.defineProperty(window, '__THENDOCK_DESKTOP__', {{ value: Object.freeze({{ mode: 'webview' }}), writable: false, configurable: false }});\n\
         Object.defineProperty(window, '__THENDOCK_SESSION__', {{ value: Object.freeze({{ endpoint: {endpoint}, bearer_token: {bearer}, csrf_token: {csrf} }}), writable: false, configurable: false }});"
    ))
}

fn navigation_allowed(url: &str, endpoint: &str) -> bool {
    if url == "about:blank" || url == endpoint {
        return true;
    }
    url.strip_prefix(endpoint).is_some_and(|suffix| {
        suffix.starts_with('/') || suffix.starts_with('?') || suffix.starts_with('#')
    })
}

fn theme_message(message: &str) -> Option<ThemePreference> {
    match message {
        "theme:system" => Some(ThemePreference::System),
        "theme:light" => Some(ThemePreference::Light),
        "theme:dark" => Some(ThemePreference::Dark),
        _ => None,
    }
}

fn parse_ipc_message(message: &str, role: WindowRole) -> Option<IpcAction> {
    if let Some(theme) = theme_message(message) {
        return Some(IpcAction::SetTheme(theme));
    }
    match (role, message) {
        (WindowRole::Main, "close-window") => Some(IpcAction::CloseWindow),
        (WindowRole::QuickSearch, "close-quick-search") => Some(IpcAction::CloseQuickSearch),
        (WindowRole::QuickSearch, payload) if payload.starts_with('{') => {
            serde_json::from_str::<QuickSearchTarget>(payload)
                .ok()
                .filter(|target| target.validate().is_ok())
                .map(IpcAction::SelectTarget)
        }
        _ => None,
    }
}

fn apply_theme(window: &Window, webview: &WebView, preference: ThemePreference) {
    let (native, web) = match preference {
        ThemePreference::System => (None, WebViewTheme::Auto),
        ThemePreference::Light => (Some(NativeTheme::Light), WebViewTheme::Light),
        ThemePreference::Dark => (Some(NativeTheme::Dark), WebViewTheme::Dark),
    };
    window.set_theme(native);
    #[cfg(windows)]
    let _ = webview.set_theme(web);
    #[cfg(not(windows))]
    let _ = (webview, web);
}

fn create_shell_window(
    event_loop: &EventLoopWindowTarget<UserEvent>,
    web_context: &mut WebContext,
    launch: &UiSessionLaunch,
    script: &str,
    proxy: EventLoopProxy<UserEvent>,
    role: WindowRole,
    visible: bool,
) -> Result<ShellWindow, Box<dyn std::error::Error>> {
    let endpoint = launch.endpoint().to_owned();
    let mut builder = WindowBuilder::new().with_visible(visible);
    let url = match role {
        WindowRole::Main => {
            builder = builder
                .with_title(WINDOW_TITLE)
                .with_inner_size(LogicalSize::new(1280.0_f64, 860.0_f64))
                .with_min_inner_size(LogicalSize::new(880.0_f64, 620.0_f64));
            format!("{endpoint}/")
        }
        WindowRole::QuickSearch => {
            builder = builder
                .with_title(QUICK_SEARCH_TITLE)
                .with_inner_size(LogicalSize::new(680.0_f64, 460.0_f64))
                .with_resizable(false)
                .with_decorations(false)
                .with_always_on_top(true);
            format!("{endpoint}/quick-search.html")
        }
    };
    let window = builder.build(event_loop)?;
    let window_id = window.id();
    let navigation_endpoint = endpoint.clone();
    let ipc_proxy = proxy.clone();
    let webview = WebViewBuilder::new_with_web_context(web_context)
        .with_url(url)
        .with_initialization_script(script)
        .with_devtools(false)
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_navigation_handler(move |url| navigation_allowed(&url, &navigation_endpoint))
        .with_ipc_handler(move |request| {
            let action = parse_ipc_message(request.body(), role);
            if let Some(event) = action.map(|action| match action {
                IpcAction::SetTheme(theme) => UserEvent::SetTheme(theme),
                IpcAction::CloseWindow => UserEvent::CloseWindow(window_id),
                IpcAction::CloseQuickSearch => UserEvent::CloseQuickSearch,
                IpcAction::SelectTarget(target) => UserEvent::SelectTarget(target),
            }) {
                let _ = ipc_proxy.send_event(event);
            }
        })
        .build(&window)?;
    Ok(ShellWindow { window, webview })
}

fn show_main_window(
    main: &ShellWindow,
    target: Option<QuickSearchTarget>,
) -> Result<(), serde_json::Error> {
    main.window.set_visible(true);
    main.window.set_focus();
    if let Some(target) = target {
        let detail = serde_json::to_string(&target)?;
        let script = format!(
            "window.__THENDOCK_PENDING_TARGET__ = {detail};\n\
             window.dispatchEvent(new CustomEvent('thendock:navigate', {{ detail: {detail} }}));"
        );
        let _ = main.webview.evaluate_script(&script);
    }
    Ok(())
}

fn start_command_reader(proxy: EventLoopProxy<UserEvent>) -> io::Result<()> {
    std::thread::Builder::new()
        .name("thendock-ui-commands".to_owned())
        .spawn(move || {
            let stdin = io::stdin();
            let mut reader = stdin.lock();
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() || trimmed.len() > 16 * 1024 {
                            continue;
                        }
                        if let Ok(command) = serde_json::from_str::<UiShellCommand>(trimmed) {
                            if proxy.send_event(UserEvent::Command(command)).is_err() {
                                return;
                            }
                        }
                    }
                }
            }
        })
        .map(|_| ())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if handle_process_args(std::env::args_os().skip(1))? {
        println!("thendock-ui — reads one ThenDock UI session launch from stdin");
        return Ok(());
    }

    let launch = UiSessionLaunch::read_stdin(&mut io::stdin().lock())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UI session launch"))?;
    let initial_presentation = launch.presentation();
    let script = initialization_script(&launch)?;
    let profile = ProfileDirectory::create()?;
    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    start_command_reader(proxy.clone())?;

    let exit_code = {
        let mut web_context = WebContext::new(Some(profile.path().to_path_buf()));
        let main = create_shell_window(
            &event_loop,
            &mut web_context,
            &launch,
            &script,
            proxy.clone(),
            WindowRole::Main,
            initial_presentation == UiPresentation::Main,
        )?;
        let mut overlay = if initial_presentation == UiPresentation::QuickSearch {
            Some(create_shell_window(
                &event_loop,
                &mut web_context,
                &launch,
                &script,
                proxy.clone(),
                WindowRole::QuickSearch,
                true,
            )?)
        } else {
            None
        };
        let mut theme = ThemePreference::System;

        event_loop.run_return(move |event, event_loop, control_flow| {
            *control_flow = ControlFlow::Wait;
            let quick_window_id = overlay.as_ref().map(|entry| entry.window.id());
            match event {
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    window_id,
                    ..
                }
                | Event::UserEvent(UserEvent::CloseWindow(window_id)) => {
                    if window_id == main.window.id() {
                        *control_flow = ControlFlow::Exit;
                    } else if Some(window_id) == quick_window_id {
                        overlay.take();
                        if !main.window.is_visible() {
                            *control_flow = ControlFlow::Exit;
                        }
                    }
                }
                Event::UserEvent(UserEvent::SetTheme(next)) => {
                    theme = next;
                    apply_theme(&main.window, &main.webview, next);
                    if let Some(entry) = overlay.as_ref() {
                        apply_theme(&entry.window, &entry.webview, next);
                    }
                }
                Event::UserEvent(UserEvent::Command(
                    UiShellCommand::OpenQuickSearch | UiShellCommand::FocusQuickSearch,
                )) => {
                    if let Some(entry) = overlay.as_ref() {
                        entry.window.set_always_on_top(true);
                        entry.window.set_focus();
                    } else {
                        match create_shell_window(
                            event_loop,
                            &mut web_context,
                            &launch,
                            &script,
                            proxy.clone(),
                            WindowRole::QuickSearch,
                            true,
                        ) {
                            Ok(entry) => {
                                apply_theme(&entry.window, &entry.webview, theme);
                                entry.window.set_focus();
                                overlay = Some(entry);
                            }
                            Err(_) => {
                                if !main.window.is_visible() {
                                    *control_flow = ControlFlow::Exit;
                                }
                            }
                        }
                    }
                }
                Event::UserEvent(UserEvent::SelectTarget(target))
                | Event::UserEvent(UserEvent::Command(UiShellCommand::ShowMain {
                    target: Some(target),
                })) => {
                    overlay.take();
                    let _ = show_main_window(&main, Some(target));
                }
                Event::UserEvent(UserEvent::Command(UiShellCommand::ShowMain { target: None })) => {
                    overlay.take();
                    let _ = show_main_window(&main, None);
                }
                Event::UserEvent(UserEvent::CloseQuickSearch)
                | Event::UserEvent(UserEvent::Command(UiShellCommand::CloseQuickSearch)) => {
                    overlay.take();
                    if !main.window.is_visible() {
                        *control_flow = ControlFlow::Exit;
                    }
                }
                _ => {}
            }
        })
    };

    let cleanup_result = profile.cleanup();
    if exit_code != 0 {
        return Err(format!("UI event loop exited with {exit_code}").into());
    }
    cleanup_result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use thendock_ui::UiSessionSecret;

    fn launch() -> UiSessionLaunch {
        let secret = UiSessionSecret::generate().expect("synthetic UI session");
        UiSessionLaunch::new("http://127.0.0.1:45678".to_owned(), secret)
    }

    #[test]
    fn launch_arguments_are_rejected_before_reading_stdin() {
        assert!(handle_process_args(std::iter::empty()).is_ok_and(|value| !value));
        assert!(
            handle_process_args([OsString::from("--help")].into_iter()).is_ok_and(|value| value)
        );
        assert!(handle_process_args([OsString::from("--session-stdin")].into_iter()).is_err());
        assert!(handle_process_args(
            [OsString::from("--token"), OsString::from("secret")].into_iter()
        )
        .is_err());
    }

    #[test]
    fn initialization_script_is_json_escaped_and_carries_only_session_fields() {
        let launch = launch();
        let bearer = launch.bearer_token().to_owned();
        let csrf = launch.csrf_token().to_owned();
        let script = initialization_script(&launch).expect("initialization script");
        assert!(script.contains("Object.defineProperty(window, '__THENDOCK_SESSION__'"));
        assert!(script.contains("writable: false"));
        assert!(script.contains("configurable: false"));
        assert!(script.contains(&format!("bearer_token: \"{bearer}\"")));
        assert!(script.contains(&format!("csrf_token: \"{csrf}\"")));
        assert!(!script.contains("</script"));
        assert!(!script.contains("fetch("));
    }

    #[test]
    fn navigation_is_limited_to_the_exact_session_origin() {
        let endpoint = "http://127.0.0.1:45678";
        assert!(navigation_allowed("http://127.0.0.1:45678/", endpoint));
        assert!(navigation_allowed(
            "http://127.0.0.1:45678/quick-search.html",
            endpoint
        ));
        assert!(navigation_allowed("about:blank", endpoint));
        assert!(!navigation_allowed(
            "http://127.0.0.1:45678.evil/",
            endpoint
        ));
        assert!(!navigation_allowed("http://127.0.0.1:45679/", endpoint));
        assert!(!navigation_allowed("https://example.invalid/", endpoint));
    }

    #[test]
    fn native_bridge_messages_map_to_safe_theme_close_and_selection_actions() {
        assert!(matches!(
            parse_ipc_message("close-window", WindowRole::Main),
            Some(IpcAction::CloseWindow)
        ));
        assert!(matches!(
            parse_ipc_message("theme:light", WindowRole::Main),
            Some(IpcAction::SetTheme(ThemePreference::Light))
        ));
        assert!(matches!(
            parse_ipc_message("close-quick-search", WindowRole::QuickSearch),
            Some(IpcAction::CloseQuickSearch)
        ));
        assert!(matches!(
            parse_ipc_message(
                r#"{"kind":"observation","observation_id":"obs-7"}"#,
                WindowRole::QuickSearch,
            ),
            Some(IpcAction::SelectTarget(QuickSearchTarget::Observation { observation_id }))
                if observation_id == "obs-7"
        ));
        assert!(parse_ipc_message(
            r#"{"kind":"observation","observation_id":"bad\nidentifier"}"#,
            WindowRole::QuickSearch,
        )
        .is_none());
        assert!(parse_ipc_message("token:inside-message", WindowRole::Main).is_none());
    }

    #[test]
    fn isolated_profile_directories_are_unique_and_removed_after_cleanup() {
        let first = ProfileDirectory::create().expect("first profile");
        let second = ProfileDirectory::create().expect("second profile");
        assert_ne!(first.path(), second.path());
        let first_path = first.path().to_path_buf();
        let second_path = second.path().to_path_buf();
        first.cleanup().expect("cleanup first profile");
        second.cleanup().expect("cleanup second profile");
        assert!(!first_path.exists());
        assert!(!second_path.exists());
    }
}
