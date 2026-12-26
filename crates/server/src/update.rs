//! Whether this is the latest version. The paired website says what the latest release is; an
//! older host doesn't start until it is updated, since the website no longer supports it. A
//! game already going on is never stopped for it.

use serde::Deserialize;
use std::path::Path;
use std::time::Duration;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Where the installers are. Written here, so a website can't send the DM to another download.
pub const DOWNLOAD: &str = "https://github.com/Niko-Cloud/yuki-vtt-server/releases/latest";

// The last answer, for starting without the internet.
const KEPT: &str = "latest-version";

#[derive(Deserialize)]
struct Latest {
    latest: Option<String>,
}

fn parts(version: &str) -> Option<[u32; 3]> {
    let mut numbers = version.split('.').map(|part| part.parse().ok());
    let found = [numbers.next()??, numbers.next()??, numbers.next()??];
    numbers.next().is_none().then_some(found)
}

// The latest version, when it is newer than this one.
fn newer(latest: &str, mine: &str) -> Option<String> {
    (parts(latest)? > parts(mine)?).then(|| latest.to_string())
}

async fn ask(website: &str) -> Option<String> {
    let response = crate::website::client()
        .get(format!("{website}/api/hosts/app"))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    let latest = response.json::<Latest>().await.ok()?.latest?;
    parts(&latest).map(|_| latest)
}

/// The version this host has to be updated to before it may host, if there is one. With no
/// answer from the website (no internet, or an older website) the last one it gave counts,
/// and with none the host starts.
pub async fn needed(data_dir: &Path) -> Option<String> {
    let (website, _) = crate::website::load(data_dir).ok().flatten()?;
    let kept = data_dir.join(KEPT);
    let latest = match ask(&website).await {
        Some(latest) => {
            if let Err(error) = crate::secrets::write(&kept, &latest) {
                tracing::warn!("couldn't keep the latest version: {error}");
            }
            latest
        }
        None => crate::secrets::read(&kept).ok().flatten()?,
    };
    newer(&latest, VERSION)
}

/// Why an old host won't start.
pub fn refusal(latest: &str) -> String {
    format!(
        "Yuki VTT Server {VERSION} is no longer supported: update it to {latest} to host. \
         Your tables stay on this computer."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, routing::get};

    #[test]
    fn compares_versions_by_number() {
        assert_eq!(newer("0.1.2", "0.1.1").as_deref(), Some("0.1.2"));
        assert_eq!(newer("0.10.0", "0.9.9").as_deref(), Some("0.10.0"));
        assert_eq!(newer("0.1.1", "0.1.1"), None);
        assert_eq!(newer("0.1.1", "0.2.0"), None);
        for odd in ["", "1", "1.2", "1.2.3.4", "v1.2.3", "1.2.x"] {
            assert_eq!(newer(odd, "0.1.1"), None, "{odd}");
        }
    }

    // A website that answers `latest`, and a data folder paired with it.
    async fn paired(latest: serde_json::Value) -> (tempfile::TempDir, tokio::task::JoinHandle<()>) {
        let answer = Json(serde_json::json!({ "latest": latest }));
        let app = Router::new().route("/api/hosts/app", get(|| async move { answer }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let website = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let paired = crate::website::Paired {
            website,
            host_key: "key".into(),
            secret: "secret".into(),
        };
        crate::website::save(dir.path(), &paired).unwrap();
        (dir, task)
    }

    #[tokio::test]
    async fn an_old_host_has_to_update_even_once_the_website_is_away() {
        let (dir, website) = paired("99.0.0".into()).await;
        assert_eq!(needed(dir.path()).await.as_deref(), Some("99.0.0"));
        website.abort();
        let _ = website.await;
        assert_eq!(needed(dir.path()).await.as_deref(), Some("99.0.0"));
    }

    #[tokio::test]
    async fn the_latest_host_starts_and_so_does_one_that_cant_know() {
        let (dir, _website) = paired(VERSION.into()).await;
        assert_eq!(needed(dir.path()).await, None);
        let (dir, _website) = paired(serde_json::Value::Null).await;
        assert_eq!(needed(dir.path()).await, None);
        let (dir, website) = paired("99.0.0".into()).await;
        website.abort();
        let _ = website.await;
        assert_eq!(needed(dir.path()).await, None);
        assert_eq!(needed(tempfile::tempdir().unwrap().path()).await, None);
    }
}
