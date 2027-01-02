# Postman GPUI guide

[Project overview](../README.md) · [中文指南](guide-zh.md)

From **Home**, use **HTTP** to send and inspect requests or **Flows** to chain requests,
check responses and reuse results. Switching pages preserves drafts, responses and active
runs. The desktop app and CLI contact real services during execution.

## Install

Choose a macOS, Windows or Linux package from [GitHub Releases](https://github.com/847850277/postman-gpui/releases).
On Windows, you can also [install the desktop app with WinGet](installation.md#windows).
See [installation](installation.md) for requirements, signatures, `SHA256SUMS` and the CLI.
This guide covers current source. Check the release notes and build information for your package.

### Desktop updates

The app checks GitHub for stable releases in the background at startup. In the status bar, click
**Check for updates** or **Update available** for release notes. **Skip this version** hides the startup
reminder. Manual checks still find it. Set `POSTMAN_GPUI_DISABLE_UPDATES=1` before launch to disable checks.

**Update now** verifies the download against the release's `SHA256SUMS`. Choose **Install
and restart** and resolve any unsaved changes. A writable macOS app bundle or Linux AppImage
can update in place. Windows runs the per-user NSIS installer. Outside a macOS bundle, use
**Download .app.zip** and unzip it into Applications. On Linux outside an AppImage, use
**Download .deb** and install with your package manager. **Open release** lists other formats.

## Desktop HTTP features

1. Open **Home → HTTP**, choose GET, POST, PUT, PATCH, DELETE, HEAD or OPTIONS, and enter
   an absolute URL. To try a public echo service, use `GET https://httpbingo.org/get?q=hello`.
2. Edit **Params** and **Headers**. Repeated keys are supported. Disabled rows and Description
   notes stay in the draft. Choose Basic or Bearer authentication or supply your own header.
3. Choose **Body** → None, JSON, Raw, URL encoded, Form-data or Binary. Each mode keeps its
   draft. All seven methods accept a body. An empty Raw body differs from None.
4. Set the timeout and redirect policy in **Options**. Click **Send** from the active field
   or **Cancel** during a request. Later edits leave the sent request unchanged.
5. Inspect status, headers, cookies and redirects. **Pretty** formats JSON and **Raw** wraps
   text. Copy a selection in the read-only viewer or use the toolbar for the full raw body.

**Import** previews a [POSIX cURL command](curl.md) and opens it in a new unsent tab.
**Code → Copy code** copies the effective request, including explicit credentials.

### Save, search and replay

- **Save** (Cmd/Ctrl+S) names even an unfinished request. Sending leaves edits unsaved.
  Reopen [saved requests](saved-requests.md) after restart from **Home → Saved requests** or search.
- Cmd/Ctrl+K searches open tabs, saved requests and History. Cmd/Ctrl+Shift+F opens
  **History**. Replaying a record restores the request and any response preview without
  sending. **Clear…** removes even filtered-out records after confirmation. Saved requests
  and open drafts survive. Cmd/Ctrl+/ shows shortcuts and Escape closes the top dialog.
- Drag the request/response divider, double-click to reset or press Enter for **Panel sizes**.
  Choose automatic or stacked layout. Split preferences and the rail's theme choice persist.

### Environments

HTTP and Flows share **Settings…**. Select **Create environment…** and enter a unique name
and an absolute HTTP(S) base URL with an optional path. Omit credentials, query and fragment.

Saving or switching writes `environments.json` before rebasing matching HTTP drafts. Paths,
query order and repeated keys survive. Affected requests become unsaved. Other URLs, active
sends, History and literal Flow URLs stay intact. Retry failed saves or repair and reload damaged settings.

## Native Flow editor

Use Flow DSL v2 (`schema_version: 2`) even for HTTP-only flows. Select **Flows → New flow**,
name it and choose **Add step → New HTTP request**. In the YAML preview, look for
`kind: http`, `method` and `url` on the step.

To try a complete flow, use **Open…** (Cmd/Ctrl+O) to open the
[HTTPBingo example](../crates/postman-flow/examples/flows/httpbingo_minimal.http.yml).
The first step extracts a UUID. The second reuses it in the URL and JSON body.
Check the destination before Run or override `host` for a compatible local service.

### Edit steps

Select a canvas node. In compact windows use **Choose flow** and **Canvas / Details**.
Each step retains its text, errors, selection and undo history when you switch views.

- **Request** edits the name, method, URL and headers. Literal mode keeps `{{token}}` as text.
  In Expression mode, `{"concat":[{"input":"base_url"},{"literal":"/post"}]}` builds a URL.
  Literal headers split at the first colon and retain duplicates and empty values.
  Switch back to Literal only when the conversion is lossless.
- **Body expression** accepts `none`, `json`, `json_template`, `raw`, `url_encoded` and `file`.
  For typed JSON try `{"kind":"json","value":{"literal":{"enabled":true,"count":3}}}`.
  **Run condition** accepts a `when` expression in JSON. Clear it to remove the condition.
- **Checks** adds status assertions (100–599). **Exports** names extracted values using
  paths such as `$.json.id` or `$.items[0].id`. Names must be unique within a step.
  Wildcards and filters are unsupported. Mark secret exports **Sensitive**.
- In editable HTTP flows, **Move step up/down** changes execution order. **Remove step**
  also removes nested steps after confirmation. Arrow keys change selection. Hints show
  declared inputs and preceding exports. Reordering, renaming or deleting never repairs
  references automatically. Run **Check** to find broken references.

### Copy HTTP requests into a flow

In HTTP, choose **Add to flow**, select or create a flow and click **Add and open flow**.
In Flows, use **Add step → From open HTTP requests**. Reopen the dialog if the source changes
or closes. Copying sends nothing and leaves the HTTP draft, response and active Send intact.

The step takes the effective URL, enabled headers including auth, body, timeout and redirect
settings. Template-like text stays literal. Binary requires an absolute Unicode path and
copies only the reference. Form-data, nonblank Scripts or Tests, and invalid URLs, headers
or JSON block conversion. Notes, inactive drafts and session cookies stay out of the step.

### Inputs and overrides

**Inputs → Definitions** sets names, sensitivity and defaults. Inputs without defaults are required.
Text keeps `00123` as a string. JSON preserves `null`, `false`, `0`, arrays and ordinary objects.
See the [upgrade checklist](#upgrade-http-flows-from-v1-to-v2) for the reserved `literal` and `typed` wrappers.
Hints show names only.

**Run inputs** uses a session **Override**, then the environment URL for a declared `base_url`, then the
default. **Reset** restores inheritance. Empty Text supplies an empty string. Missing required values or
invalid JSON block Run. Overrides leave the document intact. Leaving the editor hides sensitive inputs again.

### Check and readonly YAML

**Check** or Console `check` compiles the document without sending requests, querying a
database or reading body files. Missing run values and invalid overrides can still pass Check.
An invalid document edit keeps the typed text and the last valid field value. Even hidden
draft errors block Check, Run and file writes. Use **Locate** in Logs to find the field.
After editing, check again to refresh stale diagnostics.

**Canvas / YAML** previews the applied document. **Copy YAML** copies without saving. Unapplied edits mark
previews stale and disable copying. You can preview and save serializable drafts even with compiler errors.

### Multi-domain Flow files

Open a [v2 example](../crates/postman-flow/examples/multi_domain) to combine HTTP, SQL and
transactions. Use **Datasources…** to load [datasource profiles](../crates/postman-cli/README.md#datasource-profiles-and-reports)
for future runs in this session. Loading opens no connections. SQLite paths resolve relative
to the configuration file. MySQL and PostgreSQL require exactly one of `url_env` or `url`. Run requires matching profiles
with sufficient permissions before any SQL workflow starts.

The [PostgreSQL account flow](../crates/postman-flow/examples/multi_domain/accounts.flow.yaml)
binds the HTTP result as `:id::bigint`. Supply `ACCOUNTS_DATABASE_URL` through
the [host profile](../crates/postman-flow-mcp/examples/postgres.yml). Use a
least-privilege role, a trusted search path and `sslmode=require` for remote
connections. SQL rollback cannot undo HTTP requests or earlier commits.

Edit supported inline HTTP fields in the form. For SQL, transactions, anchored or complex
steps, edit the source file and reopen it. Do the same when the editor cannot reorder a step.
Unknown step kinds can be saved and exported, but block Check and Run for the entire document.

### Run, cancel and inspect results

**Run** compiles the open draft and captures its inputs and settings. Saving is optional.
Each flow can have one active run. Edits apply to the next run. Flows share HTTP session
cookies. Their steps do not create HTTP History entries. **Cancel** stops the active request
or wait and skips later steps. It cannot reverse actions already received by a server.

Cmd/Ctrl+Enter runs or cancels from the canvas or library. In **Console** it submits a
command. Use `help`, `check`, `run`, `stop`, `logs`, `steps`, `outputs` or `clear`. Up/Down recalls
commands and Tab completes a unique prefix. Clear removes logs and keeps results.

- **Logs** lists progress and diagnostics. **Succeeded** can include a non-2xx response.
  Add a status check to require a particular code, for example 200.
- **Steps** shows timings, checks, extractions and nested loop iterations. **Request** shows
  the resolved request before automatic headers, session cookies and redirects. **Response**
  shows the final response. Escape goes back. Old revisions disable **Locate**.
- **Outputs** shows typed final values. **Completed with errors** can retain declared outputs.
  Failed or cancelled runs keep partial step details without publishing final returns.
- Copies default to sanitized JSON. **Show sensitive values** reveals available originals
  for this run. **Copy original** and copying selected original text can expose secrets.
  Rerunning resets the switch. Omitted data stays unavailable. Mark custom secrets sensitive.

### Flow files and unsaved changes

- **Save** (Cmd/Ctrl+S) chooses a path on first use. **Save as…** (Cmd/Ctrl+Shift+S) changes
  the associated file. **Export…** writes a copy without changing that path or saved state.
  New HTTP drafts save as v2 YAML with a suggested `.flow.yml` suffix. The document's
  `schema_version` determines the version regardless of the filename.
- You can reopen a saved v2 draft and add, move or remove steps if the editor can reproduce
  the entire file byte for byte. Even a comment or formatting change can prevent this.
  In that case, edit supported fields in the form or change the structure in the source file.
  The form preserves unrelated YAML and comments.
- For external changes, choose **Replace file** explicitly or cancel and use **Save as…** to
  keep both versions. **Recent flows…** reopens saved paths after restart. Removing an entry
  leaves the file intact. Repair a damaged index and choose **Reload**.
- Body files are read at execution. Relative paths use the process working directory.
  Save as and Export leave those paths unchanged.
- Closing a modified request or flow, closing the window or quitting offers **Save / Discard
  changes / Cancel**. Failed saves keep drafts open. Edits during a save remain unsaved.
  Running flows also require **Stop and close**, even when saved. Cancelling keeps them running.

## Local data and privacy

[Local application data](installation.md#local-application-data) includes `requests.sqlite3`
for saved requests and `request-history.sqlite3` for completed HTTP sends. **Both are unencrypted**.
History automatically records the sent URL, query, explicit headers including Authorization,
AppToken and Cookie, body or file references and options. Cancelled requests and transport failures
are excluded. Response previews are limited and sanitized. Restarting clears the session cookie jar.

Flow YAML includes literal credentials and sensitive defaults in plaintext. It excludes
runtime overrides, resolved environment values, datasource credentials from profiles, logs
and results. `recent-flows.json` stores paths and names. Review files and copies before sharing.

## Current limitations

- The response viewer buffers text. Raw byte viewing, atomic response saving and incremental
  streaming progress are unavailable.
- Flow YAML, API and loop configuration and non-status checks are read-only in the app.
  Use the CLI or MCP server to check or run [flows with includes](../crates/postman-flow/README.md#local-file-composition-v1-and-v2).
- Files and multipart bodies are export-only in cURL interchange.
- Unsaved drafts have no autosave or crash recovery. Save before quitting.

## Flow DSL, CLI and MCP

Use [Flow DSL v2](../crates/postman-flow/README.md) for HTTP, SQL or both.
[postman-g](../crates/postman-cli/README.md) also accepts plain `.http` files. The
[editor schema](../crates/postman-flow/flow-v1.schema.json) retains its historical filename.
`schema_version: 2` selects the v2 branch. From the repository root, check all eight
[HTTP examples](../crates/postman-flow/examples/flows/) without sending requests or
configuring a database.

```sh
postman-g check crates/postman-flow/examples/flows/
```

[Install the CLI and connect a client](installation.md#connect-an-mcp-client) with
`postman-g mcp --root <DIR>`. The [stdio server](../crates/postman-flow-mcp/README.md)
offers three tools. Ask for `schema {}` to see v2 for the enabled domains, then use
`check` for offline diagnostics. Only `run` executes a flow. HTTP can reach any HTTP(S)
host by default. Use `--datasources FILE` for SQL connections, `--policy FILE` to
restrict access or `--disable-run` for authoring only.

### Upgrade HTTP flows from v1 to v2

Plan for v1 retirement in v0.1.9. Edit the YAML manually, including any loop bodies
and included fragments. The CLI has no `migrate` subcommand.
[Compare complete documents](../crates/postman-flow/README.md#upgrading-http-flows-from-v1-to-v2)
or use this checklist.

| Field | v1 | v2 |
| --- | --- | --- |
| Version | `schema_version: 1` | `schema_version: 2` |
| Inline step | `{id: ping, request: {kind: http, method: GET, url: {literal: https://httpbingo.org/get}}}` | `{id: ping, kind: http, method: GET, url: https://httpbingo.org/get}` |
| Catalog call | `request.kind: api` | Put `kind: http`, `api` and `bindings` on the step. Keep `apis.<id>.request`. |
| Loops | Bounds could be omitted. | Set `max_iterations` on both loops, plus `interval_ms` and `timeout_ms` on `repeat_until`. |
| Input defaults and overrides | `{literal: 42}` and `{typed: hi}` were ordinary objects. | V2 reserves these single-key wrappers. `{literal: 42}` becomes the integer `42`. `{typed: hi}` fails because `hi` is not a typed value. To keep the objects, use `{literal: {literal: 42}}` and `{literal: {typed: hi}}`. |
| Numbers | `calc` used `f64` and accepted numeric strings. | V2 uses Decimal arithmetic. Pass Int or Decimal to `calc`. Structured HTTP JSON sends Decimal as a string. Keep quoted IDs as strings and check response types. |
| Secrets | Explicit sensitivity flags | Keep the flags. Sensitive names, inputs and guards can also make derived outputs sensitive. |
| Built-ins | Could be overridden | Rename bindings that shadow `$timestamp`, `$timestamp_ms`, `$uuid`, `$guid` or `$randomInt`. |
| `on_error: continue` | Skipped the rest of the failed item. | Later steps in the same iteration can recover. Guard side effects with `iteration_failures`. A completed batch with failures reports `completed_with_errors`. |

Run `postman-g check` on the edited file and fix diagnostics before running it. In
[CLI JSON reports](../crates/postman-cli/README.md#flow-return-values),
`SuiteReport.schema_version` is **1** for the report format. The Flow document stays at **2**.

## Build from source

The desktop app requires **Rust 1.100+**. Both `rust-toolchain.toml` and CI pin **Rust 1.100.0**.
On Linux, install the [build dependencies](installation.md#linux) first.

The app and native tests use **GPUI Kit 1.0.0** as their only direct UI dependency. Its default
`gpui-pre` feature selects the official `gpui` and `gpui_platform` 0.3.0 crates. Keep the defaults,
import through `gpui_kit` and enable `test-support` only in dev dependencies. Upgrade both pins
and `Cargo.lock` together. Check `cargo tree --locked -d` for incompatible runtimes and use
[release verification](releasing.md#publish-a-release) to check production platform features.

Kit supplies the Root and opens windows asynchronously. Keep the task alive until it returns the
window and view. After the first draw, the app registers its quit handler and starts update checks.
From the repository root, run the app and checks below. The asset check loads embedded fonts.

```bash
cargo run --locked
cargo run --locked -- --verify-runtime-assets
cargo fmt -- --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace --all-targets --all-features
python3 -m unittest discover -s scripts/tests -v
```

The [editor checks](editor-state.md#regression-checks) include `ui_kit` for default and product icons.
See [request scenarios](../tests/cases/README.md), [Flow E2E suites](../crates/postman-flow-e2e/README.md)
and the [standalone fuzz workspace](../fuzz/README.md) for setup. The [HTML prototype](../prototypes/README.md)
simulates responses. See the [smoke checklist](release-smoke-test.md) and [changelog](../CHANGELOG.md).

## License

[MIT](../LICENSE)
