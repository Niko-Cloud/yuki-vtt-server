//! The app pack: the website's own web app, kept on this computer so the wifi table can serve
//! its pages with no internet. The website publishes `host-pack.json` (every file with its
//! size and SHA-256); the host fetches what changed while online, checks every file, and swaps
//! the new pack in whole, so a broken download never replaces a good pack.
//!
//! The wifi serves it with one change: its page carries `<meta name="yuki-lan">`, which tells
//! the app it's the wifi table and that every table lives at the page's own address.

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use crate::state::AppState;

/// What the wifi pages need from this host. A pack made for an older host is refused.
pub const LAN_API: u32 = 1;

// The whole app is about 3 MB; anything near this is not the app.
const MOST_BYTES: u64 = 60 * 1024 * 1024;
const MOST_FILES: usize = 2_000;

// Asked again once a day while the host runs.
const FETCH_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

// Text files get compressed copies beside them; pictures and fonts are compressed already.
const COMPRESSIBLE: [&str; 7] = ["html", "js", "css", "json", "svg", "txt", "webmanifest"];

const MARK: &str = r#"<meta name="yuki-lan" content="1">"#;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub version: String,
    #[serde(default)]
    pub lan_api: u32,
    pub files: Vec<PackFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PackFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// The pack's folder in a data folder.
pub fn folder(data: &Path) -> PathBuf {
    data.join("Pack")
}

/// The pack on this computer, when there is a whole one.
pub fn installed(dir: &Path) -> Option<Manifest> {
    let text = std::fs::read_to_string(dir.join("host-pack.json")).ok()?;
    serde_json::from_str(&text).ok()
}

// A file's path as the manifest gives it, when it stays inside the pack: no "..", no root, no
// drive, nothing odd.
fn safe_path(path: &str) -> Option<PathBuf> {
    let candidate = Path::new(path);
    let plain = !path.is_empty()
        && path.len() < 300
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./@".contains(c))
        && candidate
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
    plain.then(|| candidate.to_path_buf())
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Checks a manifest before anything is fetched for it.
pub fn check(manifest: &Manifest) -> Result<(), String> {
    if manifest.lan_api < LAN_API {
        return Err(format!(
            "The website's app is older than this host needs (wifi version {} of {LAN_API})",
            manifest.lan_api
        ));
    }
    if manifest.files.len() > MOST_FILES {
        return Err("The app pack has too many files".into());
    }
    let total: u64 = manifest.files.iter().map(|f| f.size).sum();
    if total > MOST_BYTES {
        return Err("The app pack is too big".into());
    }
    if let Some(bad) = manifest.files.iter().find(|f| safe_path(&f.path).is_none()) {
        return Err(format!("The app pack names an odd file: {:?}", bad.path));
    }
    if !manifest.files.iter().any(|f| f.path == "index.html") {
        return Err("The app pack has no page".into());
    }
    Ok(())
}

/// Brings the pack up to date from the website: only what changed is downloaded, every file is
/// checked against its hash, and the new pack replaces the old one only once it's whole.
/// Answers the version now installed.
pub async fn fetch(data: &Path, website: &str) -> Result<String, String> {
    let http = crate::website::client();
    let manifest: Manifest = http
        .get(format!("{website}/host-pack.json"))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| format!("Couldn't get the app from the website: {error}"))?
        .json()
        .await
        .map_err(|error| format!("The website's app list didn't read: {error}"))?;
    check(&manifest)?;
    let dir = folder(data);
    if installed(&dir).as_ref() == Some(&manifest) {
        return Ok(manifest.version);
    }
    let fresh = data.join("Pack.new");
    let _ = std::fs::remove_dir_all(&fresh);
    for file in &manifest.files {
        let path = safe_path(&file.path).expect("checked above");
        let kept = std::fs::read(dir.join(&path))
            .ok()
            .filter(|bytes| sha256(bytes) == file.sha256);
        let bytes = match kept {
            Some(bytes) => bytes,
            None => {
                let bytes = http
                    .get(format!("{website}/{}", file.path))
                    .send()
                    .await
                    .and_then(reqwest::Response::error_for_status)
                    .map_err(|error| format!("Couldn't get {}: {error}", file.path))?
                    .bytes()
                    .await
                    .map_err(|error| format!("Couldn't get {}: {error}", file.path))?;
                if bytes.len() as u64 != file.size || sha256(&bytes) != file.sha256 {
                    return Err(format!(
                        "{} came down different from the website's list: not used",
                        file.path
                    ));
                }
                bytes.to_vec()
            }
        };
        write_file(&fresh, &path, &bytes)
            .map_err(|error| format!("Couldn't keep the app: {error}"))?;
    }
    let listed = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    std::fs::write(fresh.join("host-pack.json"), listed)
        .map_err(|error| format!("Couldn't keep the app: {error}"))?;
    swap(data, &fresh).map_err(|error| format!("Couldn't put the new app in place: {error}"))?;
    tracing::info!("the wifi table's app is now {}", manifest.version);
    Ok(manifest.version)
}

