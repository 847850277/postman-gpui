# Cross-platform release smoke test

Use one candidate's artifacts and synthetic data. Run the common checks on each installed
desktop. Keep CI, source builds, CLI reports and manual desktop observations separate.

## Candidate evidence record

Record each installation. Test macOS universal on Apple silicon and Intel, Windows x86_64
with NSIS, and Linux x86_64 with AppImage and Debian under both Wayland and X11.

| Record | Fill in for this test |
| --- | --- |
| Source | Tag, full commit, release URL, workflow run and attempt, matching CI URL |
| Artifact | Exact filename, verified SHA-256, BUILD-INFO target, signing and notarization |
| Desktop | OS version, architecture, display server, measured scale, install path, clean or existing account |
| Session | Tester, timestamp, CLI and cURL versions, fixture log path |
| Automated checks | Commands, results and report links |
| Installed checks | Actions, expected and observed results, evidence and pass/fail per item |
| Pending or blocked | Missing hardware, input method or other prerequisite, owner and next action |

Keep untested items open. A development account cannot establish clean-install behavior.
When package bytes change, record the new hash and repeat the affected checks.

## Repeatable controlled checks

From the repository root, use Python 3.11+ and a new log path for each desktop session.
The loopback server records methods, headers and body bytes in JSONL. Use test credentials only.

```bash
python3 scripts/release_smoke.py serve --port 8765 --log /tmp/postman-native-requests.jsonl
```

On Windows, use PowerShell and an existing temporary directory.

```powershell
python scripts/release_smoke.py serve --port 8765 --log "$env:TEMP\postman-native-requests.jsonl"
```

Use `http://127.0.0.1:8765` in the app. Restart with a fresh log to repeat polling (`pending`, then `ready`).

CI tests all four CLI archives on native runners. Linux aarch64 has CLI checks only.
Each check starts its own server. Use a local build or put a downloaded archive and its
matching `SHA256SUMS` and `BUILD-INFO` in `dist/`.

```bash
cargo build --locked -p postman-cli --bin postman-g
python3 scripts/release_smoke.py cli --binary target/debug/postman-g --output target/cli-smoke.json

# On macOS
python3 scripts/release_smoke.py cli --archive dist/postman-g-macos-universal.tar.gz \
  --checksums dist/SHA256SUMS --build-info dist/BUILD-INFO-macos.txt --output dist/cli-smoke.json

# On Linux ARM64
python3 scripts/release_smoke.py cli --archive dist/postman-g-linux-aarch64.tar.gz \
  --checksums dist/SHA256SUMS --build-info dist/BUILD-INFO-linux-aarch64.txt \
  --output dist/CLI-SMOKE-linux-aarch64.json
```

Use your platform's [CLI archive](installation.md#download-prebuilt-binary) and matching build record
to verify release identity. For local Windows builds use `postman-g.exe`. All three smoke flows
use DSL v2. Check must return a nonempty `files` list with `report.success` set to
`true` for each file. Every Run request must include a passing `status == 200`
assertion in `assertions`. Expect `"success": true`, zero requests during each Check and 40 requests during Run. The matrix pairs seven methods with no body,
empty raw text, Unicode raw text, a binary file and an empty file. The echo chain adds three
requests and polling adds two.

Malformed CLI output or cleanup errors must replace any prior success with `"success": false`,
report the error and exit nonzero.
Set `POSTMAN_SMOKE_TEST_CLI` to the built executable when running `scripts/tests` to exercise
the proxy-isolation test. All 40 requests must reach the fixtures directly.

To compare exported commands with native redirects, opt in with a **cURL 8.16+** executable
built with compression support. Record its `--version` output. CI pins 8.16.0.

```bash
POSTMAN_TEST_CURL=/absolute/path/to/curl cargo test --locked --lib \
  models::curl::tests::exported_commands_match_native_redirects_with_real_curl \
  -- --ignored --nocapture
```

