# Postman GPUI guide

[Project overview](../README.md) · [中文指南](guide-zh.md)

Installation, desktop usage, Flow DSL, development, and current limitations.
All shell commands below assume the repository root unless noted otherwise.

## Project components

| Component | Current capabilities | Entry point |
| --- | --- | --- |
| Native desktop app | HTTP editing, local history, saved Flows and real Flow execution | `cargo run --locked` |
| Flow DSL and CLI | Compile and execute `.http` requests and `.http.yml` workflows | [postman-g](../crates/postman-cli/README.md) |
| Flow MCP server | Schema, examples, validation, inspection, and YAML generation for agents | [postman-flow-mcp](../crates/postman-flow-mcp/README.md) |
| HTML UI prototype | Separate Home, HTTP, and Flows screens with simulated responses | [Preview guide](../prototypes/README.md) |

The native app opens Home with separate HTTP and Flows destinations. Flows supports a native
library, sequential canvas, HTTP Request details with native expressions, and real Run/Cancel
with basic feedback. The CLI and Rust API use the same Flow engine.

Runnable HTTP examples use [HTTPBingo](https://httpbingo.org/) throughout the app,
prototype, and CLI/Flow guides. The HTML prototype uses local fixtures for these
examples; native and CLI requests contact the configured URL when executed.

## Desktop HTTP features

- GET, POST, PUT, PATCH, DELETE, HEAD, and OPTIONS requests
- Query parameters, custom headers, Basic/Bearer authorization, and cookies
- JSON, raw, URL-encoded, and multipart request bodies with file upload
- Redirect policy, response decompression, timeout, and cancellation controls
- Response status, headers, formatted body, and quick copy
- Multi-tab requests, global search, and replayable SQLite history
- Shared, persistent HTTP/Flows environment settings with safe request URL rebasing
- Named request saving, reopening after restart, and unsaved-change protection
- cURL import with live preview and request Code export/copy via GPUI Kit dialogs
- Cross-platform keyboard, selection, and clipboard behavior

## Install

Download the package for your operating system from
[GitHub Releases](https://github.com/847850277/postman-gpui/releases):

| Platform | Desktop package | Supported target |
| --- | --- | --- |
| macOS | Universal `.dmg` or zipped `.app` | Intel and Apple silicon, macOS 10.15.7+ |
| Windows | NSIS installer `.exe` | Windows 10+, x86_64 |
| Linux | `.AppImage` or `.deb` | x86_64, Vulkan-capable Wayland or X11 desktop |

Releases also include standalone `postman-g` CLI archives for macOS, Windows, and Linux.
See [Installation](installation.md) for CLI installation, platform requirements,
unsigned prerelease warnings, and Linux runtime packages. Verify downloads with the release's
`SHA256SUMS` file.

### Desktop updates

The desktop app checks GitHub for a stable release in the background at startup.
Select **Check for updates** or **Update available** in the status bar to read
release notes. **Skip this version** hides the startup reminder for that version.
You can still install it with a manual check. Set `POSTMAN_GPUI_DISABLE_UPDATES=1`
before launching to disable update requests.

**Update now** downloads the desktop package and checks it against the release's
`SHA256SUMS`. Choose **Install and restart** and respond to any unsaved changes
prompts. The app updates a writable macOS app bundle or Linux AppImage in place.
Windows runs the per-user NSIS installer. Outside a macOS bundle, unzip the
verified download into Applications. On Linux outside an AppImage, open the
downloaded `.deb` with your package manager or use **Open release** for other formats.

## Build from source

The desktop application requires Rust 1.100 or newer. The repository and CI pin 1.100.0
in `rust-toolchain.toml` and the workflow files.

```bash
git clone https://github.com/847850277/postman-gpui.git
cd postman-gpui
cargo run --locked
```

Linux needs the GPUI development libraries listed in the
[installation guide](installation.md#linux).

Normal startup opens **Home**, with separate **HTTP** and **Flows** destinations.
Home resumes real requests from the current session; changing pages preserves HTTP
drafts, responses, and running requests. History, search, cookies, and keyboard help
remain available. Flows supports file-backed documents and unsaved session drafts as described below.
Unsaved drafts are not restored across application restarts;
saved requests can be reopened from Home or search.

The shell defaults to light appearance; the rail's theme button switches it manually
and restores that choice on restart. Home cards stack at compact window widths;
the native minimum is 768 × 600.

The application and native tests use **GPUI Kit 1.0.0** as their only direct UI dependency.
Kit's default `gpui-pre` feature selects the official `gpui` and `gpui_platform` **0.3.0**
crates. Keep the default features, import through `gpui_kit`, and enable `test-support` only
in dev dependencies. When upgrading Kit, update both pins and `Cargo.lock`. Check
`cargo tree --locked -d` for incompatible runtimes and run the release metadata checks
to verify production platform features independently of tests.

Kit opens windows asynchronously and supplies the Root. Keep the opening task alive
until it returns the window and view. The application registers its quit handler and
starts update checks after the first draw. Run `cargo run --locked -- --verify-runtime-assets`
to check embedded fonts separately. The `ui_kit` tests verify default and product icons.

History, global search, and keyboard help now use Kit modal dialogs. History groups real
SQLite records by local date, filters method/name/URL/headers/body, and replays the stored
request and response without sending. Each row's trash button deletes only that history entry
after confirmation. Refresh retains selection; **Clear…** requires confirmation and clears all
history, including filtered-out entries. Neither operation deletes saved requests or open drafts.
Search (`Cmd/Ctrl+K`) distinguishes open tabs, saved requests, and history and supports Up/Down and Enter.
`Cmd/Ctrl+Shift+F` opens History; `Cmd/Ctrl+/` opens the native shortcut reference.
Escape closes the topmost dialog and restores focus. In-flight requests continue normally.
Use Home → HTTP to compose requests and inspect the real response. Body offers
Pretty/Raw display and text selection; the copy action preserves the received raw body.
Headers retain duplicate entries, and Cookies/redirects remain inspectable.

HTTP and Flows share an environment selector and **Settings…** dialog built with GPUI Kit.
The first run starts with no environments; **Create environment…** adds a name and an absolute
HTTP(S) base URL, optionally with a path. Names must be unique; URLs cannot contain credentials,
query parameters, or fragments. Cancel discards edits. Save changes and environment switches
commit to the local `postman-gpui/environments.json` configuration before updating matching open
request drafts. Paths, query order, repeated parameters, and other request fields are retained;
unrelated URLs, running request snapshots, and history are unchanged. A failed save retains the
draft for retry; a damaged configuration offers reload without overwriting the file.
Flows shares these settings; environment changes do not rewrite literal URLs in Flow steps. Run
`cargo test --locked --test ui_environments` for the environment interaction and transport tests.

Use the HTTP rail's **Import** action to preview a literal POSIX cURL command and create a new
unsent request tab. **Code** exports the current effective request and copies the displayed
command; **Import cURL** switches directly to the importer. Neither action executes commands
or reads files. See [cURL support and native adaptations](curl.md) for accepted flags,
file-reference export, and redirect/version requirements.

**Save** / **Cmd+S** / **Ctrl+S** stores a named request locally. Reopen it after
closing or restarting through **Home → Saved requests** or global search. Closing
modified requests offers Save, Discard changes, or Cancel; sending does not mark
a document saved. Saved documents retain explicitly entered credentials in
unencrypted local storage. See [saved requests](saved-requests.md) for the
storage contract, file references, recovery and validation.

The request/response split uses columns at an available editor width of 900 logical
pixels and stacks below it. History and search overlay the editor without changing its split.
The response toolbar
can keep a stacked layout explicitly or return to automatic layout. Drag the divider,
double-click to reset to 46%, or focus it and use arrows (2%), Shift+arrows (10%),
Home/End, and Escape to cancel a drag. Enter opens the same **Panel sizes** dialog
as the toolbar button. Each arrangement's ratio and the explicit layout preference
are saved locally; an invalid/unavailable preference file falls back to a usable session.

Params and Headers include editable Description notes, retained in the current tab's draft
and in saved request documents, and excluded from the outgoing request. History replays the effective request; it does not
persist these notes. Wide layouts show a Query String preview and an authorization shortcut
outside the Body editor. Body offers None, JSON, Raw, URL encoded, Form-data and Binary,
retaining each type's draft when switching. Its actions menu contains Request details,
Sample JSON and Clear body. Auth places its scheme selector beside the credential fields,
with both bearer tokens and passwords masked. Request tables, body editors and response
panels use Kit scrollbars for wheel, thumb-drag and track-click scrolling. Search, auth,
Options, descriptions and table cells use retained Kit inputs for selection, IME, undo
and native editing menus. JSON/Raw request bodies, pre-request scripts and tests use
Kit Textarea. Response bodies use a read-only Kit Editor with JSON highlighting, line
numbers in Pretty mode, wrapping in Raw mode, and per-request selection/scroll state.
Kit context menus support editing and copying; the toolbar copies the full raw response.

Run `cargo test --locked --test ui_shell --test ui_kit --test ui_layout --test ui_response_layout --test ui_request_panels` for navigation, in-flight
request preservation, keyboard behavior, and geometry at 960 × 640 through
1920 × 1080 in both themes. `tests/ui_visual_compare.py` compares captured HTML/native
control regions with separate color and text-antialiasing tolerances; its module
docstring describes the comparison manifest. Screenshots belong in PR evidence.

To create native packages locally, install the pinned packager and run the release helper:

```bash
cargo install cargo-packager --version 0.11.8 --locked
python3 scripts/release.py package
```

On macOS, build a universal package with:

```bash
python3 scripts/release.py package --universal-macos
```

## Native Flow editor (P5.2 — Step configuration)

**Flows → New flow** creates an empty session draft. Name validation runs in the Kit dialog;
Cancel/Escape keeps the library unchanged. Rename the active flow in its heading, filter the
library, or resume a real session flow from Home. **Add step → New HTTP request** appends and
selects a new step. The Kit inspector edits its name, method, URL, headers, and body immediately;
the step ID stays stable. Each step retains its own text, errors, selection, and undo history across
step/flow/page switches, theme changes, and resizing.

URL and **Headers · N** offer **Literal / Expression** modes. Literal URLs keep `{{...}}` as text.
Expression mode uses native JSON notation, for example
`{"concat":[{"input":"base_url"},{"literal":"/post"}]}`. Headers preserve ordered duplicates and
empty values; literal lines split at the first colon, while expression mode accepts an ordered
array of `{name, value}` text expressions. Switching back is available only for lossless literal
representations. Available variables show declared input names and exports of preceding steps,
using stable step IDs and never exposing runtime/default values.

**Body expression** accepts the native body JSON object: `none`, `json` (typed JSON expressions),
`json_template`, `raw`, `url_encoded`, or `file` (text expressions). For example,
`{"kind":"json","value":{"literal":{"enabled":true,"count":3}}}` keeps types intact.
Empty source clears a body or headers. File expressions edit only a path expression; no file is read.
Invalid source stays in its editor with a local error and counts as a session edit; the typed document
keeps the last valid field until corrected. Other fields remain editable. API references and loop
request configuration remain read-only; their names can still be edited.

The fixed **Request / Checks / Exports** tabs retain each pane's scroll position; arrows and
Home/End navigate a focused tab. **Checks** edits independent response-status cards (100–599).
Blank clears that check; malformed input keeps its last valid definition. Other native check kinds
are visible as readonly definitions in their original order. Multiple cards extend the HTML preview's
single status card to preserve native documents.

**Exports** edits ordered Name/JSONPath rows with Add/Remove and a native **Sensitive** checkbox.
Names must be nonempty and unique within the step; paths use the engine's subset, including `$`,
`$.json.id`, and `$.items[0].id`. Wildcards and filters are unsupported. Incomplete/invalid rows keep
their exact input and previous valid definition; other rows stay editable. Valid changes refresh
node badges and already-open later-step variable hints without resetting their source or undo.
Renaming/removing exports leaves existing references unchanged. Sensitivity is a definition flag;
editing does not extract or reveal response values.

**Request → Run condition** edits native `when` JSON, for example
`{"eq":[{"output":{"step":"query-status","name":"status"}},{"literal":2}]}`.
All native condition operators and typed operands are preserved; blank removes the condition and
invalid nonempty source retains the last valid value. The editor checks syntax/shape only, without
resolving references, evaluating conditions, or sending requests. API/loop configuration stays readonly.

**Inputs** opens flow-level **Run inputs / Definitions**, including an empty flow. Definitions
supports ordered input declarations, names, optional defaults, and sensitivity. No default means
required; a JSON `null` default is present. Text mode preserves literal strings (including `00123`
and `{{name}}`); JSON mode preserves numbers, booleans, null, arrays, and objects. Switching back
to Text requires a JSON string. Invalid names, duplicate names, and malformed values retain their
drafts and last valid definitions. Rename/remove updates variable-name hints without rewriting
references. Input definitions do not change step requests, checks, conditions, or outputs.

Run values use **explicit override → selected environment base URL (only declared `base_url`)
→ default → missing required input**. Enable Override to supply a session value; Reset removes
it and resumes inheritance. An enabled empty Text value is an empty string; JSON `null`, `false`,
and `0` are present values. Empty/malformed JSON is an error and blocks parameter preparation;
it never silently falls back to a stale value. Environment changes update inherited values while
preserving explicit overrides and unfinished JSON. Run values do not modify document revisions,
defaults, or environment storage, and are not saved across restart.

Sensitive values are concealed until explicitly revealed for editing. Leaving the editing context
conceals them again without discarding the draft. A sensitive **default** still belongs to the
document; the sensitivity flag is a redaction annotation, not encryption. Session overrides are
never written into the document. Run validates and captures these parameters before sending requests. File saving/exporting preserves definitions and excludes these runtime overrides. Return with
Step details or select a canvas node to resume its retained Request / Checks / Exports state.

Click a node, then use Up/Down or Home/End to navigate the sequential canvas. The library,
inspector, and Console dividers support dragging, arrows, Shift+arrows, Home/End, double-click
reset, and Enter for a numeric size dialog. Escape cancels an active drag. Preferred sizes return
when the window expands; these Flow panel preferences last for the session. At narrow widths,
**Choose flow** replaces the library and **Canvas / Details** switches the editing surface.

The inspector can grow beyond 480 logical pixels while preserving space for the canvas.
The bottom **Console** has Logs, Steps, and Outputs tabs and can collapse to its heading or
maximize within the editor. Restoring it returns to its preferred height. Logs support level
filtering, copying visible entries, clearing, and auto-scroll; scrolling back pauses follow mode.

The fixed `flow ›` input accepts `help`, `clear`, `logs`, `steps`, `outputs`, `check`, `run`, and `stop`. Enter or
Cmd/Ctrl+Enter submits; Up/Down recalls history and restores unfinished input; Tab completes a
unique prefix; Escape clears input. Each flow normally keeps up to 500 log entries and 50 commands
for the session; a complete Check report can exceed the log limit so no diagnostics are lost.
Clearing logs keeps command history and document edits. Commands never invoke a system shell.
`check` validates the current document and pending edits without sending requests. `run` starts real
execution; `stop` cancels it. Steps opens request checks, safe extractions and nested loop iterations.
Outputs shows typed final returns with explicitly scoped JSON copy.

Step details include **Move step up**, **Move step down**, and **Remove step** across all
three tabs. Moves change execution order and keep the selected step, its ID, exact unfinished
fields, and text undo history. Canvas arrow keys still navigate without reordering. First/last
move buttons are disabled at their boundaries.

Remove opens a confirmation naming the step and its ID. Cancel/Escape keeps all edits. Confirming
removes the step (and any contained loop steps), then selects the next or previous step; removing
the last step focuses Add step. Only the deleted step's editors/subscriptions/layout are discarded.
Inputs overrides and Console history are retained. IDs are not recycled within the session.
API-reference and loop nodes move as complete units; their configuration remains read-only.
References are never rewritten: moving a consumer before its producer or removing a producer can
leave invalid references. Variable hints update immediately; use Check to locate compiler diagnostics.
Structural undo/redo and drag-and-drop ordering are not implemented; text undo/redo is preserved.

### Copy HTTP requests into a flow (#228)

Use **Add to flow** beside Code/Save in HTTP. Choose an existing flow or **Create a new flow…**,
enter its name, then **Add and open flow**. Flows → **Add step** → **From open HTTP requests**
uses the same copy operation; **New HTTP request** still creates a blank step. Searchable pickers
identify flows and tabs separately even when their names match. The new step opens in Request
Details, including compact windows.

The dialog captures the current editable draft. If that source changes or closes before confirmation,
cancel and reopen it. Cancel/Escape creates nothing. A confirmed copy is independent: HTTP edits,
unsaved state, undo, responses and any in-flight Send remain intact. Existing Flow editors, Inputs
run overrides and Console history also remain intact. Transfer itself sends no requests.

The effective request follows HTTP Send construction: exact URL/query and ordered enabled headers,
including Basic/Bearer/manual Authorization and automatic Content-Type/Accept. None, JSON, Raw and
URL-encoded bodies retain their kind and bytes. Template-looking text such as `{{token}}` stays
literal. Timeout/redirect/hop settings are explicit; no-timeout remains disabled instead of inheriting
a Flow environment timeout. Binary bodies copy an absolute Unicode file reference without reading
it; relative or non-Unicode paths are rejected. This extends the browser preview, which cannot
preserve native file paths. Form-data, nonempty Scripts/Tests and invalid URLs/headers/JSON are
rejected with inline feedback. Descriptions, disabled/incomplete rows, inactive body drafts and
runtime cookies are editor/session data, retained in HTTP but not copied into the step. New checks,
exports and conditions start empty. This conversion is not a whole-flow Check or Run.

Flow documents support **Save, Save as…, Export…, Open…, and Recent flows…**. Unsaved drafts are not recovered after restart. Native Run executes through the shared Rust engine and HTTP session.
Request edits preserve conditions, checks/exports, options/auth, API catalogs, nested steps,
inputs/outputs, and layout. Local JSON shape or URL feedback does not compile or execute a flow.
Other check kinds remain readonly in the editor; the engine still executes supported definitions.

### Run, Cancel and runtime feedback

**Run** and Console `run` compile the current in-memory Flow, validate all retained document drafts,
prepare typed Inputs and capture an immutable plan/environment snapshot. Saving is not required.
Missing inputs and invalid hidden drafts block execution before any request. HTTP options use product
defaults plus the document's per-step overrides; an unrelated HTTP tab's options are not inherited.
Flows and ordinary HTTP share the transport client and cookie jar, without creating HTTP history entries
for Flow steps. File-body paths are read only during execution, relative to the process working directory.

The toolbar becomes **Cancel**; Console `stop` has the same effect. The stopping state remains until
the execution stream has dropped its active request or polling wait. Subsequent steps do not execute;
cancellation cannot undo server-side work already received. One run per Flow may be active; other Flows
retain independent sessions. Switching Home/HTTP/Flows does not interrupt a run. Editing while running
changes the next run; results from an older document revision are labeled and cannot navigate stale steps.
Cmd/Ctrl+Enter runs/cancels from the Flow canvas/library. Text fields keep their editing/IME behavior;
in Console the same shortcut submits the entered command.

Canvas/Console show step progress, response status/timing, check outcomes, loop waits/limits and terminal
status. Check results remain separate from execution results. Logs are bounded; Clear keeps results and
command history. Runtime feedback intentionally omits raw inputs, headers, bodies, output values and
potentially sensitive error payloads. Safe error categories still distinguish timeouts, network failures
and checks. Request / Response buttons in Logs open sanitized HTTP details in Steps.
Steps and Outputs provide the detailed inspection described below.

**Succeeded** means execution, configured response checks and extractions completed. It does
not imply HTTP 2xx: a response such as 400 or 404 can be an expected test result. Add a **Checks**
status assertion (for example, equals 200) to make a different status fail the step. Without
response checks, Steps explains why a non-2xx response did not fail execution. Transport errors
still fail unless an explicit error check expects them.

Closing a running Flow, including a clean saved file, requires **Stop and close** after any necessary
Save/Discard decisions. Cancel keeps it open and running; failed/cancelled saves keep it open. Confirmed
close/Quit waits for execution cleanup. Run results/overrides are session-only and never written to YAML.

### Flow files and unsaved changes

**Open… / Cmd+O / Ctrl+O** opens a native Flow YAML document (`.http.yml`, `.yml`, or `.yaml`).
Valid Flow YAML with another filename, including files saved without an extension, also opens.
Use `crates/postman-flow/examples/flows/` for executable example documents. The Rust programs in
the parent `examples/` directory are source code, not Flow documents: for example, open
`flows/httpbingo_multi_hop.http.yml`, not `httpbingo_multi_hop_chain.rs`.
The native picker currently cannot filter file types. A rejected file leaves the active draft,
unapplied edits, recent entries and source bytes intact; correct the YAML or choose another file.
Long diagnostics scroll within their own region so the editor and Console remain reachable.

**Save / Cmd+S / Ctrl+S**
writes the associated file, asking for a destination on first save. **Save as…** in the file
menu (Cmd/Ctrl+Shift+S) writes another file and associates the open Flow with it. **Export…**
writes a copy and keeps the original association and unsaved state. Save and Open do not execute
requests. The file menu and library's **Recent flows…** reopen saved locations after restarting;
opening an already-open file focuses its retained draft. Removing a recent entry does not delete
its file. The app still starts on Home.

Saving preserves the complete native document, including readonly API/loop/check fields and
explicit defaults. HTTP v1 documents use canonical YAML formatting. Multi-domain v2 documents
and documents containing unknown step kinds retain their original YAML; HTTP form edits patch
only the edited field, preserving unrelated steps, comments and formatting.
Serializable unfinished documents can be saved even when Check reports compiler diagnostics.
Unapplied invalid edits in hidden steps or Inputs block file operations; use Check to locate them.
The native codec rejects malformed, unsupported, or oversized files before they enter the editor.

The title area shows the associated path and saved/unsaved/saving state. Closing a Flow through the
file menu or Cmd/Ctrl+W, normal window closing, and Quit offer **Save / Discard changes / Cancel**
for modified documents, including HTTP requests. Save waits for completion; cancelled pickers or
failed writes keep the draft open. Edits made during a save remain unsaved. Discard leaves the last
saved file unchanged. Switching modes or Flows retains edits without prompting.

File replacement uses a temporary file in the destination directory and checks the previously read
bytes before replacement. External changes require an explicit **Replace file** decision; cancel and
use Save as to retain both versions. A file changing again requires another decision. This is conflict
detection, not a filesystem lock against simultaneous external writers. Readonly/unwritable files
and failed replacements preserve the old version and edits. Export cannot overwrite a file owned by
an open Flow; use Save or choose another destination.

YAML files contain entered credentials and sensitive defaults as **unencrypted plaintext**. The
sensitivity flag does not encrypt them. Runtime input overrides, environment values, cookies,
responses and Console logs are excluded. Body-file expressions stay references and are never read
by file operations. Relative body references retain the existing CLI/runtime meaning: relative to
the process working directory, not the YAML file's directory. Save as/Export do not rebase them;
use an absolute expression or the same working directory when running elsewhere.

`recent-flows.json` in the app's local data directory stores up to 40 recent paths/names; the YAML
files remain the source of truth. A missing recent file leaves other drafts intact. If the index is
unavailable or damaged, document files still work; restore the index and use **Recent flows → Reload**.
A successful document write stays saved even if updating this separate index fails. There is no
autosave or crash recovery; force termination and OS shutdown paths bypassing normal close/Quit
cannot preserve unsaved edits.

Run `cargo test --locked -p postman-gpui --lib app::postman_app::flows` and
`cargo test --locked --test ui_flows` for native control, document preservation, and layout checks.
The native acceptance tests use both design examples from `tests/fixtures/flows/` with a local
HTTP server, verify actual JSON request bodies, inspect results, and reopen saved documents.
Their `base_url` override is session-only. Public HTTPBingo availability is not required for these tests.

### Multi-domain Flow files

Open `schema_version: 2` files to run mixed HTTP, SQL and transaction steps through the shared
Flow compiler and executor. Supported inline HTTP expressions retain their existing forms.
SQL, transactions, loops, catalog calls, anchored HTTP definitions and expressions that cannot
be represented in those forms use a focusable readonly YAML inspector. Edit their configuration
and step order in the source file, then close and reopen it. Flow Studio does not provide a SQL
query builder or schema browser.

Use **Datasources…** below the Flow library to load a host configuration for this session:

```yaml
datasources:
  accounts:
    dialect: sqlite
    path: accounts.db
```

The format matches the [CLI datasource configuration](../crates/postman-cli/README.md).
SQLite paths are relative to the configuration file; MySQL supports `url` or `url_env`.
Write permissions must cover the document's declared policy. Loading profiles opens no
connections, leaves running snapshots unchanged, and never writes credentials into Flow files.
Check validates the full document without I/O; Run requires matching profiles before any step executes.

Steps and Outputs show generic structured values and errors, including nested iterations and
SQL failures. Copies are sanitized by default. **Show sensitive values** permits bounded local
originals and **Copy original** for this run; a new run resets the toggle. Completed-with-errors
runs retain their declared outputs. Cancel releases active transactions before reporting completion.

Unknown step kinds remain visible and can be saved/exported without dropping raw fields or tags.
Check/Run reject the whole document with diagnostics before HTTP or SQL I/O.

### Check and readonly YAML

Toolbar **Check** and Console `check` compile the same current Flow document, including its API
catalog. They never send requests, read binary files, or resolve environment values. Missing run
inputs and invalid runtime overrides do not block document validation. Unapplied Request, Checks,
Exports, and Inputs definition edits do block it, including drafts in hidden steps or tabs.

The Console shows **Not checked / Check passed / Check failed / Check stale** independently of
execution. Editing a document invalidates its result; navigation, resizing, theme changes, and
runtime overrides do not. Each Check adds a summary and every compiler/draft diagnostic to Logs. Logs retain codes, fields, and step/API locations. Activate **Locate**
with the pointer or keyboard to restore the corresponding editor, including from YAML or a
maximized Console. Nested/API diagnostics reveal their readonly owner; document-level diagnostics
show their location. Old diagnostics require a new Check after edits, so they cannot target a
reordered or deleted row. Command history remains available.

**Canvas / YAML** is also available in compact windows. The retained Kit editor supports selection,
copy, and scrolling, but cannot modify the document. **Copy YAML** copies the exact current
`write_flow_yaml` output, preserving richer DSL fields and layout. It excludes runtime overrides,
resolved environment values, logs, and results. Explicit sensitive defaults are document content
and remain in YAML; the sensitive flag is not encryption.

Compiler-invalid documents can still have valid YAML. Unapplied editor drafts instead show the
**last applied document** with a stale notice and disable Copy YAML; with no prior preview, no
source is shown. Serialization errors also disable Copy. Fix the draft to refresh the preview.
Switching views/flows retains per-Flow editor selection and scroll when the source is unchanged.
Preview and Copy never write a file or mark the session draft saved.

## Flow DSL and CLI

The UI-free runner compiles `.http` files and native `.http.yml` flows to the same `postman-flow`
plan and executes them through the shared `postman-http` / `postman-request` transport.
Unhandled transport, assertion, or loop failures produce a non-zero exit code.

Flow v1 supports ordered HTTP steps, typed inputs and outputs, JSONPath extraction, assertions,
conditional steps, bounded `for_each` / `repeat_until` loops, and reusable API definitions.
Reports preserve JSON types and redact outputs marked sensitive.
Flow v2 adds SQL steps and datasources, typed expressions (including `get`, `merge`,
`filter` and `map`), and mixed HTTP/SQL workflows. Select the protocol explicitly
with `schema_version: 1` or `schema_version: 2`; v1 continues to reject v2-only syntax.

Try the bundled API-catalog example from the repository root:

```bash
# Parse and compile without sending requests
cargo run --locked -p postman-cli -- run \
  crates/postman-flow/examples/flows/httpbingo_catalog.http.yml --check

# Execute against HTTPBingo and print a JSON report
cargo run --locked -p postman-cli -- run \
  crates/postman-flow/examples/flows/httpbingo_catalog.http.yml \
  --input client=hello --json
```

With the standalone binary installed, use `postman-g run <file-or-directory>`.
`--input` and `--var` are aliases. Directories are discovered recursively and run in sorted path
order; files in one invocation share a Cookie session.

See the [CLI reference](../crates/postman-cli/README.md), [Flow v1/v2 reference](../crates/postman-flow/README.md),
[v1 examples](../crates/postman-flow/examples/flows), and [v2 examples](../crates/postman-flow/examples/multi_domain).
The existing [flow-v1.schema.json](../crates/postman-flow/flow-v1.schema.json) URL now
serves a Draft 2020-12 union that selects v1 or v2 by `schema_version`, so editors can
use the same schema URL for both. The [HTTP adapter schema](../crates/http-flow/flow-v1.schema.json)
remains pure v1.

## MCP server for Agent-generated flows

`postman-flow-mcp` exposes the Flow v1/v2 schemas, reference, validated examples, compiler diagnostics,
inspection, and canonical YAML creation over MCP stdio. Agents submit structured JSON documents;
the server compiles them before writing and confines file access to the configured workspace root.
Execution is disabled by default. Hosts can enable `run_flow` with both `--enable-run`
and `--policy`; HTTP and SQL execution then follows the configured host policy.
`get_dsl_schema` returns a dynamic v2 schema by default, restricted to the selected
domains. `schema_version: 1` returns the pure HTTP v1 schema only when HTTP is
enabled on the server and the request selects HTTP alone (`domains: ["http"]`,
also the v1 default when omitted). Other selections and SQL-only servers
(`--domains sql`) reject the v1 request.

```bash
cargo run --locked -p postman-flow-mcp -- --root /absolute/path/to/flow-project
```

See the [MCP server reference](../crates/postman-flow-mcp/README.md) for its tools and client
configuration.

## HTML UI prototype

Run a preview server from the repository root; no frontend build or package installation is required:

```bash
python3 -m http.server 4173 --bind 127.0.0.1
```

Open the [prototype](http://127.0.0.1:4173/prototypes/request-workspace.html#home).
Home separates HTTP requests from Flows. The responsive layout defaults to light mode and offers
a dark-mode switch. The HTTP screen includes cURL import/export and environment settings; the
Flow screen includes step editing, checks, preview results, and `.http.yml` export.

Send and Run preview use local fixtures. Flow checks are partial browser-side checks, and editor
data lasts only for the page session. The prototype is not connected to the Rust runtime and does
not replace native-client E2E tests. See the [prototype guide](../prototypes/README.md) for interactions,
supported syntax, and limitations.

## Verify

```bash
cargo fmt -- --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace --all-targets --all-features
python3 -m unittest discover -s scripts/tests
```

Run the public HTTPBingo scenarios separately; they require network access:

```bash
cargo httpbingo-scenarios
```

The HTML parser/model tests require Node.js 18 or later:

```bash
node --test prototypes/curl-request.test.cjs prototypes/flow-model.test.cjs
```

See the [request scenario guide](../tests/cases/README.md) for desktop coverage and the
[Flow E2E guide](../crates/postman-flow-e2e/README.md) for service prerequisites and dedicated
Vaultwarden, Meilisearch, and Qdrant suites. Service-dependent tests need their documented setup;
a normal workspace test run alone does not establish that these suites ran.

## Current limitations

- Response bodies use a buffered text model. A byte-native response viewer, atomic response
  save-as, and incremental streaming-response progress are not yet implemented.
- Flow YAML remains readonly; non-status check editors and API/loop configuration are readonly.
  Saved documents, Run/Cancel and detailed results are available in current source. Verify the
  selected release's notes and build metadata before assuming a published package includes them.
- Request saving is explicit; unsaved drafts are not recovered after a crash or force quit.
- Native cURL import supports the documented inline subset; file-based and multipart commands
  are export-only.

## Documentation

- [Changelog](../CHANGELOG.md) and [open issues](https://github.com/847850277/postman-gpui/issues)
- [cURL import/export support](curl.md)
- [Editor state and synchronization](editor-state.md)
- [Release runbook](releasing.md)
- [Cross-platform smoke checklist](release-smoke-test.md)

## Local data and privacy

Completed requests are automatically recorded in `postman-gpui/request-history.sqlite3` under
the operating system's local application-data directory; **Save is not required for History**.
New history records retain the request captured at Send: method, exact URL/query, all explicit
headers (including Authorization, AppToken and Cookie), body/file references and request options.
Later draft edits do not modify that record. Reopening History after restart restores those values
for replay. This is local, unencrypted storage; Unix database and existing WAL files are restricted
to their owner. The runtime cookie jar is not restored, and response previews remain bounded and
sanitized. Existing V1/V2 history remains readable, but credentials removed by older versions cannot
be recovered. Cancelled requests and transport failures are not recorded.

## License

[MIT](../LICENSE)

### Inspect Steps, iterations and Outputs

Select **Steps**, then a request or loop. The breadcrumb identifies its invocation; a loop opens
one-based iterations and their child steps. Failed attempts remain failed even when `on_error: continue`
lets their parent succeed. The summary includes HTTP status/timing, limits, executed counts, terminal
reason, configured polling interval and observed wait. Observed body/wait times are measured at the
engine event consumer, not inferred from the UI refresh rate or server response duration.

Checks show their actual pass/fail result and safe kind; status and redirect checks include numeric
expected/actual values when a response exists. Other comparisons keep unsafe payloads/path/header
text out of the inspector. Failed/skipped/unexecuted requests do not invent checks or extractions.
Select a check to read its full description in the detail heading. **Locate** selects the owning
editable step; nested readonly results navigate to their top-level owner. Old-revision navigation is disabled.

Select **Request** or **Response** in a log entry or in a request's Steps results to inspect and copy
sanitized JSON. Request details contain the resolved method, URL, separate Query parameters, ordered
Headers and Body; duplicate parameter/header names are retained. The URL omits userinfo and fragments.
These are parameters passed to the transport, not a wire capture: automatic headers, cookie-jar injection
and intermediate redirect requests are not included. Response details contain the terminal HTTP status,
elapsed time, Headers and decoded Body (parsed as JSON when possible). Failed checks retain the response;
timeouts/cancellations retain the prepared request without inventing a response. Each loop invocation
keeps its own details. A new run disables links to the previous run; clearing logs keeps Steps details.

HTTP details use the same redaction rules as outputs, including sensitive exports even when a check
fails. Body previews are limited to 8 KiB before formatting. Binary/file contents and local file paths
are omitted; body size remains visible when available. Header/form/query collections are limited to
64 entries and 4 KiB. Limits omit a whole section with an explicit reason instead of showing a partial
value as complete. Request/response snapshots share a separate 2 MiB per-run retention budget,
counting both sanitized and original JSON. Each representation independently follows the 16 KiB,
2,048-node and depth-32 limits below.

HTTP details default to sanitized JSON. Turn on **Show sensitive values** to inspect original
parameter values for the current run; the heading identifies **Original**. The choice applies only
to HTTP details in that Flow's current run and resets on rerun. **Copy sanitized** always copies
the sanitized preview; **Copy original** appears while originals are shown and includes sensitive
values. Editor selection/copy follows the displayed content. The reveal action does not restore
omitted sections or capture additional transport data. When an original exceeds the inspection
limit, reveal/copy is unavailable with a reason. Originals remain in session memory only.
**Copy visible logs** still copies summaries.

Select an extraction or final output to open a native readonly JSON editor. **Copy value** copies only
that sanitized value; the Outputs toolbar copies the complete output object when all values are
available. JSON preserves `null`, `false`, `0`, empty strings and containers. Explicit **Redacted**
metadata distinguishes masking from a literal `[REDACTED]` string. A wholly sensitive value hides its
shape. Known credentials and echoes are masked even without an explicit annotation; extractions and
final outputs remain sanitized regardless of the HTTP reveal setting.

Credential names use whole words, including `access_token`, `clientSecret` and `X-API-Key`;
metadata such as `token_count` is not a credential. The standard `Access-Control-Allow-Credentials`
header is CORS policy, so its boolean value is neither masked nor registered as a secret.
Ordinary URL query parameters such as
`page` and `q` remain inspectable. Mark custom secret Inputs/Exports `sensitive: true`; arbitrary
parameter names cannot identify secrets reliably. Sensitive URL parameters and userinfo are
masked in their raw, decoded and encoded forms, including echoed values.

**Back** or Escape returns to the parent. Use Up/Down and Enter on the result list, Tab for controls,
and normal editor selection/copy in JSON. Scroll the independent list or maximize Console for more space.
Selection, list position and JSON editor state survive tab/mode/theme changes; rerunning resets them.
Clear only removes logs. Failed/cancelled runs retain partial step evidence and never publish final returns.

Inspection keeps at most 2,000 rows, 128 checks/extractions per invocation and 128 final outputs.
Safe values are limited to 16 KiB of formatted JSON, 2,048 nodes and depth 32; step values share a
2 MiB budget. Omitted rows/values and unavailable values are labeled; complete-output copy is disabled
when incomplete. Results are session-only: never saved/exported to YAML, HTTP history or telemetry.
