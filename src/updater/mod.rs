//! Desktop releases use a separate HTTP client, independent of workspace cookies,
//! authorization, history and request settings.
#[cfg(unix)]
mod appimage;
mod download;
mod install;
mod package;

pub use download::{Progress, VerifiedPackage};
#[cfg(unix)]
pub use install::confirm_startup;
pub(crate) use install::{InstallPlan, Prepared};
pub use package::Package;

use anyhow::{ensure, Context, Result};
use reqwest::{Client, Response};
use semver::Version;
use serde::Deserialize;
use std::{fs, io::Write, path::Path, time::Duration};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const STAGING_PREFIX: &str = "postman-gpui-update-";
pub const ENDPOINT: &str = "https://api.github.com/repos/847850277/postman-gpui/releases/latest";
pub const RELEASES: &str = "https://github.com/847850277/postman-gpui/releases";

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    body: Option<String>,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Clone, Debug, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    size: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct Release {
    pub version: Version,
    pub notes: String,
    pub page: String,
    assets: Vec<Asset>,
    official: bool,
}

impl Release {
    pub fn is_newer(&self) -> bool {
        let current = Version::parse(CURRENT_VERSION).expect("Cargo package version is semver");
        self.version.cmp_precedence(&current).is_gt()
    }

    pub fn is_skipped(&self, path: &Path) -> bool {
        fs::read_to_string(path)
            .ok()
            .and_then(|s| Version::parse(s.trim()).ok())
            .is_some_and(|v| self.version.cmp_precedence(&v).is_eq())
    }

    pub fn skip(&self, path: &Path) -> Result<()> {
        let parent = path
            .parent()
            .context("Missing update preferences directory")?;
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        writeln!(file, "{}", self.version)?;
        file.persist(path)?;
        Ok(())
    }
}

fn client(official: bool) -> Result<Client> {
    Ok(Client::builder()
        .user_agent(concat!("postman-gpui/", env!("CARGO_PKG_VERSION")))
        .https_only(official)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30))
        .build()?)
}

async fn read_metadata(response: Response) -> Result<String> {
    let mut response = response.error_for_status()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= 2 * 1024 * 1024,
            "Release metadata exceeds 2 MiB"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8(bytes)?)
}

/// Hosts can inject a fixture endpoint. The desktop app only uses ENDPOINT.
pub async fn check(endpoint: &str) -> Result<Option<Release>> {
    let official = endpoint == ENDPOINT;
    let response = client(official)?
        .get(endpoint)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .timeout(Duration::from_secs(20))
        .send()
        .await?;
    let data = read_metadata(response).await?;
    parse_release(&data, official)
}

fn parse_release(data: &str, official: bool) -> Result<Option<Release>> {
    let raw: GithubRelease = serde_json::from_str(data).context("Invalid GitHub release")?;
    if raw.draft || raw.prerelease {
        return Ok(None);
    }
    let tag = raw.tag_name.trim();
    let number = tag.strip_prefix('v').unwrap_or(tag);
    let version = Version::parse(number).context("Invalid release version")?;
    if !version.pre.is_empty() {
        return Ok(None);
    }
    if official {
        let prefix = format!("{RELEASES}/download/{tag}/");
        ensure!(
            raw.assets
                .iter()
                .all(|a| a.browser_download_url.starts_with(&prefix)),
            "Unexpected asset URL in GitHub release"
        );
    }
    Ok(Some(Release {
        version,
        notes: raw.body.unwrap_or_default(),
        page: format!("{RELEASES}/tag/{tag}"),
        assets: raw.assets,
        official,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_tags_use_semantic_precedence_and_ignore_build_metadata() {
        let current = Version::parse(CURRENT_VERSION).unwrap();
        for (tag, newer) in [
            (format!("v{current}"), false),
            (format!("{current}+rebuilt"), false),
            ("0.0.1".into(), false),
            (format!("v{}.0.0", current.major + 1), true),
        ] {
            let json = serde_json::json!({"tag_name": tag});
            let release = parse_release(&json.to_string(), true).unwrap().unwrap();
            assert_eq!(release.is_newer(), newer);
        }
    }

    #[test]
    fn rejects_malformed_tags_and_assets_from_another_release() {
        assert!(parse_release(r#"{"tag_name":"vnext"}"#, true).is_err());
        let json = serde_json::json!({
            "tag_name": "v1.0.0",
            "assets": [{
                "name": "SHA256SUMS",
                "browser_download_url": format!("{RELEASES}/download/v0.1.0/SHA256SUMS")
            }]
        });
        assert!(parse_release(&json.to_string(), true).is_err());
    }
}
