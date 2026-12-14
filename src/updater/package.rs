//! The desktop artifacts produced by scripts/release.py and the release workflow.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Package {
    MacApp,
    Windows,
    AppImage,
    Deb,
}

impl Package {
    pub fn matches(self, name: &str) -> bool {
        // GitHub can replace spaces in the packager's product name with dots.
        let name = name.to_ascii_lowercase();
        let product = name.replace([' ', '.', '_'], "-").replace("x86-64", "x64");
        if !product.starts_with("postman-gpui-")
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-+._ ".contains(&b))
        {
            return false;
        }
        if product.split('-').any(|part| {
            matches!(
                part,
                "arm" | "arm64" | "aarch64" | "armhf" | "i386" | "i686" | "ia32" | "win32" | "x86"
            )
        }) {
            return false;
        }
        match self {
            Self::MacApp => {
                name.ends_with(".app.zip")
                    && !product
                        .split('-')
                        .any(|part| matches!(part, "x64" | "amd64"))
            }
            Self::Windows => name.ends_with(".exe"),
            Self::AppImage => name.ends_with(".appimage"),
            Self::Deb => name.ends_with(".deb"),
        }
    }
}

/// Match the packager's basename. Never accept a digest from a different
/// directory or silently pick the first of two conflicting entries.
pub(super) fn checksum_for(manifest: &str, name: &str) -> Result<String, &'static str> {
    // The manifest is written before upload. The NSIS product name contains a
    // space, which GitHub can turn into a dot in the published asset name.
    let nsis_name = name
        .strip_prefix("Postman.GPUI_")
        .filter(|suffix| suffix.ends_with("-setup.exe"))
        .map(|suffix| format!("Postman GPUI_{suffix}"));
    let mut found = None;
    for line in manifest.lines() {
        let Some((digest, file)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let file = file.trim_start();
        let file = file.strip_prefix('*').unwrap_or(file);
        let file = file.strip_prefix("./").unwrap_or(file);
        if file != name && nsis_name.as_deref() != Some(file) {
            continue;
        }
        if found.is_some() {
            return Err("Duplicate entry in SHA256SUMS");
        }
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid digest in SHA256SUMS");
        }
        found = Some(digest.to_ascii_lowercase());
    }
    found.ok_or("Package is missing from SHA256SUMS")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_matches_the_desktop_artifact_for_each_platform() {
        let assets = [
            "Postman-GPUI_0.2.0_universal.app.zip",
            "Postman.GPUI_0.2.0_x64-setup.exe",
            "postman-gpui_0.2.0_x86_64.AppImage",
            "postman-gpui_0.2.0_amd64.deb",
            "Postman GPUI.dmg",
            "postman-g-macos-universal.tar.gz",
            "postman-g-windows-x86_64.zip",
            "postman-g-linux-x86_64.tar.gz",
            "postman-g-cli.app.zip",
            "postman-g-setup.exe",
            "postman-g-windows-x86_64.AppImage",
            "postman-g-linux.deb",
            "postman-gpui_arm64-setup.exe",
            "postman-gpui_0.2.0_x86-setup.exe",
            "Postman-GPUI_0.2.0_x86_64.app.zip",
            "postman-gpui_0.2.0_aarch64.AppImage",
            "postman-gpui_0.2.0_i386.deb",
            "postman-gpui-../../evil.exe",
            "postman-gpui.exe.sha256",
            "uninstall.exe",
            "SHA256SUMS",
        ];
        let kinds = [
            Package::MacApp,
            Package::Windows,
            Package::AppImage,
            Package::Deb,
        ];
        for (index, kind) in kinds.into_iter().enumerate() {
            let matches: Vec<_> = assets.iter().filter(|name| kind.matches(name)).collect();
            assert_eq!(matches, [&assets[index]]);
        }
    }

    #[test]
    fn checksums_accept_gnu_text_and_binary_lines_with_or_without_dot_prefix() {
        let digest = "A0".repeat(32);
        let name = "Postman GPUI.app.zip";
        for prefix in ["  ./", "  ", " *./", "\t"] {
            let sums = format!("{digest}  other\n{digest}{prefix}{name}\r\n");
            assert_eq!(checksum_for(&sums, name).unwrap(), digest.to_lowercase());
        }
    }

    #[test]
    fn nsis_matches_the_pre_upload_product_name_but_rejects_ambiguity() {
        let name = "Postman.GPUI_1.0.0_x64-setup.exe";
        let digest = "ab".repeat(32);
        let sums = format!("{digest}  ./Postman GPUI_1.0.0_x64-setup.exe");
        assert_eq!(checksum_for(&sums, name).unwrap(), digest);
        assert!(checksum_for(&format!("{sums}\n{digest}  {name}"), name).is_err());
    }

    #[test]
    fn checksums_reject_malformed_missing_and_duplicate_entries() {
        let digest = "ab".repeat(32);
        for sums in [
            "0123  app".to_string(),
            format!("{}  app", "x".repeat(64)),
            format!("{digest}  ../app\n{digest}  app.zip"),
            format!("{digest}  app\n{digest}  ./app"),
        ] {
            assert!(checksum_for(&sums, "app").is_err());
        }
    }
}