// A pack file and, for text, its Brotli and gzip copies: made once here, not on every request.
fn write_file(root: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let target = root.join(path);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&target, bytes)?;
    let compressible = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| COMPRESSIBLE.contains(&e));
    if compressible && bytes.len() > 1024 {
        let mut br = Vec::new();
        {
            let mut writer = brotli::CompressorWriter::new(&mut br, 4096, 11, 22);
            writer.write_all(bytes)?;
        }
        std::fs::write(with_suffix(&target, "br"), br)?;
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        gz.write_all(bytes)?;
        std::fs::write(with_suffix(&target, "gz"), gz.finish()?)?;
    }
    Ok(())
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(suffix);
    PathBuf::from(name)
}

// The new pack takes the old one's place; the old one goes only after.
fn swap(data: &Path, fresh: &Path) -> std::io::Result<()> {
    let dir = folder(data);
    let old = data.join("Pack.old");
    let _ = std::fs::remove_dir_all(&old);
    if dir.exists() {
        std::fs::rename(&dir, &old)?;
    }
    std::fs::rename(fresh, &dir)?;
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// Keeps the pack fresh while the host runs: now, then once a day. Without the internet it
/// tries again next time; the pack it has keeps working.
pub fn keep_fresh(data: PathBuf, website: String) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            if let Err(problem) = fetch(&data, &website).await {
                tracing::warn!("{problem}");
            }
            tokio::time::sleep(FETCH_EVERY).await;
        }
    })
}

// The wifi page, as the app's page with the wifi's mark in it, and the website it belongs to
// (where it signs players in while there's internet).
fn marked(page: &str, website: Option<&str>) -> String {
    let website = website
        .filter(|w| {
            w.chars()
                .all(|c| c.is_ascii_alphanumeric() || ":/.-".contains(c))
        })
        .map(|w| format!(r#"<meta name="yuki-website" content="{w}">"#))
        .unwrap_or_default();
    let marks = format!("{MARK}{website}");
    match page.find("</head>") {
        Some(at) => format!("{}{marks}\n{}", &page[..at], &page[at..]),
        None => format!("{marks}\n{page}"),
    }
}

// What the wifi page may load and call: its own files and this laptop, the website (to check
// for internet and sign a player in), Google's fonts as the website uses them, and pictures
// made in the page. The website sends its own policy; this is the wifi's.
fn policy(website: Option<&str>, address: Option<std::net::SocketAddr>) -> String {
    let site = website.unwrap_or("");
    let live = address.map(|a| format!("ws://{a}")).unwrap_or_default();
    format!(
        "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' data: blob:; media-src 'self' blob:; connect-src 'self' {live} http://*:4611 {site}; worker-src 'self' blob:; frame-src 'self' blob:; object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'none'"
    )
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "webmanifest" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

// Built files have a hash in their name (`index-3f9a2c.js`) and never change: the browser keeps
// them for good. The page itself is asked for every time.
fn lasts(path: &Path) -> bool {
    path.starts_with("assets")
}

const NOT_READY: &str = "<!doctype html><html lang=en><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><title>Yuki</title><body style=\"font:18px system-ui;margin:2em;max-width:36em\"><h1>Almost ready</h1><p>The DM's laptop doesn't have the table's app yet. The DM turns the host on once with the internet, and it fetches it by itself.</p>";

/// Serves the wifi table's pages: a file from the pack, or the app's page for any other address
/// (the app finds its own way from there).
pub async fn serve(State(state): State<AppState>, request: Request) -> Response {
    let dir = state.lan.pack_dir(&state.config.data_dir);
    let path = request.uri().path().trim_start_matches('/');
    let website = state.lan.website();
    // An address under the API that no route took is a missing route, not a page.
    if path.starts_with("api/") || path == "api" {
        return crate::error::AppError::not_found("No such thing on this table").into_response();
    }
    let wants = request
        .headers()
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let file = safe_path(path).filter(|p| dir.join(p).is_file());
    let Some(file) = file else {
        // A built file that isn't there is an old page asking for an old build: say so, rather
        // than answer a page where a script was expected.
        if path.starts_with("assets/") {
            return StatusCode::NOT_FOUND.into_response();
        }
        return page(&dir, website.as_deref(), state.lan.address());
    };
    if file == Path::new("index.html") {
        return page(&dir, website.as_deref(), state.lan.address());
    }
    let target = dir.join(&file);
    // The smallest copy the browser takes.
    let mut chosen = (target.clone(), None);
    for (encoding, suffix) in [("br", "br"), ("gzip", "gz")] {
        let copy = with_suffix(&target, suffix);
        if wants.split(',').any(|w| w.trim().starts_with(encoding)) && copy.is_file() {
            chosen = (copy, Some(encoding));
            break;
        }
    }
    let Ok(bytes) = tokio::fs::read(&chosen.0).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response = Response::new(Body::from(bytes));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type(&file)),
    );
    headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if lasts(&file) {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        }),
    );
    if let Some(encoding) = chosen.1 {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
    }
    response
}

