//! Exercise the same API, streamed file writer and SHA-256 gate used by the desktop app.
use mockito::Server;
use postman_gpui::updater::{check, Package, Progress, Release, CURRENT_VERSION};
use serde_json::json;
use std::fs;

const PACKAGE: &str = "postman-gpui_9.10.0_x86_64.AppImage";
const SHA256_ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

async fn release(server: &mut Server, manifest: bool) -> Release {
    let root = server.url();
    let mut assets = vec![
        json!({"name":"postman-g-linux-x86_64.tar.gz", "browser_download_url":root}),
        json!({"name":PACKAGE, "browser_download_url":format!("{root}/app"), "size":3}),
    ];
    if manifest {
        assets.push(json!({"name":"SHA256SUMS", "browser_download_url":format!("{root}/sums")}));
    }
    let response = json!({
        "tag_name": "v9.10.0",
        "draft": false,
        "prerelease": false,
        "body": "Release notes",
        "assets": assets,
    });
    let agent = format!("postman-gpui/{CURRENT_VERSION}");
    let latest = server
        .mock("GET", "/latest")
        .match_header("user-agent", agent.as_str())
        .match_header("accept", "application/vnd.github+json")
        .with_body(response.to_string())
        .create_async()
        .await;
    let result = check(&format!("{root}/latest")).await.unwrap().unwrap();
    latest.assert_async().await;
    result
}

#[tokio::test]
async fn latest_streams_progress_verifies_and_persists_only_the_skipped_version() {
    let mut server = Server::new_async().await;
    let release = release(&mut server, true).await;
    assert_eq!(release.version.to_string(), "9.10.0");
    assert_eq!(release.notes, "Release notes");
    assert!(release.is_newer());

    let sums = server
        .mock("GET", "/sums")
        .with_body(format!("{SHA256_ABC}  ./{PACKAGE}\n"))
        .create_async()
        .await;
    let app = server
        .mock("GET", "/app")
        .with_chunked_body(|writer| {
            writer.write_all(b"a")?;
            writer.write_all(b"bc")
        })
        .create_async()
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let mut events = Vec::new();
    let file = release
        .download(Package::AppImage, tmp.path(), |p| events.push(p))
        .await
        .unwrap();
    assert_eq!(fs::read(file.path()).unwrap(), b"abc");
    assert_eq!(events.pop(), Some(Progress::Verifying));
    assert_eq!(
        events.pop(),
        Some(Progress::Downloading {
            received: 3,
            total: Some(3)
        })
    );
    sums.assert_async().await;
    app.assert_async().await;
    drop(file);
    assert_eq!(tmp.path().read_dir().unwrap().count(), 0);

    let path = tmp.path().join("prefs/skipped-version");
    assert!(!release.is_skipped(&path));
    release.skip(&path).unwrap();
    let mut next = release.clone();
    assert!(next.is_skipped(&path));
    next.version.patch += 1;
    assert!(!next.is_skipped(&path));
    next.skip(&path).unwrap();
    assert!(!release.is_skipped(&path));
}

#[tokio::test]
async fn corrupt_package_is_removed_and_never_becomes_installable() {
    let mut server = Server::new_async().await;
    let release = release(&mut server, true).await;
    let _sums = server
        .mock("GET", "/sums")
        .with_body(format!("{SHA256_ABC}  {PACKAGE}"))
        .create_async()
        .await;
    let _app = server
        .mock("GET", "/app")
        .with_body("bad")
        .create_async()
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let error = release
        .download(Package::AppImage, tmp.path(), |_| {})
        .await
        .unwrap_err();
    assert!(error.to_string().contains("SHA-256 mismatch"));
    assert_eq!(tmp.path().read_dir().unwrap().count(), 0);
}

#[tokio::test]
async fn missing_checksum_prevents_downloading_any_package() {
    let mut server = Server::new_async().await;
    let release = release(&mut server, false).await;
    let tmp = tempfile::tempdir().unwrap();
    let error = release
        .download(Package::AppImage, tmp.path(), |_| panic!("unexpected I/O"))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("SHA256SUMS"));
    assert_eq!(tmp.path().read_dir().unwrap().count(), 0);
}

#[tokio::test]
async fn ignores_unpublished_and_unstable_releases_and_reports_http_errors() {
    let mut server = Server::new_async().await;
    for (path, data) in [
        ("/draft", json!({"tag_name":"v2.0.0","draft":true})),
        ("/pre", json!({"tag_name":"v2.0.0","prerelease":true})),
        ("/rc", json!({"tag_name":"v2.0.0-rc.1"})),
    ] {
        let _mock = server
            .mock("GET", path)
            .with_body(data.to_string())
            .create_async()
            .await;
        assert!(check(&format!("{}{path}", server.url()))
            .await
            .unwrap()
            .is_none());
    }
    let _error = server
        .mock("GET", "/error")
        .with_status(403)
        .create_async()
        .await;
    assert!(check(&format!("{}/error", server.url())).await.is_err());
}
