use super::{client, package::checksum_for, read_metadata, Asset, Package, Release};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::TempDir;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Downloading { received: u64, total: Option<u64> },
    Verifying,
}

/// Only a successful digest comparison can construct this value. Until handed
/// off, dropping it also removes the staging directory and its contents.
#[derive(Debug)]
pub struct VerifiedPackage {
    pub(super) directory: TempDir,
    pub(super) path: PathBuf,
    pub(super) kind: Package,
    pub(super) digest: String,
}

impl VerifiedPackage {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Release {
    fn asset(&self, matches: impl Fn(&str) -> bool, label: &str) -> Result<&Asset> {
        let mut assets = self.assets.iter().filter(|a| matches(&a.name));
        let asset = assets.next().with_context(|| format!("Missing {label}"))?;
        ensure!(assets.next().is_none(), "Ambiguous {label}");
        Ok(asset)
    }

    pub async fn download(
        &self,
        kind: Package,
        parent: &Path,
        mut report: impl FnMut(Progress),
    ) -> Result<VerifiedPackage> {
        let package = self.asset(|name| kind.matches(name), "desktop package")?;
        let manifest = self.asset(|name| name == "SHA256SUMS", "SHA256SUMS")?;
        let client = client(self.official)?;
        let response = client
            .get(&manifest.browser_download_url)
            .timeout(Duration::from_secs(30))
            .send()
            .await?;
        let sums = read_metadata(response).await?;
        let digest = checksum_for(&sums, &package.name).map_err(anyhow::Error::msg)?;

        let directory = tempfile::Builder::new()
            .prefix("postman-gpui-update-")
            .tempdir_in(parent)
            .context("Cannot create the update directory. Check write permissions")?;
        #[cfg(unix)]
        {
            use std::{fs, os::unix::fs::PermissionsExt};
            fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))?;
        }
        let path = directory.path().join(&package.name);
        let mut file = File::create_new(&path)?;
        let mut response = client
            .get(&package.browser_download_url)
            .timeout(Duration::from_secs(30 * 60))
            .send()
            .await?
            .error_for_status()?;
        let total = package.size.or_else(|| response.content_length());
        let mut received = 0;
        while let Some(chunk) = response.chunk().await? {
            received += chunk.len() as u64;
            ensure!(
                received <= total.unwrap_or(1024 * 1024 * 1024),
                "Package exceeds expected size"
            );
            file.write_all(&chunk)?;
            report(Progress::Downloading { received, total });
        }
        ensure!(
            received > 0 && total.is_none_or(|size| size == received),
            "Incomplete download"
        );
        file.sync_all()?;
        drop(file);

        report(Progress::Verifying);
        let mut hasher = Sha256::new();
        io::copy(&mut File::open(&path)?, &mut hasher)?;
        ensure!(
            format!("{:x}", hasher.finalize()) == digest,
            "SHA-256 mismatch. The damaged download was discarded."
        );
        Ok(VerifiedPackage {
            directory,
            path,
            kind,
            digest,
        })
    }
}