Expect 150 comparisons across 301, 302, 303, 307 and 308. The test checks the method and
body on both hops. Keep `--follow` where required by the [cURL redirect rules](curl.md#redirects).

## Package integrity

- [ ] [Verify downloads](installation.md#verify-a-download) against one manifest. Match the tag,
  commit and workflow attempt in each BUILD-INFO file to its `CLI-SMOKE-<platform>.json` report.
  GitHub Actions retains reports only in platform artifacts for 14 days. The publish job checks
  all four reports (`macos`, `windows`, `linux` and `linux-aarch64`), then excludes them
  from release downloads and `SHA256SUMS`.
- [ ] Install on a clean account. Verify publisher and signature where supplied, and compare
  Gatekeeper or SmartScreen warnings with the release notes.
- [ ] Launch from the OS entry point. Check version, icon, headings, UI text and monospace fonts.
  Run `--verify-runtime-assets` on the packaged executable and record that result separately.
- [ ] Exercise [desktop updates](guide.md#desktop-updates). Check the startup and manual paths.
  When a newer stable release is available, verify skip, download and unsaved-change handling
  on a separate installation so the candidate under test stays unchanged.

## Request workflow

- [ ] Send GET `/echo?tag=a&tag=b`. Edit URL, Params, Headers, Basic/Bearer auth and Body
  while focused. Verify the latest values, order and repeated keys in the log. Disable a row
  and check that it and Description notes stay local.
- [ ] Send all seven methods with None, empty Raw, Unicode text and binary files including an
  empty file. Compare bytes. Try JSON, URL encoded and multipart with the native file picker.
- [ ] Inspect status, headers and Pretty/Raw selection and copy on the loopback server; try
  `/status/500`, a closed port and timeout or Cancel on `/delay?seconds=2` and verify the editor
  remains usable. Use a compatible server (such as `https://httpbingo.org` endpoints
  `/response-headers`, `/cookies/set` and `/gzip`, or a local fixture that emits them) to verify
  duplicate response headers, cookies and compressed-response decoding.
- [ ] Import a literal cURL command. Preview and Code must send nothing. Copy the command,
  then send the imported tab. Check both hops of `/redirect/301/echo` and repeat for 302,
  303, 307 and 308. Reject incompatible `--location`, missing body-retention flags and
  bodyless custom methods with redirects. Try an explicit empty body or turn redirects off.
- [ ] Switch tabs during Send. Change environments and confirm only matching drafts rebase.
  Paste multiline text. Single-line inputs replace line breaks with spaces. Multiline fields keep them.
  Test undo, keyboard focus and native IME composition with candidate selection.
- [ ] Save, rename, restart and reopen from Home and search. Check notes, scripts, options,
  auth and inactive body drafts. Try Save, Discard changes and Cancel on tab close and Quit.
- [ ] Replay an unsaved completed send after restart. Check its exact request credentials and
  sanitized response preview. Session cookies should be gone. Delete one entry, cancel Clear,
  then clear all. Saved requests and open drafts must survive.
- [ ] Check both themes and layouts at compact and wide sizes. Resize, reset and verify preferences after restart.

## Flow editor and execution

- [ ] Create two flows, cancel a third and switch between them. Add, move and remove HTTP
  steps. Check IDs, focus, selection, undo and isolation of unfinished fields. Test narrow
  Canvas/Details, keyboard navigation, IME, dividers and collapsed or maximized Console.
- [ ] Copy a focused HTTP draft with **Add to flow** and an inactive tab via **Add step**.
  Verify literal text, headers, body and options. Reject changed sources, Form-data and scripts.
  The copy must leave the original draft and any active Send intact.
- [ ] Edit literal and expression URLs, repeated headers, typed JSON, file paths and `when`.
  Add status checks and sensitive JSONPath exports. Try invalid names, paths and status codes.
  Hints should update without rewriting references. API and loop configuration stays read-only.
- [ ] Try missing defaults, empty Text, JSON `null`, `false`, `0` and malformed overrides.
  Check override, inherited `base_url` and default precedence. Invalid overrides block Run.
  A hidden invalid definition also blocks Check, Copy YAML and writes. Fix it and check again.
- [ ] Use **Locate** from a diagnostic. Edit or reorder a step and confirm stale links stop
  navigating. Verify read-only YAML and copied source retain explicit defaults and omit overrides.
- [ ] Open the v2 [echo-chain](../tests/fixtures/flows/v2/echo-chain.http.yml) and
  [poll-status](../tests/fixtures/flows/v2/poll-status.http.yml) fixtures.
  Override `base_url` with the loopback URL for each. Check sends nothing. Run must propagate
  the UUID through GET → POST → PATCH and stop polling on the second response.
- [ ] Try Console `check`, `run` and `stop`. Cancel during a request and a polling wait.
  Later steps must not execute. Switch views and edit while running. Rerun with new inputs.
- [ ] Inspect checks, HTTP details, nested iterations, failures and typed Outputs. Verify
  sanitized copies with synthetic secrets, explicit reveal and reset on rerun. Clear logs
  and keep results. Failed or cancelled runs must not publish final outputs.
- [ ] Run against `/status/500` without checks, then require status 200. Only the assertion should fail.
- [ ] Try a v2 HTTP/SQL flow with a disposable SQLite profile. Verify missing profiles or
  unknown steps prevent traffic. Edit HTTP fields and preserve unrelated SQL and comments.
- [ ] Open malformed YAML and cancel a picker. Save to a Unicode path, Save as, Export,
  simulate an external change and try Cancel and Replace file. Check associations and edits.
  Restart and reopen via Recent flows. Overrides, results and runtime credentials stay absent.
- [ ] Close clean and modified running flows and quit with unsaved HTTP edits. Failed saves
  or Cancel keep work open. **Stop and close** waits for cleanup.

## Platform-specific checks

### macOS

- [ ] Mount the DMG, copy the app to Applications and open it. Check the zipped app too.
  For signed apps run `codesign --verify --deep --strict` on the bundle. For notarized apps
  also run `spctl --assess --type execute` on it.

### Windows

The Windows PR build and release job both run `scripts/validate_windows_installer.ps1`
against the installer in `dist/`. Run it only on a disposable Windows account. It
temporarily replaces the user `Path` and tests failed upgrades and registry rollback.

- [ ] As a standard user, record the raw user `Path` value and its type under
  `HKCU\Environment` before installing. Run the NSIS installer with `/S`. Check the Start
  menu and executable icons. For signed installers verify `Get-AuthenticodeSignature` reports `Valid`.
- [ ] Check for both `postman-gpui.exe` and `postman-g.exe` in `%LOCALAPPDATA%\Postman GPUI`.
  In a new PowerShell window, verify `(Get-Command postman-g).Source` points to that CLI.
  Run `postman-g --help` and `postman-g mcp --help`. Both must exit with code zero.
- [ ] Run the installer again with `/S`. After each install, check the directory occurs
  exactly once in the user `PATH`. Verify the machine `PATH` is unchanged.
- [ ] Run `uninstall.exe /S`. Verify the installation directory is gone and the original
  user `Path` value and type are restored, including any unexpanded `%VAR%` references.
- [ ] Repeat with a quoted, mixed-case directory ending in a backslash. Reinstall and
  uninstall must preserve the original spelling. Test an absent value, an empty value
  and a long expandable value with empty segments and entries added after installation.
- [ ] Keep the bundled MCP server running. Silent reinstall and uninstall must fail while
  keeping the files, registration and `PATH` intact. Stop the server and retry.
- [ ] Move the installation with `/S /D=C:\Test Apps\Postman GPUI\` as the last argument.
  Verify the new directory replaces the old owned entry and the old uninstaller leaves the
  new entry intact. Uninstall and restore the test account's original `PATH`.

### Linux

- [ ] Run `python3 scripts/release.py verify-appimage FILE.AppImage` with the downloaded path. Check CI ran the
  root-owned extracted AppRun as another user without changing its packaged permissions.
- [ ] Launch the executable AppImage and installed Debian desktop entry on Wayland and X11.
  Verify dependencies, icons and portal file pickers.
- [ ] After installing the Debian package, check that `dpkg-query -L postman-gpui` lists
  `/usr/bin/postman-g`, that `postman-g --help` lists `mcp`, and that `postman-g mcp --help` succeeds.
- [ ] Remove the Debian package. Verify `/usr/bin/postman-g`, `/usr/bin/postman-gpui`
  and `/usr/lib/postman-gpui` are gone.
