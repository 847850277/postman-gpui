# Release runbook

Use the [Release workflow](../.github/workflows/release.yml) for final releases and
prereleases. Keep the [smoke checklist](release-smoke-test.md) with the candidate's evidence.
To check documentation links and anchors independently, run
`python3 -m unittest discover -s scripts/tests -p test_release.py -k documentation_links -v`.

## Release invariants

- `[workspace.package].version` in `Cargo.toml` determines the base version. Use
  `vMAJOR.MINOR.PATCH` for a final release or append `-PRERELEASE` for a prerelease.
  Keep [package.json](../npm/postman-flow-mcp/package.json) at the same base version.
  Signing status is independent of release kind.
- Validation checks the tag, [changelog](../CHANGELOG.md), release files, embedded fonts
  and production GPUI platform features. For each checked target, `gpui_platform` must enable
  `font-kit`, `wayland` and `x11` through normal or build dependencies. Dev features cannot satisfy this.
- All jobs package the commit resolved from the tag. Publication waits for desktop and CLI
  packages on macOS universal, Windows x86_64 and Linux x86_64, plus the Linux aarch64 CLI.
  Use artifacts from a single workflow attempt.
- Both Linux builds use Ubuntu 22.04. The `ubuntu-22.04-arm` job builds only `postman-g`
  for `aarch64-unknown-linux-gnu` and runs the smoke check on `postman-g-linux-aarch64.tar.gz`.
- Published assets are immutable. A different build or source revision needs a new tag.
  Only an unpublished draft permits replacing uploaded files.

## Repository secrets

Signing and notarization are optional. Leave unused groups unset. When configured,
credentials must be complete and the resulting package must pass verification.
Release notes must disclose unsigned builds and distinguish macOS signing from notarization.

### macOS signing and notarization

| Actions secret | Value |
| --- | --- |
| `APPLE_SIGNING_IDENTITY` | Developer ID Application identity with team ID |
| `APPLE_CERTIFICATE` | Base64-encoded Developer ID `.p12` |
| `APPLE_CERTIFICATE_PASSWORD` | Certificate export password |
| `APPLE_ID` | Apple developer account email |
| `APPLE_PASSWORD` | App-specific password |
| `APPLE_TEAM_ID` | Apple Developer team ID |

The certificate and password require a signing identity. Provide all three Apple account
values together for notarization. CI verifies configured signatures on the app and DMG
and checks the stapled ticket when notarization is configured.

### Windows Authenticode signing

| Actions secret | Value |
| --- | --- |
| `WINDOWS_CERTIFICATE` | Base64-encoded code-signing `.pfx` |
| `WINDOWS_CERTIFICATE_PASSWORD` | Certificate password |
| `WINDOWS_CERTIFICATE_THUMBPRINT` | SHA-1 certificate thumbprint for SignTool |

Provide all three together. CI imports the certificate into the current user's store
and verifies the installer signature. Unsigned builds may trigger SmartScreen.

### Homebrew tap

