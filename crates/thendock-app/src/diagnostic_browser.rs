use std::fs;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use thendock_core::{CoreError, CoreResult};
use thendock_ui::UiSessionLaunch;

use crate::ui_host::{focus_process_window, UiChildHandle, UiChildLauncher};

const DEVTOOLS_READY_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) struct DiagnosticBrowserLauncher;

pub(crate) struct DiagnosticBrowser {
    child: Child,
    profile: PathBuf,
    _websocket: RawWebSocket,
}

impl UiChildLauncher for DiagnosticBrowserLauncher {
    fn launch(&self, session: &UiSessionLaunch) -> CoreResult<Box<dyn UiChildHandle>> {
        Ok(Box::new(DiagnosticBrowser::launch(session, false)?))
    }
}

impl UiChildHandle for DiagnosticBrowser {
    fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn focus(&mut self) -> CoreResult<()> {
        focus_process_window(self.child.id())
    }

    fn terminate(&mut self) {
        terminate_browser(&mut self.child);
    }
}

impl DiagnosticBrowser {
    pub(crate) fn launch(session: &UiSessionLaunch, headless: bool) -> CoreResult<Self> {
        let launch = decode_launch(session)?;
        let browser = default_chromium_executable()
            .ok_or_else(|| CoreError::Unavailable("diagnostic_browser_unavailable".into()))?;
        Self::launch_with_executable(&launch, &browser, headless)
    }

    fn launch_with_executable(
        launch: &PageLaunch,
        browser: &Path,
        headless: bool,
    ) -> CoreResult<Self> {
        let profile = create_profile_directory()?;
        let mut child = browser_command(browser, &profile, headless)
            .spawn()
            .map_err(|_| CoreError::Unavailable("diagnostic_browser_launch_failed".into()))?;
        let websocket = match configure_page(&profile, launch) {
            Ok(websocket) => websocket,
            Err(error) => {
                terminate_browser(&mut child);
                let _ = fs::remove_dir_all(&profile);
                return Err(error);
            }
        };
        Ok(Self {
            child,
            profile,
            _websocket: websocket,
        })
    }

    pub(crate) fn terminate(&mut self) {
        terminate_browser(&mut self.child);
    }

