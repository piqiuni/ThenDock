use thendock_ui::{ThemePreference, UiServer, UiServerConfig, UiService};

fn launch_json(server: &UiServer) -> (String, String, String) {
    let launch = server.session_launch().expect("session launch");
    let endpoint = launch.endpoint().to_owned();
    let mut bytes = Vec::new();
    launch.write_stdin(&mut bytes).expect("serialize launch");
    let wire: serde_json::Value = serde_json::from_slice(&bytes).expect("launch JSON");
    (
        endpoint,
        wire["bearer_token"].as_str().expect("bearer").to_owned(),
        wire["csrf_token"].as_str().expect("csrf").to_owned(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn management_data_requires_ephemeral_session_host_origin_and_csrf() {
    let server = UiServer::bind(
        UiService::demo(),
        UiServerConfig {
            theme: ThemePreference::Dark,
            ..UiServerConfig::default()
        },
    )
    .await
    .expect("bind server");
    let (endpoint, bearer, csrf) = launch_json(&server);
    assert_eq!(bearer.len(), 64);
    assert_eq!(csrf.len(), 64);
    assert!(!endpoint.contains(&bearer));
    assert!(!endpoint.contains('?') && !endpoint.contains('#'));
    let join = tokio::spawn(server.run());
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");

    let shell = client
        .get(format!("{endpoint}/"))
        .send()
        .await
        .expect("shell");
    assert_eq!(shell.status(), reqwest::StatusCode::OK);
    let csp = shell
        .headers()
        .get("content-security-policy")
        .and_then(|value| value.to_str().ok())
        .expect("CSP");
    assert!(csp.contains("default-src 'self'"));
    assert!(csp.contains("frame-ancestors 'none'"));
    assert!(csp.contains("object-src 'none'"));
    assert_eq!(
        shell
            .headers()
            .get("x-content-type-options")
            .and_then(|value| value.to_str().ok()),
        Some("nosniff")
    );

    for path in [
        "/healthz",
        "/api/session",
        "/api/search",
        "/api/quick-search",
    ] {
        let denied = client
            .get(format!("{endpoint}{path}"))
            .send()
            .await
            .expect("unauthenticated request");
        assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED, "{path}");
        let body = denied.text().await.expect("denial body");
        assert!(!body.contains("obs-browser-review"));
        assert!(!body.contains("SYNTHETIC"));
        assert!(body.contains("session_required"));
    }

    let wrong_bearer = client
        .get(format!("{endpoint}/api/session"))
        .bearer_auth("0".repeat(64))
        .send()
        .await
        .expect("wrong bearer request");
    assert_eq!(wrong_bearer.status(), reqwest::StatusCode::UNAUTHORIZED);

    let wrong_host = client
        .get(format!("{endpoint}/api/session"))
        .header(reqwest::header::HOST, "attacker.example")
        .bearer_auth(&bearer)
        .send()
        .await
        .expect("wrong host request");
    assert_eq!(wrong_host.status(), reqwest::StatusCode::FORBIDDEN);

    let cross_site_get = client
        .get(format!("{endpoint}/api/session"))
        .header(reqwest::header::ORIGIN, "https://attacker.example")
        .bearer_auth(&bearer)
        .send()
        .await
        .expect("cross-site GET");
    assert_eq!(cross_site_get.status(), reqwest::StatusCode::FORBIDDEN);

    let authenticated = client
        .get(format!("{endpoint}/api/session"))
        .bearer_auth(&bearer)
        .send()
        .await
        .expect("authenticated session");
    assert_eq!(authenticated.status(), reqwest::StatusCode::OK);
    assert_eq!(
        authenticated
            .headers()
            .get("content-security-policy")
            .and_then(|value| value.to_str().ok()),
        Some(csp)
    );

    let no_origin = client
        .post(format!("{endpoint}/api/tray"))
        .bearer_auth(&bearer)
        .json(&serde_json::json!({"paused": true}))
        .send()
        .await
        .expect("missing origin");
    assert_eq!(no_origin.status(), reqwest::StatusCode::FORBIDDEN);

    let bad_origin = client
        .post(format!("{endpoint}/api/tray"))
        .bearer_auth(&bearer)
        .header(reqwest::header::ORIGIN, "https://attacker.example")
        .header("x-thendock-csrf", &csrf)
        .json(&serde_json::json!({"paused": true}))
        .send()
        .await
        .expect("bad origin");
    assert_eq!(bad_origin.status(), reqwest::StatusCode::FORBIDDEN);

    let no_csrf = client
        .post(format!("{endpoint}/api/tray"))
        .bearer_auth(&bearer)
        .header(reqwest::header::ORIGIN, &endpoint)
        .json(&serde_json::json!({"paused": true}))
        .send()
        .await
        .expect("missing csrf");
    assert_eq!(no_csrf.status(), reqwest::StatusCode::FORBIDDEN);

    let accepted = client
        .post(format!("{endpoint}/api/tray"))
        .bearer_auth(&bearer)
        .header(reqwest::header::ORIGIN, &endpoint)
        .header("x-thendock-csrf", &csrf)
        .json(&serde_json::json!({"paused": true}))
        .send()
        .await
        .expect("authorized mutation");
    assert_eq!(accepted.status(), reqwest::StatusCode::OK);
    let paused: serde_json::Value = accepted.json().await.expect("tray response");
    assert_eq!(paused["paused"], true);
    join.abort();
}
