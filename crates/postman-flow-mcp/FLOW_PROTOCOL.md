# FLOW_PROTOCOL v1

`postman-flow-mcp` helps you draft, check and save Flow DSL workflows and,
when authorized, run them. HTTP steps send requests, SQL steps query or
update databases, and expressions reuse inputs and earlier step outputs.
Bounded loops repeat work. Assertions check results. This guide is versioned
independently of MCP and the Flow DSL schema.

## 1. Core principles

Call `get_capabilities` before drafting. Choose a supported schema version and domains.
Validate before saving. Inspection reads a flow, saving writes a file, and
execution can change external state.

## 2. Tool selection decision table

See `tools/list` for full argument schemas. A `document` is the complete flow
as a JSON object. Use `yaml` for source text or `path` for an existing file.
Read structured results in `structuredContent` and the DSL reference in `content`.

| Situation | Recommended tool | Arguments | Next action |
| --- | --- | --- | --- |
| First connection | `get_capabilities` | Omit or pass {} | Check `schema_versions`, `domains`, `datasources` and `execution_enabled` to choose a workflow. |
| Find an existing flow | `list_flows` | Optional `directory`, `query`, `offset` (default 0), `limit` | Search relative paths and flow names. Pass `next_offset` with unchanged filters until null. |
| Locate the source to edit | `read_flow` | Entry `path`, optional `fragment`, `include_source` (default false) | Inspect `revision`, `locations`, `includes` and `diagnostics`. Check `source_read_enabled` before requesting YAML. |
| Edit an existing source | `patch_flow` | `path`, `source_path`, `revision`, `source_revision`, `operations`, `apply` (default false), optional `preview_revision` | Review `changes` and all `affected_uses`. Repeat with explicit approval, the same inputs, `apply` true and the returned `preview_revision`. |
| Choose a structure | `get_dsl_schema` | Optional `schema_version` and `domains` | Draft from `schema` and `rules`. Defaults to v2 and active domains. V1 requires HTTP alone. |
| Look up a feature | `get_dsl_help` | Optional `topic`, `schema_version` and `domains` | Omit the key to list topics. Defaults to v2 and active domains. Read the snippet and follow `topic.example_ids` to compatible flows. |
| Read the full language reference | `get_dsl_reference` | None | Check broader rules for both versions when focused help is insufficient. |
| Search for a starting flow | `list_flow_examples` | `index` (default false), optional `query`, `schema_version` and `domains` | Use `index=true` or any filter for metadata across matching versions. Pick an ID and check `run_requirements`. Omit arguments to retrieve the original full documents. |
| Fetch one example | `get_flow_example` | `id`, optional `schema_version` and `domains` | Adapt `document`. Follow `topics` back to help with the same version and domains. Preserve `files` and `entry_path` for split sources. |
| Check a draft | `validate_flow` | Exactly one of `document`, `yaml` or `path` | If `valid` is false, use `diagnostics` to repair the draft and revalidate. |
| Review without running | `inspect_flow` | Exactly one of `document`, `yaml` or `path` | Review steps, checks, inputs and outputs. |
| Repair a reference | `resolve_scope` | Exactly one of `document`, `yaml` or `path`, plus `field` | Choose a visible `reference` from `candidates`. Check its origin, sensitivity, type and conditional availability. Revalidate after editing. |
| Trace data without running | `explain_flow` | Exactly one of `document`, `yaml` or `path`, optional `step_id` | Review `steps` and `dependencies`. Focus on a step if truncated. If invalid, follow diagnostics and pass an expanded `scope_fields` entry to `resolve_scope`. |
| Save a validated draft | `create_flow` | Relative `path`, structured `document`, optional `overwrite` (default false) | Confirm `created` and keep the returned `path`. Saving flattens includes. |
| Run with permission | `run_flow` | Exactly one of `document`, `yaml` or `path`, plus declared `inputs` (default {}) | Stop if execution is disabled. Check `outcome`, `steps` and `diagnostics` before reporting success. |

## 3. Recommended workflow

