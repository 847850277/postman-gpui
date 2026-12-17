# Editor state and synchronization

GPUI Kit owns input behavior; the application owns request drafts and synchronization.
This contract covers edits within a running session. Cross-restart persistence is documented
in [saved requests](saved-requests.md).

## State contract

- User edits update the active `RequestViewModel` in `WorkspaceViewModel` through change events.
  Typing, deletion, cut/paste, and undo/redo must not require Enter, Tab, blur, Add, or Send to commit.
- GPUI Kit 1.0 handles grapheme boundaries and normalizes pasted line breaks to spaces in
  single-line inputs. Multiline fields retain line breaks. Request editors forward
  `InputEvent::Change` once per changed value. Subscribing to Kit's detailed edit events as
  well would double-count edits. Switching a field to read-only or disabled clears Kit's
  undo and redo history.
- Send validates the current draft and builds the request from the model. It must not read focused
  controls to recover edits that were never synchronized.
- Switching tabs or request panes restores each draft, including blank and disabled rows and
  Body, Scripts, and Tests content. Row identity must survive insertion and removal.
- Projecting model values into controls is silent: it must not emit another domain edit or create
  a feedback loop. IME composition and undo history must not leak between request contexts.
- Response views share an immutable response snapshot. Draft edits must not copy the response
  body, reformat it, or reset its selection and scroll position. JSON parsing, Pretty formatting,
  and syntax scanning run on the background executor; the owning view installs the prepared
  document into its retained Kit `EditorState`. A newer response or Pretty/Raw change supersedes
  pending work, and closing a tab releases its editor. Full-response copy uses the original body.

Flow step configuration follows the same live-edit rule, with a separate typed/source boundary:
`FlowLibrary` owns `FlowDocument`; a retained `RequestInspector` per `(FlowId, step ID)` owns
raw URL/header/body/condition buffers, stable check/export row IDs, errors, tabs, disclosures, and per-pane scroll. Valid source edits replace only
the corresponding native field. Invalid edits advance the session revision but leave its last valid
value intact. Context switches reuse the existing entities; rendering never projects source text.
Representation switches are allowed only when lossless and preserve an equivalent alternate buffer.

Status checks retain their ordered native list, including readonly kinds. Blank status removes only
that typed check; invalid source retains it. Export rows keep separate last-valid projections; native
name/JSONPath validation and duplicate reconciliation prevent another edit from claiming an invalid
row's reserved name. Row removal chooses a surviving input (or Add action) for focus. Runtime values
are never read. Export changes refresh only derived hints in cached later inspectors; their text,
composition and undo entities stay untouched, and references are never rewritten. `when` shares the
native condition wire codec and its source/depth protections. Blank removes it; invalid nonempty
source advances revision without replacing its last-valid typed expression. Only top-level inline
HTTP definitions are editable; API/loop configuration stays readonly. Whole-flow compilation is not
part of keystroke processing.

## Implementation entry points

| Owner | Responsibility |
| --- | --- |
| [Request composer](../src/app/postman_app/request_workspace/composer.rs) and its [panes](../src/app/postman_app/request_workspace/panes) | Route input events to the active draft, restore controls from the model, and dispatch Send. |
| [TableCellInput](../src/ui/components/input/table_cell_input.rs) | Retain Kit `InputState`, emit changes with stable cell identity, and skip equal-value projections to preserve selection and undo. |
| [MultilineInput](../src/ui/components/input/multiline_input.rs) | Retain Kit `TextareaState` for JSON/Raw Body, Scripts, and Tests. Forward `InputEvent::Change`; explicit model projection resets undo and composition even when text is equal. |
| [Flow Request inspector](../src/app/postman_app/flows/request_inspector.rs) | Retain per-step Kit inputs and multiline sources; emit identity-scoped edits using the shared Flow field codec, without cloning or parsing the entire document. |
| [ResponseViewer](../src/app/postman_app/request_workspace/response_panel.rs) and [ResponseBody](../src/app/postman_app/request_workspace/response_panel/body.rs) | Share response snapshots, retain each tab's Kit `EditorState`, and reject superseded background formatting results. |

Keep Kit entities and subscriptions alive in their owning view. Let Kit handle selection, IME,
clipboard, and editing history; keep request validation and draft mutations in application code.

