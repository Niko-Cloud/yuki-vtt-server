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

mod pack {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use sha2::{Digest, Sha256};
    use std::path::Path;
    use tower::ServiceExt;
    use yuki_vtt_server::pack::{self, LAN_API, Manifest, PackFile};

    const PAGE: &str = "<!doctype html><html><head><title>Yuki</title></head><body><div id=root></div></body></html>";

    // A page load through the wifi door; its status, headers and body.
    async fn load(
        wifi: &Router,
        path: &str,
        encoding: Option<&str>,
    ) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let mut request = Request::builder().uri(path).header("host", WIFI);
        if let Some(encoding) = encoding {
            request = request.header("accept-encoding", encoding);
        }
        let response = wifi
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes().to_vec();
        (parts.status, parts.headers, bytes)
    }

    #[tokio::test]
    async fn serves_the_app_with_the_wifi_mark_on_its_page() {
        let (_, state) = host_and_state();
        let wifi = wifi_of(&state);
        let (status, _, body) = load(&wifi, "/", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            String::from_utf8_lossy(&body).contains("Almost ready"),
            "no pack yet"
        );

        let dir = tempfile::tempdir().unwrap().keep();
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("index.html"), PAGE).unwrap();
        std::fs::write(dir.join("assets/app-1a2b.js"), "x".repeat(5000)).unwrap();
        std::fs::write(dir.join("assets/app-1a2b.js.br"), b"pretend-brotli").unwrap();
        state.lan.set_pack_dir(Some(dir));

        for path in ["/", "/index.html", "/lan/party-1", "/table/party-1/map"] {
            let (status, headers, body) = load(&wifi, path, None).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_eq!(headers["cache-control"], "no-cache", "{path}");
            let page = String::from_utf8(body).unwrap();
            assert!(
                page.contains(r#"<meta name="yuki-lan" content="1">"#),
                "{path}"
            );
        }
        let (status, headers, body) = load(&wifi, "/assets/app-1a2b.js", Some("gzip, br")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-encoding"], "br");
        assert_eq!(
            headers["cache-control"],
            "public, max-age=31536000, immutable"
        );
        assert_eq!(body, b"pretend-brotli");
        let (_, headers, body) = load(&wifi, "/assets/app-1a2b.js", Some("identity")).await;
        assert!(!headers.contains_key("content-encoding") || headers["content-encoding"] != "br");
        assert!(body.len() <= 5000);
        let (status, _, _) = load(&wifi, "/assets/gone-9z9z.js", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // An address under the API no route took is a missing route, not the page.
        let (status, _, body) = load(&wifi, "/api/characters/abc", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(String::from_utf8_lossy(&body).contains("statusCode"));
        // The page carries its own policy: its own files, the wifi's live channel, the website.
        state.lan.set_website(Some("https://yuki.example".into()));
        let (_, headers, body) = load(&wifi, "/", None).await;
        let policy = headers["content-security-policy"].to_str().unwrap();
        assert!(policy.contains("script-src 'self'"), "{policy}");
        assert!(policy.contains(&format!("ws://{WIFI}")), "{policy}");
        assert!(policy.contains("https://yuki.example"), "{policy}");
        assert_eq!(headers["referrer-policy"], "no-referrer");
        assert_eq!(headers["cross-origin-opener-policy"], "same-origin");
        assert_eq!(headers["cross-origin-resource-policy"], "same-origin");
        assert!(headers.contains_key("permissions-policy"));
        assert!(
            String::from_utf8(body)
                .unwrap()
                .contains(r#"name="yuki-website" content="https://yuki.example""#)
        );
        // The pages are behind the wifi door too.
        let response = wifi
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header("host", "evil.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);
    }

    fn sha(bytes: &[u8]) -> String {
        hex::encode(Sha256::digest(bytes))
    }

    // A pretend website on this computer that serves a pack, with `files` as they are listed and
    // `served` as they really come down.
    async fn website(listed: &[(&str, &[u8])], served: &[(&str, &[u8])]) -> String {
        let manifest = Manifest {
            version: "build-7".into(),
            lan_api: LAN_API,
            files: listed
                .iter()
                .map(|(path, bytes)| PackFile {
                    path: path.to_string(),
                    size: bytes.len() as u64,
                    sha256: sha(bytes),
                })
                .collect(),
        };
        let mut router = Router::new().route(
            "/host-pack.json",
            axum::routing::get(move || async move { axum::Json(manifest) }),
        );
        for (path, bytes) in served {
            let bytes = bytes.to_vec();
            router = router.route(
                &format!("/{path}"),
                axum::routing::get(move || async move { bytes }),
            );
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://{address}")
    }

    #[tokio::test]
    async fn fetches_the_pack_checks_every_file_and_keeps_a_good_one() {
        let data = tempfile::tempdir().unwrap();
        let script = "let a = 1;\n".repeat(300);
        let files: [(&str, &[u8]); 2] = [
            ("index.html", PAGE.as_bytes()),
            ("assets/app-1a2b.js", script.as_bytes()),
        ];
        let site = website(&files, &files).await;
        assert_eq!(pack::fetch(data.path(), &site).await.unwrap(), "build-7");
        let dir = pack::folder(data.path());
        assert_eq!(
            std::fs::read_to_string(dir.join("index.html")).unwrap(),
            PAGE
        );
        assert!(dir.join("assets/app-1a2b.js.br").is_file());
        assert!(dir.join("assets/app-1a2b.js.gz").is_file());
        assert_eq!(pack::installed(&dir).unwrap().version, "build-7");

        // A file that comes down different from its listing: the new pack isn't used, and the
        // good one stays.
        let changed = "let a = 2;\n".repeat(300);
        let listed: [(&str, &[u8]); 2] = [
            ("index.html", PAGE.as_bytes()),
            ("assets/app-3c4d.js", changed.as_bytes()),
        ];
        let tampered: [(&str, &[u8]); 2] = [
            ("index.html", PAGE.as_bytes()),
            ("assets/app-3c4d.js", b"alert('not the app')"),
        ];
        let bad = website(&listed, &tampered).await;
        let refused = pack::fetch(data.path(), &bad).await.unwrap_err();
        assert!(refused.contains("came down different"), "{refused}");
        assert!(dir.join("assets/app-1a2b.js").is_file());
        assert!(!Path::new(&dir.join("assets/app-3c4d.js")).exists());
    }
}

mod keys {
    use super::*;
    use serde_json::json;
    use yuki_vtt_server::lan;

    #[tokio::test]
    async fn a_phones_wifi_token_holds_its_seat_on_the_wifi_only() {
        let (app, state) = host_and_state();
        let wifi = wifi_of(&state);
        let t = table(&app).await;
        let (seat, website_token) = join(&app, &t.invite, "Mira", "user-2").await;
        let token = lan::give_token(&state.db(), &t.id, &seat).unwrap();
        assert!(token.starts_with("w."));
        let path = format!("/tables/{}", t.id);
        let (status, view) =
            wifi_call(&wifi, "GET", &path, &[("x-seat-token", &token)], None).await;
        assert_eq!(status, StatusCode::OK, "{view}");
        assert_eq!(view["you"]["role"], "player");
        // The website's token goes on working through the tunnel.
        let (status, _) = call(&app, As::Seat(&website_token), "GET", &path, None).await;
        assert_eq!(status, StatusCode::OK);
        // The phone can get a media pass, and its seat's status.
        let (status, _) = wifi_call(
            &wifi,
            "POST",
            &format!("/tables/{}/seat-pass", t.id),
            &[("x-seat-token", &token)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, status) = wifi_call(
            &wifi,
            "GET",
            "/seat/status",
            &[("x-seat-token", &token)],
            None,
        )
        .await;
        assert_eq!(status["status"], "seated");
        // Another table's id gets nothing.
        let other = table(&app).await;
        let (status, _) = wifi_call(
            &wifi,
            "GET",
            &format!("/tables/{}", other.id),
            &[("x-seat-token", &token)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn wifi_tokens_end_with_their_seat_after_a_month_or_when_everyone_is_signed_out() {
        let (app, state) = host_and_state();
        let wifi = wifi_of(&state);
        let t = table(&app).await;
        let path = format!("/tables/{}", t.id);
        let (seat, _) = join(&app, &t.invite, "Mira", "user-2").await;

        let unused = lan::give_token(&state.db(), &t.id, &seat).unwrap();
        state
            .db()
            .execute("UPDATE lan_tokens SET used_at = 0", [])
            .unwrap();
        let (status, _) = wifi_call(&wifi, "GET", &path, &[("x-seat-token", &unused)], None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let token = lan::give_token(&state.db(), &t.id, &seat).unwrap();
        lan::sign_everyone_out(&state).unwrap();
        let (status, _) = wifi_call(&wifi, "GET", &path, &[("x-seat-token", &token)], None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let token = lan::give_token(&state.db(), &t.id, &seat).unwrap();
        let (status, _) = call(
            &app,
            As::Dm,
            "DELETE",
            &format!("/tables/{}/seats/{seat}", t.id),
            None,
        )
        .await;
        assert!(status.is_success());
        let (status, _) = wifi_call(&wifi, "GET", &path, &[("x-seat-token", &token)], None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let left: i64 = state
            .db()
            .query_row("SELECT COUNT(*) FROM lan_tokens", [], |row| row.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }

    #[tokio::test]
    async fn the_dm_signs_in_on_the_wifi_with_the_windows_one_time_code() {
        let (app, state) = host_and_state();
        let wifi = wifi_of(&state);
        let t = table(&app).await;
        let code = state.lan.code();
        let (status, signed) =
            wifi_call(&wifi, "POST", "/lan/dm", &[], Some(json!({ "code": code }))).await;
        assert_eq!(status, StatusCode::OK);
        let key = signed["key"].as_str().unwrap().to_string();
        let bearer = format!("Bearer {key}");
        let path = format!("/tables/{}", t.id);
        let (status, view) =
            wifi_call(&wifi, "GET", &path, &[("authorization", &bearer)], None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(view["you"]["role"], "dm");
        // It runs the game: renaming the table is fine, deleting it isn't, on the wifi.
        let (status, _) = wifi_call(
            &wifi,
            "PATCH",
            &path,
            &[("authorization", &bearer)],
            Some(json!({ "name": "Renamed on the wifi" })),
        )
        .await;
        assert!(status.is_success(), "{status}");
        let (status, _) =
            wifi_call(&wifi, "DELETE", &path, &[("authorization", &bearer)], None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // The code works once; the key never through the tunnel; and it ends with the wifi.
        let (status, _) =
            wifi_call(&wifi, "POST", "/lan/dm", &[], Some(json!({ "code": code }))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = call(&app, As::Nobody, "GET", "/health", None).await;
        assert_eq!(status, StatusCode::OK);
        state.lan.forget();
        let _ = wifi_of(&state);
        let (status, _) = wifi_call(&wifi, "GET", &path, &[("authorization", &bearer)], None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_dm_signs_out_of_the_wifi() {
        let (app, state) = host_and_state();
        let wifi = wifi_of(&state);
        let t = table(&app).await;
        let key = state.lan.dm_key();
        let bearer = format!("Bearer {key}");
        let (status, _) = wifi_call(
            &wifi,
            "DELETE",
            "/lan/dm",
            &[("authorization", &bearer)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = wifi_call(
            &wifi,
            "GET",
            &format!("/tables/{}", t.id),
            &[("authorization", &bearer)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}

mod passes {
    use super::*;
    use serde_json::json;

    async fn pass(
        app: &axum::Router,
        who: As<'_>,
        table: &str,
        standby: bool,
    ) -> (StatusCode, serde_json::Value) {
        call(
            app,
            who,
            "POST",
            "/lan/pass",
            Some(json!({ "partyId": table, "standby": standby })),
        )
        .await
    }

    #[tokio::test]
    async fn a_seat_on_the_website_passes_onto_the_wifi_once() {
        let (app, state) = host_and_state();
        let wifi = wifi_of(&state);
        let t = table(&app).await;
        let (seat, website_token) = join(&app, &t.invite, "Mira", "user-2").await;
        let mut heard = state.events.listen(&t.id);

        let (status, given) = pass(&app, As::Seat(&website_token), &t.id, false).await;
        assert_eq!(status, StatusCode::OK, "{given}");
        assert_eq!(given["address"], format!("http://{WIFI}"));
        let code = given["pass"].as_str().unwrap();
        let (status, used) = wifi_call(
            &wifi,
            "POST",
            "/lan/pass/use",
            &[],
            Some(json!({ "code": code })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{used}");
        assert_eq!(used["seatId"], seat.as_str());
        assert_eq!(used["screen"], false);
        let token = used["seatToken"].as_str().unwrap();
        let (status, view) = wifi_call(
            &wifi,
            "GET",
            &format!("/tables/{}", t.id),
            &[("x-seat-token", token)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(view["you"]["seatIds"][0], seat.as_str());
        // The page it came from hears the seat moved; nobody else's seat does.
        let event = heard.recv().await.unwrap();
        assert!(event.contains(r#""type":"moved""#), "{event}");
        assert!(
            yuki_vtt_server::events::for_me(event.clone(), false, std::slice::from_ref(&seat))
                .is_some()
        );
        assert!(yuki_vtt_server::events::for_me(event, false, &["someone-else".into()]).is_none());

        // Once only.
        let (status, _) = wifi_call(
            &wifi,
            "POST",
            "/lan/pass/use",
            &[],
            Some(json!({ "code": code })),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn passes_run_out_and_need_the_wifi_on() {
        let (app, state) = host_and_state();
        let wifi = wifi_of(&state);
        let t = table(&app).await;
        let (_, website_token) = join(&app, &t.invite, "Mira", "user-2").await;
        let (_, given) = pass(&app, As::Seat(&website_token), &t.id, false).await;
        state
            .db()
            .execute("UPDATE lan_passes SET expires_at = 0", [])
            .unwrap();
        let (status, _) = wifi_call(
            &wifi,
            "POST",
            "/lan/pass/use",
            &[],
            Some(json!({ "code": given["pass"] })),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // Nobody else gets one, and none with the wifi off.
        let (status, _) = pass(&app, As::Nobody, &t.id, false).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        state.lan.forget();
        let (status, _) = pass(&app, As::Seat(&website_token), &t.id, false).await;
        assert_eq!(status, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn the_dm_passes_onto_the_wifi_as_the_dm() {
        let (app, state) = host_and_state();
        let wifi = wifi_of(&state);
        let t = table(&app).await;
        let (status, given) = pass(&app, As::Dm, &t.id, false).await;
        assert_eq!(status, StatusCode::OK);
        let (_, used) = wifi_call(
            &wifi,
            "POST",
            "/lan/pass/use",
            &[],
            Some(json!({ "code": given["pass"] })),
        )
        .await;
        let bearer = format!("Bearer {}", used["key"].as_str().unwrap());
        let (_, view) = wifi_call(
            &wifi,
            "GET",
            &format!("/tables/{}", t.id),
            &[("authorization", &bearer)],
            None,
        )
        .await;
        assert_eq!(view["you"]["role"], "dm");
    }

    #[tokio::test]
    async fn a_seat_keeps_only_its_newest_standby_passes() {
        let (app, state) = host_and_state();
        let _wifi = wifi_of(&state);
        let t = table(&app).await;
        let (_, website_token) = join(&app, &t.invite, "Mira", "user-2").await;
        for _ in 0..5 {
            let (status, _) = pass(&app, As::Seat(&website_token), &t.id, true).await;
            assert_eq!(status, StatusCode::OK);
        }
        let kept: i64 = state
            .db()
            .query_row(
                "SELECT COUNT(*) FROM lan_passes WHERE standby = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(kept, 3);
    }

    #[tokio::test]
    async fn says_where_the_wifi_is_and_whether_the_player_is_in_the_room() {
        let (app, state) = host_and_state();
        let t = table(&app).await;
        let (_, website_token) = join(&app, &t.invite, "Mira", "user-2").await;
        let path = format!("/lan/where?table={}", t.id);
        let (_, said) = call(&app, As::Seat(&website_token), "GET", &path, None).await;
        assert_eq!(said, json!({ "on": false, "here": false }));
        let _wifi = wifi_of(&state);
        state
            .lan
            .set_public_ip(Some("203.0.113.7".parse().unwrap()));
        for (from, here) in [("203.0.113.7", true), ("198.51.100.4", false)] {
            let response = {
                use tower::ServiceExt;
                app.clone()
                    .oneshot(
                        axum::http::Request::builder()
                            .uri(format!("/api{path}"))
                            .header("x-seat-token", &website_token)
                            .header("cf-connecting-ip", from)
                            .body(axum::body::Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap()
            };
            let bytes = http_body_util::BodyExt::collect(response.into_body())
                .await
                .unwrap()
                .to_bytes();
            let said: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(said["on"], true);
            assert_eq!(said["address"], format!("http://{WIFI}"));
            assert_eq!(said["here"], here, "{from}");
        }
        let (status, _) = call(&app, As::Nobody, "GET", &path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}

mod offline {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn a_phone_with_no_internet_asks_for_its_seat_and_the_dm_says_yes() {
        let (app, state) = host_and_state();
        let wifi = wifi_of(&state);
        let t = table(&app).await;
        let (seat, _) = join(&app, &t.invite, "Mira", "user-2").await;
        let (status, listed) = wifi_call(
            &wifi,
            "POST",
            "/lan/seats",
            &[],
            Some(json!({ "invite": t.invite })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        assert_eq!(listed["partyId"], t.id.as_str());
        assert_eq!(listed["seats"][0]["seatId"], seat.as_str());
        assert_eq!(listed["seats"][0]["name"], "Mira");
        assert!(listed["seats"][0].get("sheet").is_none());

        let (status, asked) = wifi_call(
            &wifi,
            "POST",
            "/lan/claim",
            &[],
            Some(json!({ "invite": t.invite, "seatId": seat })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{asked}");
        let token = asked["seatToken"].as_str().unwrap().to_string();
        let (_, status) = wifi_call(
            &wifi,
            "GET",
            "/seat/status",
            &[("x-seat-token", &token)],
            None,
        )
        .await;
        assert_eq!(status["status"], "waiting");
        let path = format!("/tables/{}", t.id);
        let (status, _) = wifi_call(&wifi, "GET", &path, &[("x-seat-token", &token)], None).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "not in until the DM says yes"
        );

        // The DM sees it with the others waiting, and lets the phone in.
        let waiting = yuki_vtt_server::requests::waiting(&state.db(), &t.id).unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0]["wifi"], true);
        assert_eq!(waiting[0]["name"], "Mira");
        let claim = waiting[0]["id"].as_str().unwrap();
        let (status, _) = call(
            &app,
            As::Dm,
            "POST",
            &format!("/tables/{}/requests/{claim}/accept", t.id),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, status) = wifi_call(
            &wifi,
            "GET",
            "/seat/status",
            &[("x-seat-token", &token)],
            None,
        )
        .await;
        assert_eq!(status["status"], "seated");
        let (status, view) =
            wifi_call(&wifi, "GET", &path, &[("x-seat-token", &token)], None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(view["you"]["seatIds"][0], seat.as_str());
    }

    #[tokio::test]
    async fn turned_away_or_with_a_wrong_code_the_phone_gets_nothing() {
        let (app, state) = host_and_state();
        let wifi = wifi_of(&state);
        let t = table(&app).await;
        let (seat, _) = join(&app, &t.invite, "Mira", "user-2").await;
        let (status, _) = wifi_call(
            &wifi,
            "POST",
            "/lan/seats",
            &[],
            Some(json!({ "invite": "not-the-code" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (_, asked) = wifi_call(
            &wifi,
            "POST",
            "/lan/claim",
            &[],
            Some(json!({ "invite": t.invite, "seatId": seat })),
        )
        .await;
        let token = asked["seatToken"].as_str().unwrap().to_string();
        let claim = yuki_vtt_server::requests::waiting(&state.db(), &t.id).unwrap()[0]["id"]
            .as_str()
            .unwrap()
            .to_string();
        yuki_vtt_server::requests::answer(&state, &t.id, &claim, false).unwrap();
        let (status, _) = wifi_call(
            &wifi,
            "GET",
            "/seat/status",
            &[("x-seat-token", &token)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // A seat from another table isn't offered.
        let other = table(&app).await;
        let (other_seat, _) = join(&app, &other.invite, "Tobin", "user-3").await;
        let (status, _) = wifi_call(
            &wifi,
            "POST",
            "/lan/claim",
            &[],
            Some(json!({ "invite": t.invite, "seatId": other_seat })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_tv_sits_down_as_a_screen_with_the_rooms_code() {
        let (app, state) = host_and_state();
        let wifi = wifi_of(&state);
        let t = table(&app).await;
        let (status, sat) = wifi_call(
            &wifi,
            "POST",
            "/lan/screen",
            &[],
            Some(json!({ "invite": t.invite })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{sat}");
        let token = sat["seatToken"].as_str().unwrap();
        assert!(token.starts_with("w."));
        let (status, view) = wifi_call(
            &wifi,
            "GET",
            &format!("/tables/{}", t.id),
            &[("x-seat-token", token)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(view["you"]["screen"], true);
        // It isn't offered as a seat to claim.
        let (_, listed) = wifi_call(
            &wifi,
            "POST",
            "/lan/seats",
            &[],
            Some(json!({ "invite": t.invite })),
        )
        .await;
        assert_eq!(listed["seats"].as_array().unwrap().len(), 0);
    }
}

mod own_changes {
    use super::*;
    use serde_json::json;
    use yuki_vtt_server::lan;

    #[tokio::test]
    async fn on_the_wifi_a_player_changes_their_own_hit_points_and_the_dm_hears() {
        let (app, state) = host_and_state();
        let wifi = wifi_of(&state);
        let t = table(&app).await;
        // A character with its numbers as facts, as the website signs it.
        let mut snapshot = json!({
            "playerId": "user-1",
            "issuedAt": issued_now(),
            "tableId": t.id,
            "summary": { "name": "Tam", "classes": "Fighter 3", "armorClass": 15, "initiative": 2, "maxHitPoints": 28, "edition": "2014" },
            "character": { "name": "Tam", "state": { "currentHitPoints": null, "temporaryHitPoints": 0, "conditions": [] } },
            "facts": [
                { "key": "hp", "label": "HP", "value": "28/28" },
                { "key": "conditions", "label": "Conditions", "value": "none" },
            ],
        });
        snapshot["tableId"] = json!(t.id);
        let (_, sat) = call(
            &app,
            As::Nobody,
            "POST",
            &format!("/join/{}", t.invite),
            Some(sign(&snapshot.to_string())),
        )
        .await;
        let seat = sat["seatId"].as_str().unwrap().to_string();
        let website_token = sat["seatToken"].as_str().unwrap().to_string();
        let (other, _) = join(&app, &t.invite, "Wren", "user-2").await;
        let token = lan::give_token(&state.db(), &t.id, &seat).unwrap();
        let change = |seat: &str| format!("/tables/{}/seats/{seat}/change", t.id);

        let (status, member) = wifi_call(
            &wifi,
            "POST",
            &change(&seat),
            &[("x-seat-token", &token)],
            Some(json!({ "kind": "damage", "amount": 5 })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{member}");
        assert_eq!(member["hitPoints"]["current"], 23);
        // The website's sheet picks it up from the seat.
        let (_, pulled) = call(&app, As::Seat(&website_token), "GET", "/seat", None).await;
        assert_eq!(pulled["state"]["currentHitPoints"], 23);
        // The DM's log says so, as for a save from the sheet.
        let (_, view) = call(&app, As::Dm, "GET", &format!("/tables/{}", t.id), None).await;
        let log = view["log"].to_string();
        assert!(log.contains("28/28") && log.contains("23/28"), "{log}");

        // Not someone else's seat, and not through the tunnel.
        let (status, _) = wifi_call(
            &wifi,
            "POST",
            &change(&other),
            &[("x-seat-token", &token)],
            Some(json!({ "kind": "damage", "amount": 5 })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = call(
            &app,
            As::Seat(&website_token),
            "POST",
            &change(&seat),
            Some(json!({ "kind": "damage", "amount": 5 })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
}

mod short_address {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn a_tv_that_typed_the_address_asks_the_dm_for_the_shown_table() {
        let (app, state) = host_and_state();
        let wifi = wifi_of(&state);
        let t = table(&app).await;
        let (_, shown) = wifi_call(&wifi, "GET", "/lan/shown", &[], None).await;
        assert_eq!(shown, serde_json::Value::Null);
        // Not a table the window isn't showing.
        let (status, _) = wifi_call(
            &wifi,
            "POST",
            "/lan/screen",
            &[],
            Some(json!({ "partyId": t.id })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        state.lan.show(Some(t.id.clone()));
        let (_, shown) = wifi_call(&wifi, "GET", "/lan/shown", &[], None).await;
        assert_eq!(shown["partyId"], t.id.as_str());
        let (status, asked) = wifi_call(
            &wifi,
            "POST",
            "/lan/screen",
            &[],
            Some(json!({ "partyId": t.id })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{asked}");
        assert_eq!(asked["waiting"], true);
        let token = asked["seatToken"].as_str().unwrap().to_string();
        let waiting = yuki_vtt_server::requests::waiting(&state.db(), &t.id).unwrap();
        assert_eq!(waiting[0]["screen"], true);
        assert_eq!(waiting[0]["name"], "A TV screen");

        // Turned away, the screen's seat goes too.
        let id = waiting[0]["id"].as_str().unwrap().to_string();
        yuki_vtt_server::requests::answer(&state, &t.id, &id, false).unwrap();
        let seats: i64 = state
            .db()
            .query_row(
                "SELECT COUNT(*) FROM seats WHERE kind = 'screen'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(seats, 0);
        let (status, _) = wifi_call(
            &wifi,
            "GET",
            "/seat/status",
            &[("x-seat-token", &token)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Let in, it watches.
        let (_, asked) = wifi_call(
            &wifi,
            "POST",
            "/lan/screen",
            &[],
            Some(json!({ "partyId": t.id })),
        )
        .await;
        let token = asked["seatToken"].as_str().unwrap().to_string();
        let id = yuki_vtt_server::requests::waiting(&state.db(), &t.id).unwrap()[0]["id"]
            .as_str()
            .unwrap()
            .to_string();
        yuki_vtt_server::requests::answer(&state, &t.id, &id, true).unwrap();
        let (_, view) = wifi_call(
            &wifi,
            "GET",
            &format!("/tables/{}", t.id),
            &[("x-seat-token", &token)],
            None,
        )
        .await;
        assert_eq!(view["you"]["screen"], true);
    }
}

mod moving {
    use super::*;
    use serde_json::json;
    use yuki_vtt_server::lan;

    const NEW: &str = "192.168.1.40:4611";

    #[tokio::test]
    async fn a_page_on_the_old_address_finds_the_host_and_moves_its_seat() {
        let (app, state) = host_and_state();
        let wifi = wifi_of(&state);
        let t = table(&app).await;
        let (seat, _) = join(&app, &t.invite, "Mira", "user-2").await;
        let old_token = lan::give_token(&state.db(), &t.id, &seat).unwrap();
        state.lan.set_install_id("install-1".into());
        // The router gave the laptop a new address.
        state.lan.set_address(Some(NEW.parse().unwrap()));
        let from_old = [("host", NEW), ("origin", "http://192.168.1.23:4611")];

        let (status, hello) = wifi_call(&wifi, "GET", "/lan/hello", &from_old, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(hello["install"], "install-1");
        let (status, moved) = wifi_call(
            &wifi,
            "POST",
            "/lan/move",
            &[from_old[0], from_old[1], ("x-seat-token", &old_token)],
            Some(json!({ "partyId": t.id })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{moved}");
        // Anything else from the old page is still refused at the new address.
        let path = format!("/tables/{}", t.id);
        let (status, _) = wifi_call(
            &wifi,
            "GET",
            &path,
            &[from_old[0], from_old[1], ("x-seat-token", &old_token)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // The new page uses the code: a fresh token works, the old one ends.
        let at_new = [("host", NEW), ("origin", "http://192.168.1.40:4611")];
        let (status, used) = wifi_call(
            &wifi,
            "POST",
            "/lan/pass/use",
            &at_new,
            Some(json!({ "code": moved["code"] })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{used}");
        let fresh = used["seatToken"].as_str().unwrap();
        let (status, _) = wifi_call(
            &wifi,
            "GET",
            &path,
            &[at_new[0], at_new[1], ("x-seat-token", fresh)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = wifi_call(
            &wifi,
            "GET",
            &path,
            &[at_new[0], at_new[1], ("x-seat-token", &old_token)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_old_page_may_read_the_answers_across_addresses() {
        use tower::ServiceExt;
        let (_, state) = host_and_state();
        let wifi = wifi_of(&state);
        state.lan.set_address(Some(NEW.parse().unwrap()));
        let response = wifi
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("OPTIONS")
                    .uri("/api/lan/move")
                    .header("host", NEW)
                    .header("origin", "http://192.168.1.23:4611")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            response.headers()["access-control-allow-origin"],
            "http://192.168.1.23:4611"
        );
        // A page that was never this laptop's gets no such answer.
        let (status, _) = wifi_call(
            &wifi,
            "GET",
            "/lan/hello",
            &[("host", NEW), ("origin", "http://192.168.1.77:4611")],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn the_dm_moves_too_and_the_old_wifi_key_ends() {
        let (app, state) = host_and_state();
        let wifi = wifi_of(&state);
        let t = table(&app).await;
        let old_key = state.lan.dm_key();
        let bearer = format!("Bearer {old_key}");
        let (status, moved) = wifi_call(
            &wifi,
            "POST",
            "/lan/move",
            &[("authorization", &bearer)],
            Some(json!({ "partyId": t.id })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{moved}");
        let (_, used) = wifi_call(
            &wifi,
            "POST",
            "/lan/pass/use",
            &[],
            Some(json!({ "code": moved["code"] })),
        )
        .await;
        let fresh = format!("Bearer {}", used["key"].as_str().unwrap());
        let path = format!("/tables/{}", t.id);
        let (_, view) = wifi_call(&wifi, "GET", &path, &[("authorization", &fresh)], None).await;
        assert_eq!(view["you"]["role"], "dm");
        let (status, _) = wifi_call(&wifi, "GET", &path, &[("authorization", &bearer)], None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
