#![forbid(unsafe_code)]

use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    platform::run_return::EventLoopExtRunReturn,
    window::{Theme as NativeTheme, WindowBuilder},
};
use thendock_ui::{ThemePreference, UiSessionLaunch};
use wry::{NewWindowResponse, Theme as WebViewTheme, WebContext, WebView, WebViewBuilder};

#[cfg(windows)]
use wry::WebViewExtWindows;

const WINDOW_TITLE: &str = "ThenDock · 时光坞";
const PROFILE_PREFIX: &str = "thendock-ui-session-";

enum UserEvent {
    SetTheme(ThemePreference),
    CloseWindow,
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

fn parse_ipc_message(message: &str) -> Option<UserEvent> {
    match message {
        "close-window" => Some(UserEvent::CloseWindow),
        "theme:system" => Some(UserEvent::SetTheme(ThemePreference::System)),
        "theme:light" => Some(UserEvent::SetTheme(ThemePreference::Light)),
        "theme:dark" => Some(UserEvent::SetTheme(ThemePreference::Dark)),
        _ => None,
    }
}

fn apply_theme(window: &tao::window::Window, webview: &WebView, preference: ThemePreference) {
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if handle_process_args(std::env::args_os().skip(1))? {
        println!("thendock-ui — reads one ThenDock UI session launch from stdin");
        return Ok(());
    }

    let launch = UiSessionLaunch::read_stdin(&mut io::stdin().lock())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UI session launch"))?;
    let endpoint = launch.endpoint().to_owned();
    let script = initialization_script(&launch)?;
    let profile = ProfileDirectory::create()?;
    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let exit_code = {
        let mut web_context = WebContext::new(Some(profile.path().to_path_buf()));
        let window = WindowBuilder::new()
            .with_title(WINDOW_TITLE)
            .with_inner_size(LogicalSize::new(1280.0_f64, 860.0_f64))
            .with_min_inner_size(LogicalSize::new(880.0_f64, 620.0_f64))
            .build(&event_loop)?;

        let navigation_endpoint = endpoint.clone();
        let webview = WebViewBuilder::new_with_web_context(&mut web_context)
            .with_url(format!("{endpoint}/"))
            .with_initialization_script(script)
            .with_devtools(false)
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_navigation_handler(move |url| navigation_allowed(&url, &navigation_endpoint))
            .with_ipc_handler(move |request| {
                if let Some(event) = parse_ipc_message(request.body()) {
                    let _ = proxy.send_event(event);
                }
            })
            .build(&window)?;

        event_loop.run_return(move |event, _, control_flow| {
            *control_flow = ControlFlow::Wait;
            match event {
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    ..
                }
                | Event::UserEvent(UserEvent::CloseWindow) => {
                    *control_flow = ControlFlow::Exit;
                }
                Event::UserEvent(UserEvent::SetTheme(theme)) => {
                    apply_theme(&window, &webview, theme);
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
            "http://127.0.0.1:45678/styles.css?v=1",
            endpoint
        ));
        assert!(navigation_allowed(
            "http://127.0.0.1:45678/#/timeline",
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
    fn native_bridge_messages_map_to_safe_theme_and_close_actions() {
        assert!(matches!(
            parse_ipc_message("close-window"),
            Some(UserEvent::CloseWindow)
        ));
        assert!(matches!(
            parse_ipc_message("theme:light"),
            Some(UserEvent::SetTheme(ThemePreference::Light))
        ));
        assert!(matches!(
            parse_ipc_message("theme:dark"),
            Some(UserEvent::SetTheme(ThemePreference::Dark))
        ));
        assert!(matches!(
            parse_ipc_message("theme:system"),
            Some(UserEvent::SetTheme(ThemePreference::System))
        ));
        assert!(parse_ipc_message("token:inside-message").is_none());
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
