//! The wifi table's two doors: what each lets through, and to whom.

mod common;

use axum::http::StatusCode;
use common::*;

#[tokio::test]
async fn the_wifi_door_takes_only_its_own_page_at_its_own_address() {
    let (_, state) = host_and_state();
    let wifi = wifi_of(&state);
    let (status, _) = wifi_call(&wifi, "GET", "/health", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    // A page that sends no Origin (a plain load) is fine too.
    let (status, _) = wifi_call(&wifi, "GET", "/health", &[("origin", "")], None).await;
    assert_eq!(status, StatusCode::OK);

    // Another site's page, or another name for this address, is turned away.
    let (status, _) = wifi_call(
        &wifi,
        "GET",
        "/health",
        &[("origin", "https://evil.example")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, said) = wifi_call(
        &wifi,
        "GET",
        "/health",
        &[
            ("host", "evil.example:4611"),
            ("origin", "http://evil.example:4611"),
        ],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::MISDIRECTED_REQUEST);
    assert_eq!(
        said["message"],
        "The table didn't accept this. Reload the page"
    );
}

#[tokio::test]
async fn the_wifi_door_shuts_when_the_wifi_is_off() {
    let (_, state) = host_and_state();
    let wifi = wifi_of(&state);
    state.lan.forget();
    let (status, _) = wifi_call(&wifi, "GET", "/health", &[], None).await;
    assert_eq!(status, StatusCode::MISDIRECTED_REQUEST);
}

#[tokio::test]
async fn website_keys_never_open_the_wifi_door() {
    let (app, state) = host_and_state();
    let wifi = wifi_of(&state);
    let t = table(&app).await;
    let path = format!("/tables/{}", t.id);
    let (status, _) = wifi_call(
        &wifi,
        "GET",
        &path,
        &[("authorization", &format!("Bearer {KEY}"))],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (_, seat) = join(&app, &t.invite, "Mira", "user-2").await;
    let (status, _) = wifi_call(&wifi, "GET", &path, &[("x-seat-token", &seat)], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn wifi_keys_never_open_the_tunnel_door() {
    let app = host();
    let t = table(&app).await;
    let path = format!("/api/tables/{}", t.id);
    for (header, value) in [
        ("authorization", "Bearer w.0123456789abcdef"),
        ("x-seat-token", "w.0123456789abcdef"),
    ] {
        let response = raw(&app, "GET", &path, &[(header, value)]).await;
        assert_eq!(response, StatusCode::UNAUTHORIZED, "{header}");
    }
    // The wifi's own routes aren't on the tunnel, but `pass` and `where`.
    assert_eq!(
        raw(&app, "GET", "/api/lan/hello", &[]).await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn the_hosts_own_business_stays_off_the_wifi() {
    let (app, state) = host_and_state();
    let wifi = wifi_of(&state);
    let t = table(&app).await;
    for (method, path) in [
        ("POST", "/tables".to_string()),
        ("DELETE", format!("/tables/{}", t.id)),
        ("POST", format!("/tables/{}/invite", t.id)),
        ("POST", format!("/tables/{}/library/open", t.id)),
        ("POST", format!("/join/{}", t.invite)),
        ("GET", format!("/join/{}", t.invite)),
        ("PUT", "/seat".to_string()),
        ("POST", "/lan/pass".to_string()),
        ("GET", "/lan/where".to_string()),
    ] {
        let (status, _) = wifi_call(&wifi, method, &path, &[], None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }
}

// A request with only the headers given, through the tunnel; its status.
async fn raw(app: &axum::Router, method: &str, path: &str, headers: &[(&str, &str)]) -> StatusCode {
    use tower::ServiceExt;
    let mut request = axum::http::Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    app.clone()
        .oneshot(request.body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}
