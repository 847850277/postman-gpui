# Editor state and synchronization

## State contract

GPUI Kit 1.0.0 manages text editing, selection, IME composition and undo. The application
owns request drafts, Flow documents and execution. Keep inputs and subscriptions in their
owning view so rendering a frame never overwrites an edit.

### HTTP requests and responses

- Forward `InputEvent::Change` once per changed value to the active `RequestViewModel` in
  `WorkspaceViewModel`. Also subscribing to Kit's detailed edit events would count edits twice.
  Typing, paste, cut, delete, undo and redo reach Send without Enter, Tab, blur or Add.
  Send validates a snapshot built from the model. It never polls focused controls.
- Kit handles grapheme boundaries during navigation and deletion. Single-line inputs
  replace each pasted line break with a space. Multiline editors preserve line breaks.
  Switching a field to read-only or disabled clears its undo and redo history.
- Restore the active tab's URL, auth, options, rows, body modes, Scripts and Tests when
  switching contexts. Preserve blank and disabled rows. Cell identity survives insertion
  and removal of neighboring rows.
- Projecting model text into controls must be silent. Equal table-cell values retain
  selection and undo. Reuse a multiline editor within a request. Explicitly projecting
  another request clears its undo and composition even when the text matches.
- Draft edits leave the shared immutable response and its per-tab selection and scroll
  intact. JSON formatting and highlighting run in the background. A new response or
  Pretty/Raw change invalidates pending work. Only the current generation can update
  the read-only editor. Full-body copy uses the original response text.
- Save captures editable content separately from Send. Edits during a write remain
  unsaved. See [saved requests](saved-requests.md) for persistence and close decisions.

### Flow documents and execution

- New HTTP drafts, including those created by **Add to flow**, use native Flow DSL v2
  (`schema_version: 2`). Keep `kind: http` and request fields on the step. A catalog
  call uses `api` and `bindings`. HTTP-only drafts need no datasource profiles.
- Suggest `.flow.yml` for new files. Open uses `schema_version` regardless of suffix.
  Reopen v2 as `Snapshot::HttpV2` only when all steps are editable, there are no includes
  or anchors, and the native serializer reproduces the entire file byte for byte.
  Otherwise `Snapshot::Source` permits supported field edits but disables adding,
  moving and removing steps to protect unrepresented content and formatting.
- `FlowLibrary` owns a `FlowDraft` per `FlowId`. Its snapshot includes the editable
  document and any source YAML. Patch only the edited field. Check, Run, YAML preview,
  Copy, Save and Export must use the same complete document, including read-only steps.
  Preserve unrelated source and comments when patching an opened file.
