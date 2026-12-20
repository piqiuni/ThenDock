use std::net::SocketAddr;

use thendock_ui::{ThemePreference, UiServer, UiServerConfig, UiService};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bind = std::env::var("THENDOCK_UI_BIND")
        .unwrap_or_else(|_| "127.0.0.1:0".to_owned())
        .parse::<SocketAddr>()?;
    let theme = match std::env::var("THENDOCK_THEME").as_deref() {
        Ok("light") => ThemePreference::Light,
        Ok("dark") => ThemePreference::Dark,
        _ => ThemePreference::System,
    };
    let service = UiService::demo().with_theme(theme);
    let server = UiServer::bind(service, UiServerConfig { bind, theme }).await?;
    println!(
        "ThenDock UI (synthetic demo): http://{}",
        server.local_addr()?
    );
    server
        .run_with_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
