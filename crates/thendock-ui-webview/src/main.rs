#![forbid(unsafe_code)]

use std::{fs, path::PathBuf};

use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoop},
    window::WindowBuilder,
};
use wry::{NewWindowResponse, WebContext, WebViewBuilder};

const PROBE_HTML: &str = r#"<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8">
  <meta http-equiv="Content-Security-Policy"
        content="default-src 'none'; style-src 'unsafe-inline'; img-src data:">
  <meta name="viewport" content="width=device-width,initial-scale=1">
  <title>ThenDock WebView2 fallback</title>
  <style>
    :root { color-scheme: light dark; font-family: "Microsoft YaHei UI", sans-serif; }
    body { margin: 0; padding: 32px; background: #f4f6f8; color: #14213d; }
    main { max-width: 760px; border: 1px solid #c9d1dc; border-radius: 8px; padding: 24px; background: #fff; }
    h1 { margin-top: 0; font-size: 26px; }
    p { line-height: 1.65; }
    code { color: #0f766e; }
  </style>
</head>
<body>
  <main>
    <h1>ThenDock 独立桌面壳回退原型</h1>
    <p>此窗口由 <code>wry</code> / WebView2 承载，不加载任何外部网页或脚本。</p>
    <p>合成验证目标：中文排版、独立窗口、关闭即退出，以及后续受控会话接入。</p>
  </main>
</body>
</html>"#;

fn data_directory() -> PathBuf {
    let mut args = std::env::args().skip(1);
    while let Some(argument) = args.next() {
        if argument == "--data-dir" {
            if let Some(path) = args.next() {
                return PathBuf::from(path);
            }
        }
        if matches!(argument.as_str(), "--help" | "-h") {
            println!("thendock-ui-webview --data-dir PATH");
            std::process::exit(0);
        }
    }
    std::env::temp_dir().join("thendock-ui-webview-probe")
}

fn main() -> wry::Result<()> {
    let data_directory = data_directory();
    fs::create_dir_all(&data_directory).map_err(wry::Error::Io)?;

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("ThenDock WebView2 Fallback Gate")
        .with_inner_size(LogicalSize::new(900.0_f64, 600.0_f64))
        .build(&event_loop)
        .expect("the isolated fallback window must be created");

    let mut web_context = WebContext::new(Some(data_directory));
    let _webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_html(PROBE_HTML)
        .with_devtools(false)
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .build(&window)?;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        if matches!(
            event,
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            }
        ) {
            *control_flow = ControlFlow::Exit;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_probe_has_restrictive_content_security_policy() {
        assert!(PROBE_HTML.contains("default-src 'none'"));
        assert!(PROBE_HTML.contains("img-src data:"));
        assert!(!PROBE_HTML.contains("<script"));
        assert!(!PROBE_HTML.contains("https://"));
        assert!(!PROBE_HTML.contains("http://"));
    }
}
