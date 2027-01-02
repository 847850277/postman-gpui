# Installation

For manual downloads, get the desktop package or standalone CLI and `SHA256SUMS` from the same
[GitHub release](https://github.com/847850277/postman-gpui/releases).
[Verify the download](#verify-a-download) before opening it. Final releases and prereleases
can both be unsigned. Check the release notes and build information for signing status.

The app bundles Inter and JetBrains Mono. Font license notices are in the package's
`licenses` directory. For in-app upgrades, see [desktop updates](guide.md#desktop-updates).

## macOS

The universal build supports Intel and Apple silicon on macOS 10.15.7 or later.

1. Open the `.dmg` and drag **Postman GPUI** to Applications, or unzip the `.app.zip` there.
2. Launch Postman GPUI from Applications.

Signing and notarization are reported separately. Gatekeeper may warn about unsigned or
unnotarized apps. Verify the source, checksum and release notes before proceeding.

## Windows

On Windows 10 or later (x86_64), install the Postman GPUI desktop app with WinGet.

```powershell
winget install 847850277.PostmanGPUI
```

To upgrade, run `winget upgrade 847850277.PostmanGPUI`.

For a manual installation, download the NSIS installer ending in `x64-setup.exe` from
[GitHub Releases](https://github.com/847850277/postman-gpui/releases).
Run it as the current user, then open Postman GPUI from the Start menu. The default
installation needs no administrator access. Unsigned installers can trigger SmartScreen.
Check the publisher and the release's signing status.

Starting with v0.1.9, both WinGet and the NSIS installer include the `postman-g` CLI
and its built-in MCP server. The installer adds the installation directory to your
user `PATH` if it is missing. Open a **new terminal** and run

```powershell
postman-g --help
postman-g mcp --help
```

Uninstalling removes both executables and only the `PATH` entry the installer added.
Before upgrading or uninstalling, stop any MCP clients or other processes using the
bundled `postman-g.exe`. If the file is busy, close it and retry. A separate CLI
in another directory can keep running. Choose an installation path without semicolons.
For the CLI alone, use the [PowerShell installer](#windows-powershell).

## Linux

The desktop app requires an x86_64 system compatible with Ubuntu 22.04 libraries, a
Vulkan 1.3-capable GPU and driver, and a Wayland or X11 desktop. On Linux ARM64,
use the [standalone CLI](#download-prebuilt-binary).

### AppImage

From a directory containing one downloaded AppImage, make it executable and launch it.

```bash
chmod +x ./postman-gpui_*.AppImage
./postman-gpui_*.AppImage
```

### Debian/Ubuntu package

```bash
sudo apt install ./postman-gpui*.deb
```

Starting with v0.1.9, this package also installs `/usr/bin/postman-g`, including its
built-in MCP server. Run `postman-g --help` or `postman-g mcp --help` to see the options.
Removing `postman-gpui` removes both executables. The AppImage is still desktop-only.

The Debian package declares ALSA, Fontconfig, the Vulkan loader, Wayland client, XCB and
XKB Common/X11 runtime dependencies, plus OpenSSL 3 for the CLI. To install the libraries and desktop portal manually, run

```bash
sudo apt install libasound2 libfontconfig1 libvulkan1 libwayland-client0 \
  libxcb1 libxkbcommon0 libxkbcommon-x11-0 libssl3 xdg-desktop-portal
```

### File dialogs and source builds

Open, Save as and Export need a user D-Bus session, `xdg-desktop-portal` and a file chooser
backend such as `xdg-desktop-portal-gtk` or `xdg-desktop-portal-kde`. If ZBus reports an error
at `/run/user/<uid>/bus`, launch from a logged-in desktop and check `DBUS_SESSION_BUS_ADDRESS`.
If the bus works, check the portal backend. SSH, Xvfb or `dbus-run-session` alone may lack
these services. A failed picker leaves Flow drafts intact. For headless runs, use `postman-g`.

Building the [desktop app from source](guide.md#build-from-source) requires Rust 1.100+.
On Debian/Ubuntu, install the GPUI dependencies below.

```bash
sudo apt update
sudo apt install build-essential clang cmake libasound2-dev libfontconfig1-dev \
  libwayland-dev libx11-xcb-dev libxkbcommon-x11-dev libvulkan1 pkg-config
```

## Postman CLI (`postman-g`)

Use [postman-g](../crates/postman-cli/README.md) to check and run `.http` requests and YAML
workflows or [connect an MCP client](#connect-an-mcp-client) without a desktop session.
All four prebuilt CLI archives include the Flow MCP server.

Choose one method below, then run `postman-g --help` to verify the installation.

### Homebrew

The [Homebrew tap](https://github.com/847850277/homebrew-tap) provides the universal macOS
binary for Apple silicon and Intel, and the x86_64 Linux binary.

```sh
brew install 847850277/tap/postman-g
```

To upgrade, run `brew update` followed by `brew upgrade postman-g`.

### Windows PowerShell

On x86_64 Windows, run the [PowerShell installer](../install.ps1) as your regular user.

```powershell
irm https://raw.githubusercontent.com/847850277/postman-gpui/main/install.ps1 | iex
```

By default the script resolves the latest stable release once and installs
`postman-g.exe` in `%LOCALAPPDATA%\postman-g\bin`. If prompted, add the printed directory
to your user `PATH` in Environment Variables and reopen PowerShell.

To pin a release or prerelease and choose a destination, set the variables in the same
PowerShell session before running the installer. Relative paths and spaces are supported.

```powershell
$env:POSTMAN_VERSION = 'v0.1.8'
$env:POSTMAN_INSTALL_DIR = "$HOME\CLI tools\bin"
irm https://raw.githubusercontent.com/847850277/postman-gpui/main/install.ps1 | iex
```

The script accepts `vX.Y.Z` and `vX.Y.Z-prerelease`. It verifies the ZIP against exactly one
entry in the same release's `SHA256SUMS` before extracting the executable. A failed download,
checksum or extraction leaves an existing installation in place.

### One-line installer (macOS & Linux)

```bash
curl -fsSL https://raw.githubusercontent.com/847850277/postman-gpui/main/install.sh | bash
```

To pin a tag and choose the directory containing `postman-g`, pass the variables to `bash`
or export them before running the pipeline.

```bash
curl -fsSL https://raw.githubusercontent.com/847850277/postman-gpui/main/install.sh \
  | POSTMAN_VERSION=v0.1.8 POSTMAN_INSTALL_DIR="$HOME/CLI tools/bin" bash
```

- `POSTMAN_VERSION` accepts `vX.Y.Z` or `vX.Y.Z-prerelease`. By default the script resolves
  the latest release once and uses that tag for every download or source build.
- `POSTMAN_INSTALL_DIR` accepts relative paths and spaces. The default is writable
  `/usr/local/bin`, then an existing `$HOME/.cargo/bin`, then `$HOME/.local/bin`.
  The installer prints the tag, final path and any needed PATH adjustment.
- The script needs Bash and curl or wget. Prebuilt installs also need `tar` and `sha256sum`
  or `shasum`. The archive must match exactly one valid checksum before extraction.
- On Linux, both `aarch64` and `arm64` select `postman-g-linux-aarch64.tar.gz`.
  Older releases without this archive still require a source build on ARM64.
- Only a missing archive (HTTP 404) or unsupported platform/architecture triggers a Cargo
  build of the same existing tag with `--locked`. This requires Rust and build dependencies.
  Checksum, download, extraction or build errors stop installation. The verified or built
  binary is staged in the destination directory before replacing the existing executable.

### GitHub Actions

Add these two steps to a job on Linux x86_64, macOS (Apple silicon or Intel) or Windows x86_64.

```yaml
- uses: 847850277/setup-postman-g@v1
- run: postman-g --help
```

[setup-postman-g](https://github.com/847850277/setup-postman-g) verifies the latest stable
CLI archive against the release's `SHA256SUMS` and adds `postman-g` to `PATH`.
To pin the CLI version, add `with: { version: v0.1.8 }` to the `uses` step.

### Install with Cargo

Choose a release tag or install from a local checkout. Direct Cargo commands use Cargo's
installation root and ignore the installer variables above.

```bash
cargo install --git https://github.com/847850277/postman-gpui --tag v0.1.8 \
  postman-cli --bin postman-g --locked

cargo install --path crates/postman-cli --bin postman-g --locked
```

### Download prebuilt binary

| Platform | Archive |
| --- | --- |
| macOS universal | `postman-g-macos-universal.tar.gz` |
| Linux x86_64 | `postman-g-linux-x86_64.tar.gz` |
| Linux aarch64 | `postman-g-linux-aarch64.tar.gz` |
| Windows x86_64 | `postman-g-windows-x86_64.zip` |

Both Linux CLI binaries are built on Ubuntu 22.04 and use OpenSSL 3.
Verify the archive, extract it and put `postman-g` or `postman-g.exe` on your `PATH`.

### Connect an MCP client

Check that `postman-g --help` lists `mcp` and the client can find `postman-g` on its
`PATH`. If you have an older CLI, upgrade to a release that includes `mcp`. Choose one
command and replace `<DIR>` with the absolute path to your Flow directory, keeping the quotes.

```sh
codex mcp add postman-flow -- postman-g mcp --root "<DIR>"
```

```sh
claude mcp add postman-flow -- postman-g mcp --root "<DIR>"
```

For Cursor, use `.cursor/mcp.json` in your project. For other clients, add `postman-flow`
under `mcpServers`. Replace `<DIR>` with the same absolute path. On Windows, use forward
slashes in JSON, e.g. `C:/work/flows`.

```json
{
  "mcpServers": {
    "postman-flow": {
      "type": "stdio",
      "command": "postman-g",
      "args": ["mcp", "--root", "<DIR>"]
    }
  }
}
```

The client starts the stdio server. HTTP execution is enabled by default.
Append `--disable-run` for authoring only. The standalone `postman-flow-mcp` binary
remains compatible and accepts the same [server options](../crates/postman-flow-mcp/README.md#host-configuration).

## Verify a download

Compare the SHA-256 for your file with the exact filename in `SHA256SUMS`. Replace `FILE`
with the downloaded path. Stop if the entry is missing, duplicated or mismatched.

| System | Command |
| --- | --- |
| macOS | `shasum -a 256 FILE` |
| Windows PowerShell | `Get-FileHash -Algorithm SHA256 FILE` |
| Linux | `sha256sum FILE` |

With the complete set in one directory, run `sha256sum --check SHA256SUMS` on Linux.
The manifest covers the desktop packages, CLI archives and `BUILD-INFO-<platform>.txt` files.
Each record lists the tag, full commit, target, workflow attempt, signing and notarization status.
CLI smoke reports are available only in GitHub Actions artifacts for 14 days. They are excluded
from release downloads and `SHA256SUMS`.

## Local application data

The desktop app stores [saved requests](saved-requests.md), History, environment settings
and recent Flow paths under `postman-gpui` in the OS local data directory.

- macOS uses `~/Library/Application Support/postman-gpui/`.
- Windows uses `%LOCALAPPDATA%\postman-gpui\`.
- Linux uses `$XDG_DATA_HOME/postman-gpui/` or `~/.local/share/postman-gpui/` by default.

Uninstalling does not automatically remove History. See [local data and privacy](guide.md#local-data-and-privacy)
before sharing or backing up these files.