For an existing workflow, check `get_capabilities`, then call `list_flows`
with a relative directory or a case-insensitive query. Pass a result's
`path` to `read_flow`. Match expanded step IDs to `file` and `source_field`
in `locations`. Follow each include occurrence and prefix separately.
Keep the entry `path` and add `fragment` to select one of its loaded files.
Record the whole graph's `revision` and the selected file's `source_revision`.
If expansion stops early, `truncated` is true and `revision` is null.
Use `source_revision` only for the selected file. Repair the import and
reread the entry before relying on a whole-graph revision.
When authorized, explicitly set `include_source` to true to read `source_yaml`
with comments and original line endings. Use `merged_yaml` only as a
validation preview. Saving it via `create_flow` would flatten the includes.

1. Check `get_capabilities` for v2 and SQL. For this example, use a host with
   `flow_declared` datasources or a SQLite profile `db` that allows `select`.
   Request `get_dsl_schema` with `{"domains":["sql"]}` and look up named
   parameters with `get_dsl_help` and `{"topic":"sql_parameters","domains":["sql"]}`.
2. Search `list_flow_examples` with `{"query":"SQLite","domains":["sql"]}`.
   If `sql_scalar` is available, fetch it with `get_flow_example` using its ID.
   Otherwise skip this example. Keep the document's datasource and output, and replace
   `flow.steps[0]` with this deliberately incomplete step.

   ```json
   {"id":"read","kind":"sql","datasource":"db","dialect":"sqlite","sql":"SELECT :n"}
   ```

3. Pass the whole document to `validate_flow`. Expect `valid` to be false
   because `:n` has no binding. Apply the repair in section 4 and validate
   again. Once valid, pass the corrected document to `inspect_flow` and
   confirm one SQL step and output `value`.
4. Save that same document with `create_flow` at `answer.flow.yml`. Stop here
   on an authoring-only host. If authorized, pass the returned `path` to
   `run_flow`. Expect `outcome` to be `succeeded` and `outputs.value` to be 42.

### Edit an existing split flow

1. Read the entry, then call `read_flow` with the same `path` and the target
   `fragment` from `locations[].file`. Omit `fragment` for the entry itself.
   Use that read's `path`, `source_path`, `revision` and `source_revision`.
   Stop if the revision is missing or the target is ambiguous.
2. Pass those four fields to `patch_flow` with an `operations` array. Use
   original `source_field` coordinates, never prefixed IDs or expanded
   indices. For a fragment whose first step checks a status, for example,
   preview the following operations.

   ```json
   [{"op":"replace","field":"flow.steps[0].checks[0].equals","value":201}]
   ```

3. Confirm `applied` is false. Check the changes and every affected include
   site and prefix in this entry. Read nested uses' `ancestors` in order
   from the entry down to the parent. On approval, resend the same request with
   `apply` true and its `preview_revision`. Keep the new revisions only after
   `applied` is true. To add or remove a step, use `insert_step` with a
   `step` object or `remove_step`, both with a field like `flow.steps[1]`.
   Insertion precedes the index. The list length appends.

## 4. Error handling and recovery

A tool error (`isError` true) can indicate bad arguments. Check the schema
and the returned message. A successful validation call can still report an
invalid draft. In the example, find the `SqlParameters` diagnostic and follow
`location.field` to `flow.steps[0].params`. Its `hint` asks for each binding
exactly once. Set that field to the following object.

```json
{"n":{"literal":42}}
```

- **Unavailable reference.** Use `resolve_scope` with the same source and an
  expanded field such as `flow.steps[1].params.id`. A step index refers to
  the insertion point before it. Use `flow.outputs` after the last step.
  Choose an expression field or insertion point. IDs, SQL text and JSONPath
  selectors cannot accept references. Copy the candidate's `reference`
  verbatim to preserve quoting and escaping. A whole condition such as
  `when` gets a comparison with `true`. Choose `when.eq[0]` for a value.
  For example, `sql_scalar` exposes `read.scalar` there even though its explicit
  exports are empty. A guarded producer can be skipped. Check fallback handling
  and trace consumers with `explain_flow` before changing an export.
