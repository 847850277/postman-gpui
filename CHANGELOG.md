# Changelog

All notable changes to Postman GPUI are documented in this file. The project follows
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Breaking changes for v0.1.9

- Flow Studio, the CLI, MCP and Rust APIs now require `schema_version: 2`. Flow v1
  documents stop with `UnsupportedVersion` before any HTTP or SQL step. Follow the
  [manual upgrade guide](crates/postman-flow/README.md#upgrading-http-flows-from-v1-to-v2)
  and point editors to [flow.schema.json](crates/postman-flow/flow.schema.json).
  Plain `.http` files use the same v2 runtime. The CLI JSON report stays at version 1.
  Refs #397 and #403.

## [0.1.8] - 2026-12-28

### Added

- Use PostgreSQL datasources in `sql-flow`, the CLI and the MCP server. The
  [account verification example](crates/postman-cli/README.md#postgresql-account-verification)
  binds the ID returned by an HTTP request to a SQL query and checks the saved row. Refs #365.
- Apply `map` and `filter` to [JSON objects](crates/postman-flow/examples/multi_domain/object_transform.flow.yaml)
  in Flow v2. Both visit `{key, value}` pairs in key order and return arrays. Refs #367.
- The [PowerShell installer](docs/installation.md#windows-powershell) verifies the CLI
  archive against `SHA256SUMS` on x86_64 Windows. A [Homebrew tap](docs/installation.md#homebrew)
  provides `postman-g` on macOS and x86_64 Linux. Refs #368.
- Follow the [GitHub Actions guide](docs/installation.md#github-actions) to install the
  latest stable CLI or pin a version in CI. Refs #369.
- Install the [native Linux aarch64 CLI](docs/installation.md#download-prebuilt-binary)
  and its built-in MCP server without compiling from source. Refs #370.

### Changed

- MCP clients can see that `schema` and `check` are read-only and that `run` may send
  HTTP requests or write to databases. Tool schemas now describe supported versions,
  domains and result fields. Refs #372.
- The [MCP guide](crates/postman-flow-mcp/README.md#connect-an-mcp-client) links to
  the Official MCP Registry, Glama and Awesome MCP Servers listings.

### Fixed

- Mask datasource credentials in HTTP previews, CLI reports and logs. Reports keep
  outputs distinct even when several names need redaction. Refs #365.

### Known limitations

- Full clean-install and native input checks across all supported desktops remain pending.
  See [current limitations](docs/guide.md#current-limitations) for editor and response viewer limits.

## [0.1.7] - 2026-12-24

### Added

- [Connect an MCP client](docs/installation.md#connect-an-mcp-client) with `postman-g mcp`.
  The macOS, Windows and Linux CLI archives include the stdio server. The standalone
  `postman-flow-mcp` binary still accepts the same flags. Refs #362, #363.
- Read the active domains, step limit and execution settings in the MCP initialization
  instructions or the `flow://protocol` resource.
- Try six [Flow MCP examples](crates/postman-flow-mcp/README.md#run-the-examples) covering
  HTTP, SQLite, transactions, includes and legacy v1 flows. Offline tests compare the
  documented calls and results with the server. Release smoke tests verify MCP tool discovery.
- Follow the [cursor pagination example](crates/postman-cli/examples/cursor-pagination.http)
  to reuse the latest cursor across requests. An offline test checks all three pages. Refs #355.
- Regression tests cover method and body changes across chained redirects. Documentation
  checks now cover local links and headings in crate READMEs. Refs #354, #356.

### Changed

- The MCP server now exposes only `schema`, `check` and `run`. Update clients to use
  these names and edit Flow files locally. The server leaves source files untouched.
  `check` no longer returns flattened YAML. It reports a compact summary on success
  or source locations and repair hints on failure.
- **MCP `run` now permits HTTP(S) requests by default**, including requests to local services.
  Add `--disable-run` for authoring only. Use `--datasources FILE` for SQL connections
  or `--policy FILE` to restrict access. Existing `--enable-run --policy FILE` setups still work.
- macOS CI uses Intel runners for pushes and pull requests and runs native Apple Silicon
  checks nightly. Cargo build caches are separate per job and architecture. Nightly Flow
  fuzzing now starts at 01:00 UTC.

### Fixed

- Report a missing value for `--root`, `--datasource` or `--datasources` when the next
  argument is another recognized CLI flag. Refs #352.
- Reject `.http` header and body assertions that omit whitespace between `contains`
  and the expected value. Refs #353.

### Known limitations

- Full clean-install and native input checks across all supported desktops remain pending.
  See [current limitations](docs/guide.md#current-limitations) for editor and response viewer limits.

## [0.1.6] - 2026-12-22

### Fixed

- Keep trailing comments and directives out of the request body in `.http` files.
  CLI path errors now list all five supported file extensions. Refs #318, #321.
- Preserve repeated and empty response headers when the colon is followed by a tab
  or no space. Keep additional colons in the header value. Refs #316.
- Redact sensitive SQL exports and their aliases in previews and mask error details
  when a step with private outputs fails. Refs #325.
- Report the correct source file and field for included Flow steps with dotted IDs
  or escaped keys. Refs #324.
- Preserve floating-point literals when reading and writing HTTP bodies and conditions.
  Reject generated Flow YAML that exceeds the reader's nesting limit. Refs #307, #323.

### Changed

- Upgraded the desktop app to GPUI Kit 1.0.0 and official GPUI 0.3.0. Pasting into a
  single-line field now replaces line breaks with spaces. Desktop builds require
  Rust 1.100 or newer. Refs #305.
- CLI smoke reports are now available in GitHub Actions artifacts only. Release downloads
  still include the installers, CLI archives, build metadata and checksums.

### Added

- Try the [standalone SQLite example](crates/postman-flow/examples/multi_domain/sqlite_code.flow.yaml)
  to pass a code such as `00123` through a SQL query without losing its leading zeros. Refs #327.
- Run [Flow fuzz tests](fuzz/README.md) locally or on demand in GitHub Actions. Coverage
  includes expressions, JSONPath, file includes, SQL policies and redaction. Refs #297, #329.

### Known limitations

- Full clean-install and native input checks across all supported desktops remain pending.
  See [current limitations](docs/guide.md#current-limitations) for editor and response viewer limits.

## [0.1.5] - 2026-12-15

### Added

- Combine HTTP requests, SQL queries and transactions in Flow v2. Run workflows with
  SQLite or MySQL datasource profiles in the CLI and desktop Flow Studio. Existing HTTP
  flows can keep `schema_version: 1`. Refs #274–#277, #279.
- Read nested JSON fields with `get`, combine objects with `merge`, and transform arrays
  with `filter` and `map` in Flow v2. Refs #292–#294.
- Split flows across local YAML files. The CLI and MCP server resolve includes within
  the configured root. Preview the combined file with `postman-g check --print-merged`.
  Refs #287, #293.
- Get domain-specific schemas and compiler diagnostics from the Flow MCP server.
  Execution stays disabled unless the host supplies both `--enable-run` and `--policy`.
  Refs #278.
- Check for stable desktop updates at startup or from the status bar. Review release notes,
  skip a version or verify and install a download. Set `POSTMAN_GPUI_DISABLE_UPDATES=1`
  to disable update requests. Refs #265, #296.

### Fixed

- Match the filenames in `SHA256SUMS` to the GitHub downloads, including the macOS DMG.

### Known limitations

- Flow Studio shows SQL and transaction steps as read-only YAML. Use the CLI or MCP
  server to check or run files that use includes.
- In-place replacement requires a writable macOS app bundle or Linux AppImage. Windows
  uses the installer. See [desktop updates](docs/guide.md#desktop-updates) for other formats.
- Full clean-install and native input checks across all supported desktops remain pending.

## [0.1.4] - 2026-11-24

### Fixed

- Send explicitly configured request bodies with all seven HTTP methods, including GET,
  DELETE, HEAD and OPTIONS. Preserve the distinction between no body and an explicit empty
  body, including file-backed bodies. Refs #260.
- Reject cURL import/export when redirect behavior cannot preserve a bodyless custom method;
  explain how to use an explicit empty body or disable redirect following. Refs #264.
- Pin CLI installation to one release tag, verify downloaded archives against that release's
  checksums, and restrict source fallback to missing platform assets. Refs #262, #263.
- Update `cookie` to 0.18.3 and `url` to 2.5.9 to address RUSTSEC-2026-0594 and
  RUSTSEC-2026-0592; update `form_urlencoded` to the patch version required by `url`.

### Added

- Publish verified CLI smoke reports for macOS, Windows and Linux alongside package build
  metadata and checksums. Checks cover all method/body combinations and two example Flows,
  isolate local fixtures from proxy settings, and reject mismatched package metadata. Refs #264.

### Known limitations

- Full installed-desktop acceptance across Linux Wayland/X11, Windows, Intel macOS and Apple
  Silicon macOS remains pending in #261; automated CLI reports do not establish native UI,
  input-method or clean-install acceptance.
- Existing response-viewer, Flow editing and cURL import limitations remain documented in
  [the guide](docs/guide.md#current-limitations) and [cURL support](docs/curl.md).

## [0.1.3] - 2026-11-06

### Fixed

- Widen the Flow inspector's default width to keep long step URLs and the end caret visible
  while editing. Refs #258.
- Restore Quit from the application menu after opening another Flow from a focused editor,
  preserving Save / Discard / Cancel protection for unsaved changes.

## [0.1.2] - 2026-10-23

### Fixed

- Automatically retain sent Authorization, AppToken and other request headers, exact query
  parameters, body and options in History so replay works after restart without explicit Save.
  V3 snapshots preserve complete requests while keeping response previews sanitized and older
  snapshots readable. Restrict Unix history database and WAL file permissions to their owner.
- Update the locked `rustls-webpki` dependency to 0.103.16 to fix certificate verification
  accepting distrusted intermediates (RUSTSEC-2026-0382).

### Changed

- Use GPUI Kit as the application's only direct UI framework dependency, including native
  test and font-verification APIs. Release validation checks resolved platform features
  without requiring separate GPUI or platform declarations.

## [0.1.1] - 2026-10-20

### Added

- Inspect bounded request and response parameters from Flow Logs and Steps, including method,
  URL, query, headers, body, response status and timing. The default view and copy actions redact
  sensitive values; explicitly revealing original HTTP details is limited to the current run.

### Fixed

- Avoid redacting ordinary credential-related field names, short query values, and the CORS
  `Access-Control-Allow-Credentials` header. Correctly handle padded Basic credentials and
  percent-encoded URL credentials while retaining sensitive-value masking.
- Preserve existing Flow file permissions when saving, give step URLs their own editor row,
  and report Linux file-picker D-Bus/portal failures with actionable guidance.
- Normalize Windows signing metadata with LF, CRLF or a UTF-8 BOM before publishing release notes.
- Align the workspace and lockfile versions with the release tag, and validate release tests
  and CI metadata against the current package version instead of assuming `0.1.0`.

### Clarified

- HTTP status codes are validated by explicit Flow checks; receiving a non-2xx response alone
  does not fail a step without a corresponding check.

## [0.1.0] - 2026-10-19

### Added

- Tag-driven releases use the existing release tooling directly, with package jobs pinned to
  the validated source commit. Build metadata records the tag, commit, workflow attempt and
  signing status. Both final and prerelease packages may be unsigned, with explicit release-note
  disclosure. Complete artifacts and checksums are required; published assets are never overwritten.
- Native Flow Run/Cancel from the toolbar and Console, with immutable document/input/environment
  snapshots, real HTTP execution, request/poll cancellation, and running-flow close protection.
- Detailed Steps/check/extraction and typed Outputs inspection, scoped nested loop iterations,
  partial failure evidence, revision-aware navigation, bounded retention and sensitive-value redaction.

- Native GPUI Kit Flow Save/Save as, Export copy, Open and durable recent-file reopening, with
  complete YAML document preservation and explicit external-file conflict handling. Hidden invalid
  drafts block writes; runtime overrides remain session-only and edits during saving remain unsaved.
- Flow saved/unsaved state and Save/Discard/Cancel protection coordinated with HTTP requests on
  normal window close/Quit. File, picker and index failures preserve existing documents and edits.

- Native Flow Check through the toolbar and Console, using the real compiler and all retained
  document draft errors. Per-Flow results become stale after edits; keyboard/pointer diagnostic
  links restore the owning editor and reject outdated locations.
- Retained GPUI Kit readonly YAML preview and Copy YAML, including compact windows. Native
  serialization preserves the complete document; pending edits and codec failures disable Copy,
  and runtime/environment values stay outside the preview.


- GPUI Kit HTTP Add to flow and Add step from open requests, with searchable destinations,
  inline new-flow naming, immutable source validation, and independent step copies. Conversion
  preserves effective request bytes, auth and options, including native file references; unsupported
  multipart/scripts fail before mutation. Compact layouts open Request Details after insertion.

- GPUI Kit Flow step ordering and removal: adjacent up/down controls, explicit removal
  confirmation, neighbor selection and focus restoration, and non-recycled session step IDs.
  Surviving editors retain drafts and undo; variable hints refresh without rewriting references.
  The HTML prototype includes the matching confirmation and compact inspector action bar.

- GPUI Kit Flow Inputs definitions and session run parameters: typed defaults, sensitivity,
  explicit override/reset, environment inheritance, retained invalid drafts, and live variable
  hints. Runtime edits remain separate from the document; parameter preparation blocks invalid
  values. The HTML Inputs prototype now includes both definition and run-parameter views.

- GPUI Kit Flow Checks/Exports tabs and a retained Run condition editor. Edit ordered status
  checks, export names/JSONPaths/sensitivity, and native conditions with local validation and
  last-valid definitions. Stable row identities preserve unfinished text and undo; valid export
  changes refresh cached later-step hints without rewriting references. Other check kinds and
  API/loop configuration remain readonly. Inspector tabs stay visible while content scrolls.

- GPUI Kit Flow Request details with literal/expression URLs, collapsible ordered headers,
  available-variable hints, and native body JSON editing. Per-step buffers retain invalid drafts,
  local errors, focus, and undo while the document keeps the last valid field.
- Shared field-expression codecs reuse Flow v1 wire types, including strict unknown-field
  rejection for explicit `none` bodies.

- Native Flow library, sequential canvas, and HTTP step inspector using
  GPUI Kit. Create, rename, filter, append steps, and resume drafts from Home without losing edits.
- Responsive Flow library/inspector/results panels with pointer and keyboard resizing. Compact
  windows use a flow picker and Canvas/Details switching; the minimum window is now 768 × 600.
- Native Flow Console with Logs/Steps/Outputs, bounded per-flow command history, level filtering,
  copy/clear, auto-scroll, and collapse/maximize/restore. Local commands use retained GPUI Kit
  controls; `check`, `run` and `stop` use the native compiler and execution engine.
- Flow inspectors can expand beyond the former 480px cap while keeping the canvas usable.

- Native GPUI request workspace with multi-tab isolation and keyboard-first editing.
- HTTP methods, query parameters, custom headers, cookies, Basic/Bearer authorization, and request
  bodies including JSON, raw, URL-encoded, and multipart file upload.
- Redirect policy, response decompression, timeout, cancellation, status/header inspection, body
  formatting, and quick copy.
- Local SQLite request history with redaction, persistence recovery, search, and complete-request
  replay.
- HTTPBingo application E2E scenarios and deterministic local request/UI regression suites.
- Embedded static Inter UI weights and JetBrains Mono for consistent rendering on clean macOS,
  Windows, and Linux installations.
- Reproducible macOS, Windows, and Linux packaging and tag-driven GitHub Releases.

### Changed

- `BodyInput::form_data_entry_count` now reads the form editor's rows directly instead of
  maintaining a duplicate count. This changes the public Rust signature from
  `form_data_entry_count(&self)` to `form_data_entry_count(&self, cx: &gpui::App)`.
  Rust callers must migrate `input.form_data_entry_count()` to
  `input.form_data_entry_count(cx)` using their current GPUI application context; this is
  a source-breaking change for consumers of the UI library. Both workspace callers have
  been migrated. Disabled and blank editor rows still count, and application behavior
  and persisted data formats are unchanged. Refs #190, #180.

### Fixed

- Bound Flow file errors and short Console/empty-canvas scrolling, retain the full command bar,
  and keep file/execution actions reachable in compact windows. Explain Rust-source selections
  at Open Flow while preserving valid YAML filename variants and parser details.
- Strip credentials on same-port HTTPS-to-HTTP redirects, count redirect hops correctly, retain
  CLI overrides of nested file variables, and enforce loop deadlines around unlimited requests.

- Preserve response bytes before character decoding so binary and non-UTF-8 response sizes
  remain accurate in the response panel and History. Binary responses show a placeholder;
  Save as writes the original body bytes, including when the active response changes.
- Keep the full OPTIONS method visible in Flow request selectors and their dropdown menus.

### Limitations

- Unsaved Flow drafts, runtime overrides, execution results and Flow panel sizes remain
  session-only. Saved/exported documents reopen without losing readonly native DSL fields.
- Non-status check editors and API/loop configuration remain readonly; YAML is a readonly preview.
  General DAG editing, parallel scheduling and crash recovery are separate work.
- P7-1 establishes development-build acceptance. Candidate/platform installation, native OS input
  methods and release acceptance remain tracked in #249, #148 and #49. Signing is optional.
- Binary and range responses do not yet have a byte-native viewer.
- Streaming responses do not yet expose incremental progress or stream cancellation semantics.
- Unsigned packages can trigger macOS Gatekeeper or Windows SmartScreen warnings. Optional
  signing credentials are documented in `docs/releasing.md`.

## [0.1.0-rc.4] - 2026-10-13

### Added

- Home with separate HTTP and Flows destinations, matching the HTML design baseline. HTTP
  drafts, responses, and running requests survive navigation between screens.
- Named request saving in local SQLite storage, reopening from Home and search after restart,
  and Save / Discard / Cancel protection when closing modified requests or quitting.
- Shared, persistent environment management with URL rebasing that preserves request paths,
  query parameters, and unrelated URLs.
- Native cURL import with live preview and request-code export/copy. Runnable examples use
  HTTPBingo consistently.
- History and global search dialogs, single-entry history deletion, and confirmation before
  clearing all history.

### Changed

- Rebuilt the HTTP request and response surfaces with GPUI Kit 0.7.3 and GPUI 0.3.9, including
  retained inputs, dialogs, menus, scrollbars, and persistent light/dark appearance.
- Added responsive request/response splitting, pointer and keyboard resizing, a panel-size
  dialog, and saved layout preferences.
- Aligned Params, Headers, Body, and Auth with the prototype. Body supports None, JSON, Raw,
  URL encoded, Form-data, and Binary while retaining each type's draft.
- Replaced custom Body, Scripts, and Tests editors with Kit Textarea, and the response body
  with a read-only Kit Editor. Pretty mode provides JSON highlighting and line numbers; Raw
  mode wraps text. Selection and scrolling are retained per request.
- Removed superseded custom input, text-layout, selection, and scrollbar implementations.

### Fixed

- Anchored response scrollbars to the visible viewport when resizing and switching layouts.
- Corrected request-table scrolling in constrained editor heights.
- Pinned the Vaultwarden E2E service image to the tested API baseline.

### Known limitations

- The native Flows destination does not yet provide a visual editor or execution UI. Flow DSL
  checking and execution remain available through the CLI.
- Saving is explicit. Unsaved drafts are not recovered after a crash or force quit. Saved
  requests retain explicitly entered credentials in unencrypted local storage; History
  redaction is independent.
- cURL import supports the documented inline subset. File-based and multipart commands are
  export-only; see [cURL support](docs/curl.md).
- Response bodies remain buffered text; byte-native viewing, atomic save-as, and incremental
  streaming progress are not implemented.
- Unsigned candidate packages can trigger macOS Gatekeeper or Windows SmartScreen warnings.

[Unreleased]: https://github.com/847850277/postman-gpui/compare/v0.1.8...HEAD
[0.1.8]: https://github.com/847850277/postman-gpui/compare/v0.1.7...v0.1.8
[0.1.7]: https://github.com/847850277/postman-gpui/compare/v0.1.6...v0.1.7
[0.1.6]: https://github.com/847850277/postman-gpui/compare/v0.1.5...v0.1.6
[0.1.1]: https://github.com/847850277/postman-gpui/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/847850277/postman-gpui/compare/v0.1.0-rc.4...v0.1.0
[0.1.0-rc.4]: https://github.com/847850277/postman-gpui/compare/v0.1.0-rc.3...v0.1.0-rc.4