fn page(dir: &Path, website: Option<&str>, address: Option<std::net::SocketAddr>) -> Response {
    let html = std::fs::read_to_string(dir.join("index.html"))
        .map(|page| marked(&page, website))
        .unwrap_or_else(|_| NOT_READY.to_string());
    let mut response = axum::response::Html(html).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    if let Ok(policy) = HeaderValue::from_str(&policy(website, address)) {
        headers.insert(header::CONTENT_SECURITY_POLICY, policy);
    }
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // As the website's own pages: a join link in the address never leaves in a Referer, and no
    // other site keeps a handle on this window.
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    for (name, value) in [
        ("cross-origin-opener-policy", "same-origin"),
        ("cross-origin-resource-policy", "same-origin"),
        (
            "permissions-policy",
            "camera=(), microphone=(self), geolocation=(), payment=()",
        ),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(files: &[&str]) -> Manifest {
        Manifest {
            version: "1".into(),
            lan_api: LAN_API,
            files: files
                .iter()
                .map(|p| PackFile {
                    path: p.to_string(),
                    size: 1,
                    sha256: "x".into(),
                })
                .collect(),
        }
    }

    #[test]
    fn takes_only_files_that_stay_inside_the_pack() {
        assert!(check(&manifest(&["index.html", "assets/index-3f9a.js"])).is_ok());
        for bad in [
            "../secrets",
            "/etc/passwd",
            "assets/../../x",
            "a\\b",
            "C:/x",
            "",
        ] {
            assert!(
                check(&manifest(&["index.html", bad])).is_err(),
                "{bad:?} should be refused"
            );
        }
        assert!(check(&manifest(&["assets/a.js"])).is_err(), "no page");
        let mut old = manifest(&["index.html"]);
        old.lan_api = 0;
        assert!(check(&old).is_err());
    }

    #[test]
    fn marks_the_page_as_the_wifi_table() {
        let page = marked(
            "<html><head><title>Yuki</title></head><body></body></html>",
            Some("https://yuki.example"),
        );
        assert!(page.contains(r#"<meta name="yuki-lan" content="1">"#));
        assert!(page.contains(r#"<meta name="yuki-website" content="https://yuki.example">"#));
        assert!(page.find(MARK) < page.find("</head>"));
        // A website address that could break out of the attribute isn't written.
        let odd = marked("<head></head>", Some("https://x\"><script>"));
        assert!(!odd.contains("yuki-website"));
    }

    #[test]
    fn keeps_compressed_copies_of_text_beside_it() {
        let root = tempfile::tempdir().unwrap();
        let js = "console.log('hello');\n".repeat(200);
        write_file(root.path(), Path::new("assets/a.js"), js.as_bytes()).unwrap();
        write_file(root.path(), Path::new("assets/b.woff2"), &[7u8; 4000]).unwrap();
        assert!(root.path().join("assets/a.js.br").is_file());
        assert!(root.path().join("assets/a.js.gz").is_file());
        assert!(!root.path().join("assets/b.woff2.br").exists());
        let mut back = Vec::new();
        brotli::BrotliDecompress(
            &mut std::fs::File::open(root.path().join("assets/a.js.br")).unwrap(),
            &mut back,
        )
        .unwrap();
        assert_eq!(back, js.as_bytes());
    }
}