- **Incomplete analysis.** A `truncated` response may omit names or locations
  protected by the host. Analysis also limits structured results to 96 KiB
  and each metadata string to 1 KiB. Focus on one step to
  review its direct dependencies. On `AnalysisLimit`, simplify large templates
  and repeated bindings. A draft with diagnostics still needs validation
  even when the editor can suggest names.
- **Missing input.** A `missing_input` diagnostic points to the declaration
  in `flow.inputs`. Supply `input_name` (for example `host`) as a key in
  `inputs` when authorized. No step ran.
- **Incomplete discovery.** Follow `next_offset` even on an empty page.
  An omitted flow name also sets `truncated`. Long or multiline names can
  match a query. Protected names cannot. Use the relative path when known.
  If `truncated` persists, narrow the directory or reduce the file graph.
  `inaccessible` counts unreadable entries or directories. A null `valid`
  means validation was unavailable. For `valid: false`, read the entry
  and follow the diagnostic file and field. A malformed fragment can
  have its own line and column. Missing imports point to the include site.
  Treat an incomplete graph as unsuitable for editing.
- **Patch rejected.** If a revision is stale or the workspace is busy,
  reread the entry and selected source, then preview again. If multiple
  paths refer to one physical file, use a single path before retrying.
  For a missing or unsupported target,
  inspect the source coordinates or stop for manual editing. Never fall
  back to overwriting with `create_flow`. It saves flattened YAML.
- **Execution failure.** Check `diagnostics` even after `on_error: continue`.
  Choose the recovery action by `category` since `code` can be partially masked.
  Match `location.step_id` and `loop_path` to a step's `id` and `loop_path`.
  Each path lists enclosing loops from outer to inner. As in the CLI,
  `iteration` starts at 1 and `limit` is the configured maximum. HTTP steps
  include `status` and `elapsed_ms` when a response arrived.
- **Failed assertion.** For `category: assertion_mismatch`, follow
  `location.file` when present and `location.field`. Fields refer to the
  original draft or file before includes are expanded. Source array indices,
  `assertion_index` (SQL) and `check_index` (HTTP) start at 0.
  For example, `flow.steps[1].assertions[2]` identifies the third assertion
  of the second step. Check the fixture and the expectation before editing.
- **Other categories.** Stop on `policy_denied` and report the restriction.
  For `transport` or `timeout`, check service availability and budgets.
  For `execution`, follow the diagnostic hint. Never assume a failed run
  had no side effects.

## 5. Execution permissions and sensitive data

Seeing `run_flow` in the tool list grants no permission. Require
`execution_enabled` and check the effective `domains` before a run.

- For SQL, check the profile's dialect and `allowed_operations`. Writes also
  require an approved table and explicit permission in the document.
- HTTP needs `http_execution` set to `allowlist_only` and an approved target.
- Respect `budgets` for nested steps, request timeouts and total run time.
- Declare credentials as sensitive inputs and supply their values at run time.
  Canonical YAML preserves literals. Keep secrets out of drafts and reports.
- Discovery is read-only and works without execution or source access.
  If `source_read_enabled` is false, omit `include_source`. Both `validate_flow`
  and `create_flow` return `canonical_yaml: null` for workspace imports in
  this mode. Check `created` and `path` to confirm a save. Never echo
  source comments, credentials or literals into a report.

## 6. Agent operating rules

Use workspace-relative paths with a suffix from `file_suffixes`. Overwrite
only with explicit approval. Preserve existing includes by editing their
source files. A flattened save can discard the original file structure.
MCP writers coordinate through a workspace lock. External editors that
ignore it can still change a file between the final check and replacement.
Avoid simultaneous edits and reread the entry if a conflict is suspected.
Never automatically retry a potentially side-effecting run. Even a timed-out
run may have sent requests or committed writes.

Reread this guide with `resources/read` and `{"uri":"flow://protocol"}`.