## Body, Scripts and Tests migration (#191)

The ignored `BodyInput::with_placeholder(self, _placeholder: &str) -> Self` builder and its
repository callers were removed in [#204](https://github.com/847850277/postman-gpui/pull/204)
(`8c79b15`). [#212](https://github.com/847850277/postman-gpui/pull/212) subsequently replaced
the custom text editor with Kit `TextareaState`; Scripts and Tests now compose `MultilineInput`
directly. [#234](https://github.com/847850277/postman-gpui/pull/234) preserves caret and undo
within a request while resetting editing ownership when changing requests.

Removing the public builder was a Rust source API change despite its lack of runtime effect.
Downstream callers must remove `.with_placeholder(...)`; the absence of repository callers
does not establish downstream compatibility. Do not restore an ignored compatibility builder.
Custom placeholder text belongs on an editor that actually accepts and applies it.

The current empty-state contract is:

| Surface | Accessible editor name | Visible placeholder |
| --- | --- | --- |
| Body / JSON and Raw | `Request body` | `Enter request body…` |
| Scripts | `Pre-request script` | `Enter script…` |
| Tests | `Response tests` | `Enter script…` |

These are effective Kit placeholders, not draft values. Body / None presents the separate
`This request has no body` state. Form and file modes retain their own controls. The original
issue's expectation of unchanged pre-migration presentation is superseded by the intentional
Kit migration; it does not require restoring old copy, inner Body tabs, or the Script adapter.

### Focused acceptance — December 1, 2026

Reviewed production source: `5d400a7ea165af32707bfb7726245946c3600871`, GPUI Kit 0.7.3,
macOS 14.6 (23G80), arm64, Rust 1.97.0. No product-code change was needed for this acceptance.

The following commands passed on that source, with **62 tests passed and no failures**:

```bash
cargo test --locked -p postman-gpui --lib ui::components::input
cargo test --locked -p postman-gpui --test ui_body_modes --test ui_multiline_editors --test ui_request_panels --test ui_workspace --test ui_body_input --test ui_clipboard --test ui_keyboard
```

| Suite | Passed | Relevant contract |
| --- | ---: | --- |
| Input component unit tests | 21 | Silent projection, change forwarding, IME protocol, grapheme selection, undo and form-row identity |
| `ui_body_modes` | 7 | Independent Body modes, validation, form layout and file-selection boundaries |
| `ui_multiline_editors` | 2 | Body/Scripts/Tests newlines, focus traversal, same-request caret/undo retention and equal-valued request isolation |
| `ui_request_panels` | 3 | Pane projection, editing history, retained rows and compact presentation |
| `ui_workspace` | 12 | Active edits, independent request drafts and Scripts/Tests ownership |
| `ui_body_input` | 4 | Body clipboard/context menus, mode switching, Unicode and form editing |
| `ui_clipboard` / `ui_keyboard` | 6 / 7 | Clipboard and shortcut dispatch through real Kit controls |

Native desktop checks used a temporary host of the production `PostmanApp::with_view_model`,
Kit Root and embedded fonts, with an isolated temporary database and no installed Appearance
preference store. The window was 1200 × 800 logical pixels. Screenshots and the macOS
accessibility tree were inspected; these were development-window checks, not installed-release
or cross-platform certification.

- All four empty text surfaces matched the table in light and dark themes. Body's empty
  byte count was `0 B`; Scripts and Tests retained their distinct visible labels.
- Native typing and multiline Unicode paste replaced the placeholder. Cmd+C / Cmd+V copied
  `issue191 中文\nsecond line` from Tests to Scripts and Body through the system clipboard.
- Cmd+Z restored the empty Scripts placeholder; Cmd+Shift+Z restored the pasted content.
  Leaving Scripts for Headers and returning preserved the content and its undo history.
- In Raw Body, Cmd+X cleared the text and restored the placeholder and `0 B`; Cmd+Z restored
  the content and byte count. Clearing Tests also restored its placeholder.
- **Native Chinese IME candidate/composition verification remains unverified.** Unicode paste
  and direct key input did not establish a native candidate-window session. The passing
  `kit_ime_commits_one_undo_unit_and_projection_is_silent_even_when_equal` test exercises the
  input-handler protocol, not an OS input method.

This records the delivered removal and the current editor contract for
[#191](https://github.com/847850277/postman-gpui/issues/191), replacing the obsolete
pre-migration acceptance wording. Native IME and installed-platform acceptance remain with
[#49](https://github.com/847850277/postman-gpui/issues/49) and the
[release smoke checklist](release-smoke-test.md); physical display-scale coverage was not
measured here. Keep [#180](https://github.com/847850277/postman-gpui/issues/180) open for
ongoing maintenance. These focused results do not certify the full workspace or other platforms.

## Regression checks

| Coverage | Tests |
| --- | --- |
| Flow checks/exports/conditions, stable rows, cached hints, source isolation, and native codecs | [Inspector tests](../src/app/postman_app/flows/request_inspector/tests/definitions.rs) and [field codec tests](../crates/postman-flow/tests/field_expressions.rs) |
| Active URL, Params, Headers, JSON/Raw, URL-encoded and multipart edits reach the outgoing request | [ui_send.rs](../tests/ui_send.rs) |
| Authorization, per-tab drafts, row restoration, Scripts and Tests | [ui_workspace.rs](../tests/ui_workspace.rs) |
| Body modes, same-request caret/undo retention and request-context boundaries | [ui_body_modes.rs](../tests/ui_body_modes.rs), [ui_multiline_editors.rs](../tests/ui_multiline_editors.rs) and [ui_request_panels.rs](../tests/ui_request_panels.rs) |
| Body context menus, Unicode and clipboard round trips | [ui_body_input.rs](../tests/ui_body_input.rs) and [ui_clipboard.rs](../tests/ui_clipboard.rs) |
| Cut/paste, deletion, focus traversal and keyboard actions | [ui_keyboard.rs](../tests/ui_keyboard.rs) |
| Silent projection, IME, selection and undo boundaries | Unit tests in [TableCellInput](../src/ui/components/input/table_cell_input.rs) and [MultilineInput](../src/ui/components/input/multiline_input/tests.rs) |
| Large response reuse, background completion, Pretty/Raw races, tab lifecycle, readonly copy and scrolling | [Response panel tests](../src/app/postman_app/request_workspace/response_panel/tests.rs) and unit tests in [ResponseBody](../src/app/postman_app/request_workspace/response_panel/body.rs) |

Run from the repository root:

```bash
cargo test --locked -p postman-gpui --lib ui::components::input
cargo test --locked -p postman-gpui --lib send_command_is_built_only_from_the_view_model
cargo test --locked -p postman-gpui --lib response_panel
cargo test --locked -p postman-gpui --test ui_send --test ui_workspace --test ui_keyboard
```

The active-field scenarios send directly from the focused editor; transport assertions inspect
requests received by local HTTP fixtures. The composer unit test separately verifies that Send
uses the model. For release artifacts, also complete the installed-app
[smoke checklist](release-smoke-test.md#request-workflow); automated tests do not establish
package-level behavior on every operating system.

### Flow inputs and run parameters

A retained Inputs inspector per FlowId owns stable declaration-row IDs, name/default source,
Text/JSON modes, errors, sensitivity revelation, runtime overrides, focus and scroll state.
Only definition events update `FlowDefinition.inputs`; malformed definitions keep the last valid
row and mark the session dirty. Runtime edits and committed environment changes do not change
the document revision. Renames move an override with its row; deletion removes that binding and
new rows never reuse its identity. Existing expressions are not rewritten.

The explicit parameter-preparation boundary returns native `FlowInputs` or local errors. An
invalid enabled override or definition draft blocks preparation. Precedence is override, then
environment for declared `base_url`, then default, then missing. Null/false/zero/empty string are
present values; absence and invalid JSON are different states. JSON parsing reuses the bounded
Flow document field codec. Preparation does not compile or execute requests.

Sensitive editors are omitted from the rendered/accessibility surface until revealed. Leaving
Inputs, its view, a flow, or the Flow page conceals them while retaining source. Debug formatting
of `FlowInputs` lists names only. Defaults remain intentional document data; run overrides never
enter serialization, history, Console, or environment storage.

### Flow step structure

The Flow library owns adjacent reordering and removal by `(FlowId, step ID)`, separately from
canvas selection navigation. Successful mutations increment revision once; boundary moves,
missing targets, and cancelled dialogs do not. Reordering keeps every typed definition and
retained Kit editor intact, including invalid source, tab, scroll, composition and undo history.
All cached inspectors refresh available-variable names without modifying references.

Removal confirmation captures both IDs and revalidates the active flow before applying. Only
deleted inspectors and their owner subscriptions are released; delayed events cannot change a
replacement node. Nested loop definitions are removed as a unit. Owned layout entries are
removed while entries still used by surviving scoped IDs remain. Selection falls to the next
step, then previous, or Add step for an empty flow. Inputs overrides and Console state survive.
Session-only reserved IDs include imported/nested IDs and deleted IDs, preventing reuse by Add
step. These reservations are not DSL fields or restart persistence. Reference repair and
structural undo are outside this slice; compiler diagnostics are available through Check.

### HTTP → Flow transfer

The Flow-owned transfer dialog receives the shared HTTP model through shell events, never another
view's controls. It captures `(RequestTabId, draft_revision)` and one immutable converted request at
open/source selection. Script/Test edits participate in that revision. Confirmation revalidates the
source and destination before the Flow library performs one append with its reserved-ID allocator.
New-flow naming and conversion finish before any document or selection changes. Each dialog accepts
only one submission; Cancel/Escape and stale sources consume no Flow revisions.

`models/flow_request.rs` reuses `RequestDraft::construct`, returning typed conversion failures without
request values. TextTemplate literals preserve text exactly; no variables are inferred. Absolute
Unicode File paths copy without I/O, and timeout None becomes explicit zero to prevent destination
inheritance. Multipart, scripts, invalid HTTP(S) URLs/headers/JSON and nonrepresentable paths block
transfer. The new inspector is retained independently; other inspectors, Inputs and Console remain
owned by their existing entities. Closing the Kit dialog precedes new-editor focus so focus restoration
does not steal it. Runtime execution, persistence and HTTP history are untouched.

Regression coverage: `models::flow_request`, `flows::transfer`, Flow model tests, and
`transfer_captures_committed_ime_and_preserves_http_undo` use real codecs/runtime recording transport
and Kit controls, including a source copied during an in-flight Send.

### P5.3-1: document validation and YAML

`flows/validation.rs` is the document-only boundary. Check snapshots the active FlowId/revision,
collects every retained document draft error, then calls `compile_flow` with the document catalog
and default `CompileEnvironment`. Runtime input preparation is deliberately separate. Console
owns per-Flow transient check outcome/revision and structured navigation targets. An edit makes
its outcome stale; a revision mismatch refuses navigation. Native field indices are interpreted
only against that checked revision; local draft errors use stable row IDs. Nested diagnostics
reveal their top-level readonly owner.

`flows/yaml.rs` owns one retained Kit EditorState per Flow. Serialization happens on opening YAML
or a visible document revision change, never in render. Hidden previews refresh lazily. Identical
source does not reset editor selection/scroll. Unapplied drafts preserve the last generated text
with a stale label and disable Copy YAML; serialization failures retain an error and disable Copy.
Only FlowDocument enters `write_flow_yaml`; no runtime/environment/session state is serialized.
Both operations are synchronous document-only work, so no late asynchronous result can cross flows.

Regression coverage: `flows::validation::tests`, native Console command tests, and `ui_flows`
responsive/theme/scale matrix. Input definition recovery to the same last valid value still advances
revision, because resolving a pending draft invalidates a previous failure.

### P5.3-2: Flow files and close decisions

`flows/files` owns native pickers, background codec/file operations, recent-file metadata, and Kit
close/conflict dialogs. `FlowDraft` owns an optional file association, exact last-read/written bytes,
and saved `FlowDocument` snapshot. Semantic document comparison plus retained invalid drafts derives
dirty state; selection, Console, Check, YAML presentation and runtime overrides are independent.
Save captures its owning FlowId and document before the picker/I/O boundary; later edits stay dirty.
Save as changes the association only on success, while Export leaves the baseline untouched.

Document files are bounded to the native codec's 2 MiB limit. Replacement compares the last observed
bytes, writes/syncs a unique same-directory temporary file, rechecks, and renames. A conflict carries
the captured write and observed destination bytes into an explicit replacement decision; an additional
external change triggers another decision. This is not a cross-process lock. Recent index updates are
serialized with file commands, and index errors do not undo successful document writes. Invalid index
contents are retained for repair; only path/name metadata is stored there.

Open attempts the native codec regardless of the filename. After a parse failure, a Rust `.rs`
selection gets source-versus-document guidance; other malformed YAML keeps its structured parser
location/details. File errors use a bounded, independently scrolling alert. Failed opens never
insert a document or write recent metadata. The YAML preview reports document currency; the title
area separately reports file association and saved/unsaved state.

Flow close decisions compare the latest document and pending drafts after a completed Save. Discard
consent is scoped to FlowId/revision. Actual close removes retained inspectors, Inputs subscriptions,
YAML, Console and scrolling state; cancellation does not rebuild them. The app first obtains HTTP close
decisions, then Flow decisions. HTTP tab identities/revisions are checked again before final Quit so
late HTTP changes cannot bypass protection. Normal window close and Quit share this coordinator.

Tests live in `flows::files::{tests,storage::tests}` and `flows::inputs::tests`; existing HTTP close,
Flow Check/YAML, editor identity and geometry suites remain applicable. OS file-picker and installed
platform behavior require separate smoke verification.

### P6-1: native execution and runtime feedback

`flows/execution` owns one task per Flow and immutable compiled document/Input snapshots. It reuses
the HTTP runner's cloned RequestExecutor context (same RequestClient, cookie jar and Tokio runtime).
`execute_flow` is the only execution engine. Product default request options are captured with the
plan's step overrides; ordinary HTTP tab options and history are independent.

A bounded 64-event mailbox applies backpressure; foreground updates apply at most 32 events after
checking FlowId/run ID. RunningTask sends cancellation to an interruptible stream/send loop and aborts
on drop. Worker completion is acknowledged only after dropping the request/wait stream; terminal
cleanup removes the task and resumes pending close decisions. Window/entity teardown aborts tasks.
Run progress lives outside FlowDocument; Console holds a bounded, sanitized inspection projection. Raw errors, request/response dumps and
runtime inputs never enter it; values stay out of copied logs.

Canvas badges apply only to the captured document revision; old log/step navigation also checks it.
A rerun creates new state and cannot inherit old outputs. Mode changes retain tasks. Cmd/Ctrl+Enter
belongs to Flow canvas/library navigation; text/IME and Console keep their established key ownership.

Close/Quit first settles dirty-document decisions, then obtains stop consent scoped to each run ID,
including clean saved Flows. It stops tasks only after all required decisions and waits for worker
acknowledgements. Cancel-close and failed/cancelled Save retain tasks and drafts; late document edits
are reconsidered by the existing coordinator. Native control, controlled-transport and local HTTP
regressions live in `flows::execution::tests`, including detailed result inspection.

### P6-2: bounded run inspection

`execution::results::Results` owns a per-run tree. A row index is scoped by Flow + run ID; parent
indices distinguish repeated/nested DSL IDs. Templates retain only document identity/counts/children.
Engine events carry safe extraction `InspectionValue`s and categorical/numeric check details.
`FlowValue::inspection()` adds safe final-return inspection without changing execution bindings or CLI
report schema. Final returns commit only after worker cleanup; cancellation clears pending returns.

Nodes are shared by `Arc` and copied only on mutation; lists are virtualized. Retention is append-only
(first 2,000 observed rows), with total counts, per-node 128-check/value caps and a 2 MiB step-value budget.
Final returns retain at most 128 values. Individual projections are bounded at 16 KiB formatted JSON,
2,048 nodes/depth 32. Credential matching has a bounded budget and fails closed when exhausted.
Projection/cached JSON preparation occurs outside render. Worker observation timestamps measure body
and waits independently from UI mailbox processing. Cancelled partial intervals are labeled as observations.

Each Console session retains drilldown, per-scope selection/scroll and separate readonly Steps/Outputs
Kit editors. Streaming updates never focus them; explicit user navigation does. Escape returns to the
parent and restores result-list focus. A new run replaces the inspector; closing drops it. No result
state enters FlowDocument, serialization, persistent history or telemetry.