To enable automatic updates, set the `HOMEBREW_TAP_TOKEN` Actions secret in
`847850277/postman-gpui`. Use a fine-grained token limited to
[`847850277/homebrew-tap`](https://github.com/847850277/homebrew-tap) with **Contents**
read and write access. Prereleases never update the tap. Without the secret, the
workflow logs a skip notice after publishing a stable release.

For a manual update, download the stable release's `SHA256SUMS` and render the formula
from the project root. Review the result before replacing `Formula/postman-g.rb` in the tap.

```bash
python3 scripts/render_homebrew.py --tag v0.1.8 --checksums SHA256SUMS > postman-g.rb
ruby -c postman-g.rb
```

### npm publication

Use [npm Trusted Publishing (OIDC)](https://docs.npmjs.com/trusted-publishers/)
for `postman-flow-mcp`. Leave `NPM_TOKEN` unset. After the
[one-time setup](#publish-or-verify-the-npm-package), GitHub Actions exchanges its
workflow identity for short-lived credentials and publishes with signed provenance.
There is no npm secret to store or rotate. The job uses Node.js 24 and npm 11.5.1 or newer.

After the GitHub Release is public, `publish-npm` checks the public npm registry.
It skips an already published version. On HTTP 404 with no token, it logs a notice
and exits successfully so the maintainer can publish the first version manually.
Unexpected responses, network failures and invalid metadata fail the job.
Stable releases use `latest`. Prereleases use `next`
and get the full tag suffix in the disposable checkout so the launcher downloads
the matching CLI.

As an optional fallback, set `NPM_TOKEN` to a [granular publish token](https://docs.npmjs.com/using-private-packages-in-a-ci-cd-workflow/)
with write access and permission to bypass 2FA. Only the fallback publish step
receives it. Remove the secret to resume OIDC.

## Publish a release

1. Choose an unused version, update `Cargo.toml` and `npm/postman-flow-mcp/package.json`
   together and add a dated `## [VERSION]` section
   to the changelog. Run `cargo update --offline --workspace` and review `Cargo.lock` for
   unrelated changes. Review [current limitations](guide.md#current-limitations) and
   [editor regression checks](editor-state.md#regression-checks).
2. From the repository root, use Python 3.11+, Node.js 24 and the pinned Rust 1.100.0 toolchain. Derive the
   tag from Cargo metadata. For a prerelease, append the chosen suffix before verification.

   ```bash
   release_tag="v$(PYTHONPATH=scripts python3 -c 'import release; print(release.load_manifest()["version"])')"
   # For a prerelease, append the suffix before verifying, e.g. release_tag="${release_tag}-rc.1"
   python3 -m unittest discover -s scripts/tests -v
   python3 scripts/release.py verify --tag "$release_tag"
   (cd npm/postman-flow-mcp && node --test && npm pack --dry-run)
   ```

3. Confirm all required files are tracked and CI and agreed smoke checks pass on the
   intended commit. Pushing a version tag starts publication. To dispatch **Release**
   manually, supply an existing tag. To create a new annotated tag on the verified commit, run

   ```bash
   git tag -a "$release_tag" -m "Postman GPUI $release_tag"
   git push origin "$release_tag"
   ```

4. Check the validation SHA and each platform job. CI tests the native packages and
   exercises each packaged CLI against [controlled fixtures](release-smoke-test.md#repeatable-controlled-checks).
   Each platform uploads its packages, `BUILD-INFO-<platform>.txt` and `CLI-SMOKE-<platform>.json`
   to a GitHub Actions artifact retained for 14 days.
5. The publish job checks the package set and requires one build record and one smoke report
   for each of `macos`, `windows`, `linux` and `linux-aarch64`. It removes all four reports,
   normalizes filenames and generates `SHA256SUMS` for the packages and build records.
   Reports stay in Actions artifacts only. Review the source, limitations and signing disclosures.
6. [Verify the downloads](installation.md#verify-a-download) and complete the
   [candidate evidence record](release-smoke-test.md#candidate-evidence-record).
   Record installed-app, native IME and clean-account results separately from CI checks.

## Publish or verify the npm package

1. **Publish the first version manually.** Once all four CLI archives and
   `SHA256SUMS` are public on the `v0.1.8` GitHub Release, confirm the package name
   is still available. From the root of a clean checkout of that tag, run

   ```bash
   release_tag=v0.1.8
   (
     set -eu
     cd npm/postman-flow-mcp
     test "v$(node -p 'require("./package.json").version')" = "$release_tag"
     node --test
     npm pack --dry-run
     npm login
     npm publish --access public --ignore-scripts
   )
   ```

2. **Configure the Trusted Publisher.** On npmjs.com, open the `postman-flow-mcp`
   package settings, select Trusted Publishing and add GitHub Actions. Allow direct
   `npm publish` and save these settings.

   | Field | Value |
   | --- | --- |
   | Organization or user (owner) | `847850277` |
   | Repository | `postman-gpui` |
   | Workflow filename | `release.yml` |
   | Environment | Leave blank |

3. **Verify subsequent releases.** Starting with `v0.1.9`, the
   [Release workflow](../.github/workflows/release.yml) publishes automatically
   via [OIDC](#npm-publication). Check the provenance on npmjs.com. To retry a
   failed npm publication after fixing the publisher settings, re-run only the
   failed `publish-npm` job. The GitHub assets are already public.

After publication, check `npm view "postman-flow-mcp@${release_tag#v}" version mcpName`
and `npm view postman-flow-mcp dist-tags`. Smoke-test the published version with
`npx -y "postman-flow-mcp@${release_tag#v}" --root "$PWD" --disable-run` in a client.
Wait for a verified `latest` release before adding the unversioned command to the
main installation guides. See the [npm client examples](../npm/postman-flow-mcp/README.md).

## Update the Official MCP Registry

After npm resolves the new version, update the existing `server.json` for
`io.github.847850277/postman-flow`. The [Registry checks npm ownership](https://modelcontextprotocol.io/registry/package-types)
against the published `mcpName`. Preserve the server name and other listing metadata.
Use a [new server version](https://modelcontextprotocol.io/registry/versioning) and
the exact npm package version without `v`. This example assumes `0.1.8` is public.

```json
{
  "$schema": "https://static.modelcontextprotocol.io/schemas/2025-12-11/server.schema.json",
  "name": "io.github.847850277/postman-flow",
  "description": "HTTP + SQL E2E API testing for agents with Git-native YAML flows and SQLite/MySQL assertions.",
  "repository": { "url": "https://github.com/847850277/postman-gpui", "source": "github" },
  "version": "0.1.8",
  "packages": [
    {
      "registryType": "npm",
      "identifier": "postman-flow-mcp",
      "version": "0.1.8",
      "transport": { "type": "stdio" }
    }
  ]
}
```

From the directory containing `server.json`, follow the [publisher quickstart](https://modelcontextprotocol.io/registry/quickstart).
Run `mcp-publisher login github` as the namespace owner, then `mcp-publisher publish`.
Verify the version, description and npm package in the [live listing](https://registry.modelcontextprotocol.io/v0.1/servers/io.github.847850277%2Fpostman-flow/versions/latest).

## Retry a failed publication

For a transient failure before the GitHub Release is public, use **Re-run all jobs**
or dispatch **Release** with the same tag. For an [npm-only retry](#publish-or-verify-the-npm-package),
re-run just `publish-npm`.
Runs for a tag are serialized. Attempt-specific artifact names prevent mixing packages.

| Existing release | Behavior |
| --- | --- |
| None | Create a draft, upload the complete set, then publish. |
| Unpublished draft | Resume uploads with replacement allowed. |
| Published without assets | Upload the first set without replacement. Preserve the changelog and append package disclosures. |
| Published with assets | Stop before editing or uploading. Use a new tag for changes. |

Rerunning an old tag still uses its source. For a workflow-only fix, dispatch the corrected
workflow from `main` with the existing tag. Application fixes need a new version and tag.
Record new hashes after a rebuild and repeat affected checks on the new bytes.

## Local package commands

Install `cargo-packager` at the CI version. On Linux, install `squashfs-tools` for AppImage
verification and packaging tests. On macOS, `brew install squashfs` enables the fixture tests.

```bash
cargo install cargo-packager --version 0.11.8 --locked
python3 scripts/release.py config --platform linux --target x86_64-unknown-linux-gnu
cargo run --locked --release --example verify_runtime_assets
python3 scripts/release.py package
```

On macOS, use `python3 scripts/release.py package --universal-macos` for both architectures.
The runtime-assets example loads fonts without opening a desktop window or History database.

On Linux, the packaging helper verifies the cached AppRun checksum, sets mode `0755` and
uses umask `0022`. Investigate any mismatch before updating pinned launcher hashes. Recheck
the resulting AppImage with `python3 scripts/release.py verify-appimage dist/postman-gpui_*.AppImage`
when there is one matching file. Add `--extract-to <new-directory>` to retain the extracted files.

The helper uses `unsquashfs` to inspect the original launcher, executable and directory modes.
`--appimage-extract` can change directory permissions. CI also runs the root-owned extracted
AppRun as another user. Complete [Wayland and X11 checks](release-smoke-test.md#linux) separately.