- Use the v2 branch of the [editor schema](../crates/postman-flow/flow-v1.schema.json)
  for structure and `postman-g check` for offline compiler diagnostics. See the
  [manual v1 upgrade](../crates/postman-flow/README.md#upgrading-http-flows-from-v1-to-v2)
  for differences that affect the inspector, inputs and run outcomes.
- Retain each request inspector by flow and step ID. Keep raw text, errors, scroll and
  stable check/export row IDs across switches. Valid edits update the corresponding field.
  Invalid edits advance the revision and keep the last valid value alongside the draft.
- Moving a step keeps its ID and editor. Removing it drops its subscriptions and reserves
  the ID for the session. Refresh variable hints without rewriting references or undo state.
  HTTP transfer rechecks the source tab, draft revision and destination before appending
  one independent step. Cancellation or a stale source leaves both documents unchanged.
- Input definitions belong to the document. Overrides follow their declaration row through
  renames and disappear on deletion. Overrides and environment changes leave the revision
  unchanged. Run resolves overrides, inherited `base_url` and defaults in that order.
- Check collects pending edits even in hidden inspectors, then reports compiler diagnostics.
  Only matching revisions can navigate to a field. Invalid run overrides block Run alone.
  Pending document errors block writes and Copy YAML. Mark any previous preview stale.
- Save compares the current snapshot to the saved one and accounts for pending edits.
  Verify the last observed file bytes before replacement. Save as changes the association
  on success. Export leaves it untouched. A recent-file index failure cannot undo a save.
- Each run owns a plan and input snapshot. Match events by flow and run ID. Results,
  sensitive-value visibility and Console state stay in memory. A rerun replaces results
  and resets visibility. Cancellation waits for worker cleanup before completing close.
- Normal Quit resolves modified HTTP requests and flows, then confirms stopping active
  runs. Recheck revisions before closing so later edits cannot bypass confirmation.

## Implementation entry points

| Source | Responsibility |
| --- | --- |
| [Application startup](../src/main.rs) and [Kit setup](../src/ui/kit.rs) | Await Kit's window task and initialize native test windows with the Kit Root. |
| [View models](../src/app/view_model.rs) and [composer](../src/app/postman_app/request_workspace/composer.rs) | Dispatch edits from [request panes](../src/app/postman_app/request_workspace/panes) and construct Send. |
| [TableCellInput](../src/ui/components/input/table_cell_input.rs) and [MultilineInput](../src/ui/components/input/multiline_input.rs) | Retain Kit state and apply silent projections. |
| [Response panel](../src/app/postman_app/request_workspace/response_panel.rs) and [body](../src/app/postman_app/request_workspace/response_panel/body.rs) | Own per-tab editors and discard superseded formatting. |
| [Request saves](../src/app/saved_requests.rs) and [document codec](../src/models/request_draft/document_codec.rs) | Coordinate save, reopen and close with editable snapshots. |
| [Flow model](../src/app/postman_app/flows/model.rs) and [document](../src/app/postman_app/flows/document.rs) | Track identities, revisions, editable fields and complete source. |
| [Step inspector](../src/app/postman_app/flows/request_inspector.rs) and [Inputs](../src/app/postman_app/flows/inputs.rs) | Retain drafts, validate fields and prepare run parameters. |
| [Transfer](../src/app/postman_app/flows/transfer.rs) and [conversion](../src/models/flow_request.rs) | Capture and revalidate the HTTP source before copying. |
| [Validation](../src/app/postman_app/flows/validation.rs) and [YAML](../src/app/postman_app/flows/yaml.rs) | Compile snapshots, locate diagnostics and refresh previews. |
| [Files](../src/app/postman_app/flows/files.rs), [storage](../src/app/postman_app/flows/files/storage.rs) and [close](../src/app/postman_app/flows/files/close.rs) | Handle pickers, conflicts and pending close decisions. |
| [Execution](../src/app/postman_app/flows/execution.rs) and [Console results](../src/app/postman_app/flows/console/results.rs) | Coordinate workers, cancellation, inspection and copy scope. |

## Regression checks

Use the [desktop toolchain](guide.md#build-from-source) from the repository root.
Start with input ownership, model-only Send and response races.

```bash
cargo test --locked -p postman-gpui --lib ui::components::input
cargo test --locked -p postman-gpui --lib send_command_is_built_only_from_the_view_model
cargo test --locked -p postman-gpui --lib response_panel
```

Exercise Kit icons and focus, single-line paste, multiline editing, tab isolation and persistence.

```bash
cargo test --locked -p postman-gpui --test ui_send --test ui_workspace --test ui_request_panels
cargo test --locked -p postman-gpui --test ui_body_modes --test ui_body_input --test ui_multiline_editors
cargo test --locked -p postman-gpui --test ui_kit --test ui_clipboard --test ui_keyboard --test ui_response_layout
cargo test --locked -p postman-gpui --test ui_saved_requests --test ui_environments --test ui_curl
```

Check Flow conversion, editing, file operations, execution and the shared expression codec.

```bash
cargo test --locked -p postman-gpui --lib models::flow_request
cargo test --locked -p postman-gpui --lib app::postman_app::flows
cargo test --locked -p postman-gpui --test ui_flows
cargo test --locked -p postman-flow --test field_expressions --test versioned_schema
postman-g check crates/postman-flow/examples/flows/
```

Transport tests need local loopback sockets. For native IME, file pickers and interactions
in an installed package, follow the [request workflow](release-smoke-test.md#request-workflow)
and [Flow checklist](release-smoke-test.md#flow-editor-and-execution).