    pub(crate) async fn wait_for_exit(&mut self) {
        loop {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

impl Drop for DiagnosticBrowser {
    fn drop(&mut self) {
        self.terminate();
        let _ = fs::remove_dir_all(&self.profile);
    }
}

fn terminate_browser(child: &mut Child) {
    if matches!(child.try_wait(), Ok(None)) {
        let _ = child.kill();
    }
    let _ = child.wait();
}

struct PageLaunch {
    endpoint: String,
    bearer_token: String,
    csrf_token: String,
}

fn decode_launch(session: &UiSessionLaunch) -> CoreResult<PageLaunch> {
    let mut wire = Vec::new();
    session
        .write_stdin(&mut wire)
        .map_err(|_| CoreError::Unavailable("diagnostic_session_invalid".into()))?;
    let value: serde_json::Value = serde_json::from_slice(&wire)
        .map_err(|_| CoreError::Unavailable("diagnostic_session_invalid".into()))?;
    let endpoint = value["endpoint"]
        .as_str()
        .filter(|value| value.starts_with("http://127.0.0.1:"))
        .ok_or_else(|| CoreError::Unavailable("diagnostic_endpoint_invalid".into()))?
        .to_owned();
    let bearer_token = value["bearer_token"]
        .as_str()
        .filter(|value| value.len() == 64)
        .ok_or_else(|| CoreError::Unavailable("diagnostic_session_invalid".into()))?
        .to_owned();
    let csrf_token = value["csrf_token"]
        .as_str()
        .filter(|value| value.len() == 64)
        .ok_or_else(|| CoreError::Unavailable("diagnostic_session_invalid".into()))?
        .to_owned();
    Ok(PageLaunch {
        endpoint,
        bearer_token,
        csrf_token,
    })
}

fn browser_command(browser: &Path, profile: &Path, headless: bool) -> Command {
    let mut command = Command::new(browser);
    command
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("--remote-debugging-port=0")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--disable-background-mode")
        .arg("--disable-extensions")
        .arg("--new-window");
    if headless {
        command.arg("--headless=new");
    }
    command
        .arg("about:blank")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn configure_page(profile: &Path, launch: &PageLaunch) -> CoreResult<RawWebSocket> {
    let (port, browser_path) = wait_for_devtools(profile)?;
    let websocket_url = format!("ws://127.0.0.1:{port}{browser_path}");
    let mut websocket = RawWebSocket::connect(&websocket_url)?;
    let created = websocket.command(
        "Target.createTarget",
        serde_json::json!({"url": "about:blank"}),
    )?;
    let target_id = created["targetId"]
        .as_str()
        .ok_or_else(|| CoreError::Unavailable("diagnostic_browser_cdp_failed".into()))?;
    let attached = websocket.command(
        "Target.attachToTarget",
        serde_json::json!({"targetId": target_id, "flatten": true}),
    )?;
    let session_id = attached["sessionId"]
        .as_str()
        .ok_or_else(|| CoreError::Unavailable("diagnostic_browser_cdp_failed".into()))?;
    websocket.command_with_session("Network.enable", serde_json::json!({}), session_id)?;
    websocket.command_with_session(
        "Network.setExtraHTTPHeaders",
        serde_json::json!({
            "headers": {
                "Authorization": format!("Bearer {}", launch.bearer_token),
                "x-thendock-csrf": launch.csrf_token,
                "Origin": launch.endpoint
            }
        }),
        session_id,
    )?;
    websocket.command_with_session("Page.enable", serde_json::json!({}), session_id)?;
    websocket.command_with_session(
        "Page.navigate",
        serde_json::json!({"url": format!("{}/", launch.endpoint)}),
        session_id,
    )?;
    Ok(websocket)
}

fn wait_for_devtools(profile: &Path) -> CoreResult<(u16, String)> {
    let active_port = profile.join("DevToolsActivePort");
    let deadline = Instant::now() + DEVTOOLS_READY_TIMEOUT;
    loop {
        if let Ok(contents) = fs::read_to_string(&active_port) {
            let mut lines = contents.lines();
            let port = lines.next().and_then(|value| value.parse::<u16>().ok());
            let path = lines
                .next()
                .filter(|value| value.starts_with("/devtools/browser/"));
            if let (Some(port), Some(path)) = (port, path) {
                return Ok((port, path.to_owned()));
            }
        }
        if Instant::now() >= deadline {
            return Err(CoreError::Unavailable(
                "diagnostic_browser_devtools_timeout".into(),
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn create_profile_directory() -> CoreResult<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let profile = std::env::temp_dir().join(format!(
        "thendock-diagnostic-browser-{}-{nanos}-{sequence}",
        std::process::id()
    ));
    fs::create_dir(&profile)
        .map_err(|_| CoreError::Unavailable("diagnostic_browser_profile_failed".into()))?;
    Ok(profile)
}

#[cfg(windows)]
fn default_chromium_executable() -> Option<PathBuf> {
    let preference = registered_http_browser().unwrap_or_default();
    let candidates = if preference.to_ascii_lowercase().contains("chrome") {
        vec![browser_candidates("Google", "Chrome")]
    } else if preference.to_ascii_lowercase().contains("edge") || preference.is_empty() {
        vec![browser_candidates("Microsoft", "Edge")]
    } else {
        Vec::new()
    };
    candidates
        .into_iter()
        .flatten()
        .find(|candidate| candidate.is_file())
}

#[cfg(not(windows))]
fn default_chromium_executable() -> Option<PathBuf> {
    None
}

#[cfg(windows)]
fn registered_http_browser() -> Option<String> {
    let output = Command::new("reg.exe")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\Shell\Associations\UrlAssociations\http\UserChoice",
            "/v",
            "ProgId",
        ])
        .output()
        .ok()?;
    let text = if output.stdout.len() % 2 == 0
        && output
            .stdout
            .iter()
            .skip(1)
            .step_by(2)
            .any(|byte| *byte == 0)
    {
        let units: Vec<u16> = output
            .stdout
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    text.lines()
        .find(|line| line.contains("REG_SZ"))
        .and_then(|line| line.split_whitespace().last())
        .map(str::to_owned)
}

#[cfg(windows)]
fn browser_candidates(vendor: &str, product: &str) -> Vec<PathBuf> {
    let executable = if product.eq_ignore_ascii_case("edge") {
        "msedge.exe"
    } else {
        "chrome.exe"
    };
    let mut roots = Vec::new();
    if let Some(value) = std::env::var_os("ProgramFiles") {
        roots.push(PathBuf::from(value));
    }
    if let Some(value) = std::env::var_os("ProgramFiles(x86)") {
        roots.push(PathBuf::from(value));
    }
    if let Some(value) = std::env::var_os("LocalAppData") {
        roots.push(PathBuf::from(value));
    }
    roots
        .into_iter()
        .map(|root| {
            root.join(vendor)
                .join(product)
                .join("Application")
                .join(executable)
        })
        .collect()
}

struct RawWebSocket {
    stream: TcpStream,
}

impl RawWebSocket {
    fn connect(url: &str) -> CoreResult<Self> {
        let rest = url
            .strip_prefix("ws://")
            .ok_or_else(|| CoreError::Unavailable("diagnostic_browser_cdp_failed".into()))?;
        let (authority, path) = rest
            .split_once('/')
            .ok_or_else(|| CoreError::Unavailable("diagnostic_browser_cdp_failed".into()))?;
        let mut stream = TcpStream::connect(authority)
            .map_err(|_| CoreError::Unavailable("diagnostic_browser_cdp_failed".into()))?;
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|_| CoreError::Unavailable("diagnostic_browser_cdp_failed".into()))?;
        let request = format!(
            "GET /{path} HTTP/1.1\r\nHost: {authority}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        use std::io::{Read, Write};
        stream
            .write_all(request.as_bytes())
            .map_err(|_| CoreError::Unavailable("diagnostic_browser_cdp_failed".into()))?;
        let mut response = Vec::new();
        let mut byte = [0_u8; 1];
        while !response.ends_with(b"\r\n\r\n") {
            stream
                .read_exact(&mut byte)
                .map_err(|_| CoreError::Unavailable("diagnostic_browser_cdp_failed".into()))?;
            response.push(byte[0]);
            if response.len() > 16 * 1024 {
                return Err(CoreError::Unavailable(
                    "diagnostic_browser_cdp_failed".into(),
                ));
            }
        }
        if !response.starts_with(b"HTTP/1.1 101") {
            return Err(CoreError::Unavailable(
                "diagnostic_browser_cdp_failed".into(),
            ));
        }
        Ok(Self { stream })
    }

    fn command(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> CoreResult<serde_json::Value> {
        self.command_with_session(method, params, "")
    }

    fn command_with_session(
        &mut self,
        method: &str,
        params: serde_json::Value,
        session_id: &str,
    ) -> CoreResult<serde_json::Value> {
        let id = self.next_id();
        let mut message = serde_json::json!({"id": id, "method": method, "params": params});
        if !session_id.is_empty() {
            message["sessionId"] = serde_json::Value::String(session_id.to_owned());
        }
        self.send_text(&message.to_string())?;
        loop {
            let reply: serde_json::Value = serde_json::from_str(&self.read_text()?)
                .map_err(|_| CoreError::Unavailable("diagnostic_browser_cdp_failed".into()))?;
            if reply["id"].as_u64() != Some(id) {
                continue;
            }
            if reply.get("error").is_some() {
                return Err(CoreError::Unavailable(
                    "diagnostic_browser_cdp_failed".into(),
                ));
            }
            return reply
                .get("result")
                .cloned()
                .ok_or_else(|| CoreError::Unavailable("diagnostic_browser_cdp_failed".into()));
        }
    }

    fn next_id(&mut self) -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(1);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    fn send_text(&mut self, text: &str) -> CoreResult<()> {
        use std::io::Write;

        let payload = text.as_bytes();
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x81);
        match payload.len() {
            0..=125 => frame.push(0x80 | payload.len() as u8),
            126..=65_535 => {
                frame.push(0x80 | 126);
                frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
            }
            _ => {
                frame.push(0x80 | 127);
                frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
            }
        }
        let mask = [0x46, 0x7a, 0x21, 0x1d];
        frame.extend_from_slice(&mask);
        frame.extend(
            payload
                .iter()
                .enumerate()
                .map(|(index, byte)| byte ^ mask[index % 4]),
        );
        self.stream
            .write_all(&frame)
            .map_err(|_| CoreError::Unavailable("diagnostic_browser_cdp_failed".into()))
    }

    fn read_text(&mut self) -> CoreResult<String> {
        use std::io::Read;

        loop {
            let mut header = [0_u8; 2];
            self.stream
                .read_exact(&mut header)
                .map_err(|_| CoreError::Unavailable("diagnostic_browser_cdp_failed".into()))?;
            let opcode = header[0] & 0x0f;
            let masked = header[1] & 0x80 != 0;
            let length = match header[1] & 0x7f {
                126 => {
                    let mut bytes = [0_u8; 2];
                    self.stream.read_exact(&mut bytes).map_err(|_| {
                        CoreError::Unavailable("diagnostic_browser_cdp_failed".into())
                    })?;
                    usize::from(u16::from_be_bytes(bytes))
                }
                127 => {
                    let mut bytes = [0_u8; 8];
                    self.stream.read_exact(&mut bytes).map_err(|_| {
                        CoreError::Unavailable("diagnostic_browser_cdp_failed".into())
                    })?;
                    usize::try_from(u64::from_be_bytes(bytes)).map_err(|_| {
                        CoreError::Unavailable("diagnostic_browser_cdp_failed".into())
                    })?
                }
                value => usize::from(value),
            };
            if length > 8 * 1024 * 1024 {
                return Err(CoreError::Unavailable(
                    "diagnostic_browser_cdp_failed".into(),
                ));
            }
            let mask = if masked {
                let mut mask = [0_u8; 4];
                self.stream
                    .read_exact(&mut mask)
                    .map_err(|_| CoreError::Unavailable("diagnostic_browser_cdp_failed".into()))?;
                Some(mask)
            } else {
                None
            };
            let mut payload = vec![0_u8; length];
            self.stream
                .read_exact(&mut payload)
                .map_err(|_| CoreError::Unavailable("diagnostic_browser_cdp_failed".into()))?;
            if let Some(mask) = mask {
                for (index, byte) in payload.iter_mut().enumerate() {
                    *byte ^= mask[index % 4];
                }
            }
            match opcode {
                0x1 => {
                    return String::from_utf8(payload).map_err(|_| {
                        CoreError::Unavailable("diagnostic_browser_cdp_failed".into())
                    });
                }
                0x8 => {
                    return Err(CoreError::Unavailable(
                        "diagnostic_browser_cdp_closed".into(),
                    ));
                }
                0x9 => self.send_control(0xa, &payload)?,
                _ => {}
            }
        }
    }

    fn send_control(&mut self, opcode: u8, payload: &[u8]) -> CoreResult<()> {
        use std::io::Write;

        let mut frame = Vec::with_capacity(payload.len() + 6);
        frame.push(0x80 | opcode);
        frame.push(0x80 | payload.len() as u8);
        let mask = [0x11, 0x22, 0x33, 0x44];
        frame.extend_from_slice(&mask);
        frame.extend(
            payload
                .iter()
                .enumerate()
                .map(|(index, byte)| byte ^ mask[index % 4]),
        );
        self.stream
            .write_all(&frame)
            .map_err(|_| CoreError::Unavailable("diagnostic_browser_cdp_failed".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_argv_never_contains_session_credentials() {
        let command = browser_command(
            Path::new("synthetic-chromium.exe"),
            Path::new("synthetic-profile"),
            true,
        );
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().all(|arg| !arg.contains("Bearer")));
        assert!(args.iter().all(|arg| !arg.contains("csrf")));
        assert!(args
            .iter()
            .all(|arg| arg.len() < 80 || !arg.contains("token")));
        assert_eq!(args.last().map(String::as_str), Some("about:blank"));
    }

    #[cfg(windows)]
    #[test]
    fn default_http_handler_resolves_to_its_isolated_chromium_executable() {
        let Some(preference) = registered_http_browser() else {
            return;
        };
        let normalized = preference.to_ascii_lowercase();
        if normalized.contains("edge") || normalized.contains("chrome") {
            let edge = browser_candidates("Microsoft", "Edge");
            let chrome = browser_candidates("Google", "Chrome");
            assert!(
                default_chromium_executable().is_some(),
                "registered default Chromium handler {preference:?} should resolve to an executable; edge={edge:?}, chrome={chrome:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn real_browser_page_sends_injected_bearer_csrf_and_origin_without_url_credentials() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").expect("probe listener");
        listener.set_nonblocking(true).expect("nonblocking probe");
        let endpoint = format!("http://{}", listener.local_addr().expect("probe address"));
        let secret = thendock_ui::UiSessionSecret::generate().expect("session secret");
        let mut wire = Vec::new();
        secret.write_stdin(&mut wire).expect("session wire");
        let wire_value: serde_json::Value =
            serde_json::from_slice(&wire).expect("session wire JSON");
        let bearer = wire_value["bearer_token"]
            .as_str()
            .expect("bearer")
            .to_owned();
        let csrf = wire_value["csrf_token"].as_str().expect("csrf").to_owned();
        let accepted = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let accepted_thread = accepted.clone();
        let stop_thread = stop.clone();
        let expected_endpoint = endpoint.clone();
        let expected_bearer = bearer.clone();
        let expected_csrf = csrf.clone();
        let server = thread::spawn(move || {
            while !stop_thread.load(Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut request = Vec::new();
                let mut chunk = [0_u8; 2048];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let Ok(read) = stream.read(&mut chunk) else {
                        break;
                    };
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..read]);
                    if request.len() > 64 * 1024 {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&request);
                if text.starts_with("POST /api/session HTTP/1.1") {
                    let valid = header(&text, "authorization")
                        .is_some_and(|value| value == format!("Bearer {expected_bearer}"))
                        && header(&text, "x-thendock-csrf")
                            .is_some_and(|value| value == expected_csrf)
                        && header(&text, "origin").is_some_and(|value| value == expected_endpoint);
                    accepted_thread.store(valid, Ordering::SeqCst);
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    );
                } else {
                    let body = br#"<!doctype html><title>pending</title><script>
fetch('/api/session',{method:'POST',headers:{'content-type':'text/plain'},body:'probe'})
.then(async response=>{document.title=response.ok&&await response.text()==='ok'?'PASS':'FAIL'})
.catch(()=>{document.title='FAIL'})</script>"#;
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.write_all(body);
                }
            }
        });

        let launch = UiSessionLaunch::new(endpoint.clone(), secret);
        let browser_executable = default_chromium_executable()
            .or_else(|| {
                browser_candidates("Microsoft", "Edge")
                    .into_iter()
                    .chain(browser_candidates("Google", "Chrome"))
                    .find(|candidate| candidate.is_file())
            })
            .expect("installed Chromium diagnostic browser");
        let page_launch = decode_launch(&launch).expect("decode launch");
        let mut browser = None;
        let mut observed = false;
        let mut launch_error = None;
        for attempt in 0..2 {
            match DiagnosticBrowser::launch_with_executable(&page_launch, &browser_executable, true)
            {
                Ok(candidate) => browser = Some(candidate),
                Err(error) => {
                    launch_error = Some(error.to_string());
                    continue;
                }
            }
            let deadline = Instant::now() + Duration::from_secs(15);
            while !accepted.load(Ordering::SeqCst) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(50));
            }
            if accepted.load(Ordering::SeqCst) {
                observed = true;
                break;
            }
            drop(browser.take());
            if attempt == 1 {
                break;
            }
        }
        drop(browser.take());
        stop.store(true, Ordering::SeqCst);
        server.join().expect("probe server");
        assert!(
            observed,
            "real browser page request did not carry session headers{}",
            launch_error
                .as_deref()
                .map(|error| format!("; launch error: {error}"))
                .unwrap_or_default()
        );

        fn header<'a>(request: &'a str, name: &str) -> Option<&'a str> {
            request
                .lines()
                .skip(1)
                .take_while(|line| !line.is_empty())
                .find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case(name).then(|| value.trim())
                })
        }
    }
}
