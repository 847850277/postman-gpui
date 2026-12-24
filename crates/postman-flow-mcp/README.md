# postman-flow-mcp

All authoring and execution tools use the shared static
[file pre-merge](../postman-flow/README.md#local-file-composition-v1-and-v2).
`includes` and step-position `include` paths in files, YAML and JSON drafts resolve
under the host's existing `--root`, with the same traversal, symlink and size limits.
Validation can return flattened canonical YAML. `create_flow` saves that document.
Use [`patch_flow`](#patch-one-original-source) to edit an existing source in place.
Diagnostics retain source files and fields. Execution policy, domain selection,
sensitivity and runtime behavior are unchanged.

This stdio MCP server lets an agent draft, validate, inspect and save versioned flow documents. It starts with execution disabled. Both the legacy HTTP v1 DSL and the composable v2 DSL use the same compilers as the headless CLI. Standard output carries MCP messages and logs go to standard error.

```sh
cargo run --locked -p postman-flow-mcp -- --root ./flows --domains http,sql
```

## Discover the agent guide

The server advertises tools and resources. A new client receives the full
[FLOW_PROTOCOL v1](FLOW_PROTOCOL.md) in `initialize.result.instructions` before
calling any tool. The guide has a budget of **40,960 UTF-8 bytes** (40 KiB). Its version
is independent of the negotiated MCP version and the Flow DSL schema version.

After initialization, send `resources/list` to find `flow://protocol`, then
request it over the same stdio session.

```json
{"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":"flow://protocol"}}
```

`result.contents[0]` has MIME type `text/markdown` and the same text as the
initial instructions, byte for byte. Only this exact URI is supported.
Discovery serves embedded text without opening workspace files, contacting
services or running flows. Use `tools/list` for full tool schemas and
`get_capabilities` for the effective host settings.

## Host configuration

| Flag | Meaning |
| --- | --- |
| `--root DIRECTORY` | Existing directory for reading and saving flow files. Defaults to the current directory. |
| `--max-steps N` | Maximum number of step definitions including nested steps. Positive integer, default 256. |
| `--domains LIST` | `http`, `sql`, `http,sql` (default), or `none`. Kernel steps remain available in v2. Version 1 requires HTTP. |
| `--datasources FILE` | Optional YAML or JSON compile catalog. Repeat to load multiple files with distinct profile names. |
| `--allow-source-read` | Permit explicit requests for original workspace YAML and enable workspace validation previews. Off by default, independent of execution. |
| `--enable-run` | Enable the execution tool together with an explicit host policy. |
| `--policy FILE` | YAML or JSON host policy for execution. Supplying either execution flag alone fails startup. |

A static catalog lets an author check datasource names, dialects, sensitivity and write permissions before a host grants database access. Its only top-level key is `datasources`. An entry requires `dialect` and accepts optional `sensitive` and `write_policy`. Credential or connection fields fail startup. For example,

```yaml
datasources:
  accounts:
    dialect: sqlite
    sensitive: true
  audit:
    dialect: mysql
    write_policy:
      insert: true
      table_allowlist: [app.audit_log]
```

With no host catalog, authoring tools check flows against their own credential-free declarations. With a policy, the host profiles supply the compile catalog. An additional static catalog restricts which profiles authors can use and must be covered by the policy. Each flow still declares its own permissions. Static validation opens zero database connections.

### Execution policy

Only the host process reads this file. Keep it and its environment variables outside the agent-writable workspace. Unknown policy fields fail startup. This example shows all configuration sections.

```yaml
# Optional subset of --domains. An empty list permits kernel operations only.
domains: [http, sql]

# Each rule names one exact ASCII hostname or IP. An empty list denies all HTTP.
http_allowlist:
  - schemes: [https]
    host: api.example.org
    # Omitted or empty ports selects the scheme default.
    allow_redirects: true
  - schemes: [http]
    host: 127.0.0.1
    ports: [8080]
    allow_redirects: false

# Only these named profiles can supply runtime connections.
datasources:
  accounts:
    dialect: sqlite
    path: data/accounts.sqlite    # Relative to this policy file
    sensitive: true              # Redact database-derived outputs
  audit:
    dialect: mysql
    url_env: AUDIT_DATABASE_URL  # Exactly one of url or url_env
    write_policy:
      insert: true
      update: false
      delete: false
      upsert: false
      table_allowlist: [app.audit_log]

# Positive integers. These values are the defaults for omitted fields.
budgets:
  max_steps: 64
  max_request_timeout_ms: 10000
  run_timeout_ms: 30000
```

All four top-level sections are optional. Omitted `domains` uses the CLI selection. Omitted `http_allowlist` and `datasources` are empty. Each HTTP rule requires a nonempty list of `http` or `https` schemes and a host. Default ports are 80 and 443 respectively. An explicit `ports` list matches exactly. The first matching rule supplies `allow_redirects`, which defaults to false.

A SQLite profile requires `path`. A MySQL profile requires a MySQL connection URL supplied by `url_env` or `url`. Both accept `sensitive` (default false) and `write_policy`. All four write switches default to false and the table list defaults to empty. Enabling writes requires exact table names and the corresponding operation. An overwriting upsert requires insert, update and upsert permission. Grant the database login only the privileges needed by its flows.

```sh
cargo run --locked -p postman-flow-mcp -- \
  --root ./flows --max-steps 100 --domains http,sql \
  --enable-run --policy /etc/postman-flow/host.yaml
```

The default `http-client` feature supplies the live RequestClient. A build with `--no-default-features` supports authoring, SQL execution and an embedding application's injected HTTP transport without OpenSSL. Injected transports pass through the same policy wrapper and must honor its single-exchange DoNotFollow setting.

### Execution boundaries

- The server checks every run's domains, recursive step budget and datasource metadata during compilation. The effective step budget is the smaller CLI or policy limit. Execution takes the resulting immutable FlowPlan. MCP arguments can supply only the flow source and its declared inputs.
- The HTTP policy checks rendered URLs immediately before each exchange. Userinfo, host overrides, file bodies and multipart file parts are rejected. The inner transport receives `DoNotFollow` on every call. A follow-enabled step and host rule can follow bounded redirects after resolving and checking each Location. Cross-origin hops drop credential and custom headers. The live client uses direct connections without a shared cookie jar. Host operators control DNS and the services behind allowlisted names.
- Each request uses the smaller positive step timeout or host cap. A zero or omitted step timeout uses the cap. A wall-clock deadline covers the run across loops, database work and HTTP calls. On expiry the server cancels the stream, briefly polls its cleanup hooks and drops remaining work. An open transaction rolls back. A previously committed transaction or completed HTTP side effect persists.
- SQL compilation checks the dialect, one-statement rule, bound parameters, mode, table and operation permissions. Document metadata only narrows the host permissions. `UPDATE` and `DELETE` require a WHERE clause. Queries enlist in a transaction by name. A write transaction specifies `mode: write` on begin and its writes. Commit and rollback carry the transaction name and default mode.
- The run result contains the outcome, flow name, version, step outcomes, inspected outputs, redacted output names and categorical diagnostics. Sensitive values appear as `[REDACTED]`. It omits raw requests, headers, driver errors and SQL text. Use sensitive inputs for credentials. Canonical YAML returned by authoring tools contains the literals supplied by its author.
- Tool file paths are relative to `--root` and end in `.http.yml`, `.http.yaml`, `.flow.yml` or `.flow.yaml`. The server rejects dot components, absolute or prefixed paths and symlinked ancestors or destinations. It validates the directory chain around directory creation and publication. Successful saves publish a complete file atomically. Replacing an existing flow via `create_flow` requires `overwrite: true`.

### Diagnose a run

`run_flow` returns a structured result even when a required input is missing.
Check `outcome` and `diagnostics` before using the outputs. Invalid source,
undeclared inputs, compilation failures and disabled execution still produce
tool errors. A run that continues after a failure can have later successful steps.

- Each step retains `id` and `outcome` and adds `kind` and `loop_path`. HTTP
  responses provide numeric `status` and `elapsed_ms`, including when a check
  fails. These fields are absent if there was no response.
- Each diagnostic retains `code`, `message`, `hint` and `location`. Use
  `location.step_id`, `step_kind` and `loop_path` to identify the invocation.
  An empty path means top level. Paths run from outermost to innermost loop.
  For example, `[{"step_id":"batch","iteration":2,"limit":3}]` identifies
  the second iteration, using the CLI's **one-based** numbering.
- `location.field` uses **zero-based** indices in the original draft or file,
  before include expansion. `location.file` identifies the entry or included
  fragment and is omitted for inline draft fields. Step IDs keep their include
  prefixes. Use `category` even when part of `code` is masked.
- Sensitive output values appear as `[REDACTED]`. A masked output name gets
  a unique key such as `[REDACTED]` or `[REDACTED 2]`, skipping existing keys.
  `redacted_outputs` lists the resulting keys whose **values** were masked.
  The stdio server suppresses legacy HTTP debug traces that can contain
  request details.

| Diagnostic category | What to inspect |
| --- | --- |
| `missing_input` | Supply `input_name` in `inputs`. The location identifies the first missing declaration. Execution has not started. |
| `assertion_mismatch` | Inspect the SQL `assertion_index` or HTTP `check_index`. Both start at zero. Each failed HTTP check has a separate diagnostic. |
| `policy_denied` | Stop and ask the host operator about the denied operation. |
| `transport` | Check the HTTP target and service availability. |
| `timeout` | Check request, loop and host deadlines. A host deadline gives `outcome: timed_out` and `code: RunTimeout`. |
| `execution` | Inspect the indicated step or flow field and its bindings. |

In the [account example](../postman-flow/examples/multi_domain/api_db_verification.flow.yaml),
an unexpected database state gives `SqlAssertion` at
`flow.steps[1].assertions[2]` on `persisted`. Check the fixture before
rerunning. A corrected run returns the public account fields and a masked
`token`. To reproduce this case with a temporary SQLite database and a
loopback HTTP server, run the following command from the repository root.

```sh
cargo test --locked -p postman-flow-mcp --test stdio run::
```

## Discover host capabilities

Call `get_capabilities` first, with `{}` or no arguments. It reads the effective settings
already held by the server. It does not open a database, send a request or scan the workspace.
The default host returns this `structuredContent`.

```json
{
  "schema_versions": [1, 2],
  "domains": ["http", "sql"],
  "execution_enabled": false,
  "source_read_enabled": false,
  "budgets": {
    "max_steps": 256,
    "run_timeout_ms": null,
    "max_request_timeout_ms": null
  },
  "file_suffixes": [".http.yml", ".http.yaml", ".flow.yml", ".flow.yaml"],
  "http_execution": "disabled",
  "datasources": {"mode": "flow_declared"}
}
```

- `domains` lists what the host can compile after applying CLI and policy restrictions.
  An empty list permits kernel steps in v2. Version 1 is available only with HTTP.
- `execution_enabled` tells you whether the host has enabled `run_flow`. The tool remains
  listed when disabled. Each run must still pass compilation and policy checks.
- `source_read_enabled` controls workspace YAML disclosure. Metadata is available in both modes.
- `max_steps` includes nested definitions and uses the smaller CLI and policy limit.
  `run_timeout_ms` is null without execution. `max_request_timeout_ms` gives the host's
  HTTP cap when execution and the HTTP domain are enabled, otherwise null.
- `http_execution` describes the built-in transport for `run_flow`. It is `disabled` when
  execution or the HTTP domain is off, `client_unavailable` in a build without `http-client`,
  `deny_all` with an empty allowlist, or `allowlist_only` when some rules are configured.
  Hostnames, ports and redirect rules stay private.
- `datasources.mode` is `disabled` without SQL, `flow_declared` when a draft can declare
  its own profiles, or `restricted` when a host catalog applies. In restricted mode,
  `profiles` maps discoverable names to compile metadata. An empty map advertises no profiles.
  `datasources.truncated` is true when a host secret or a path or connection
  string used as a profile name has been withheld.
  For example, a profile can appear as
  `"audit": {"dialect":"mysql","sensitive":true,"allowed_operations":["select","insert"]}`.
  A static catalog can narrow the runtime catalog. Writes still require an approved table
  and an explicit declaration in the flow. Runtime redaction may be stricter.
  Connection details, table lists and aliases resembling paths or protected values are omitted.

## Find and read workspace flows

1. Check `get_capabilities`. Call `list_flows` with `{}` or filters such as
   `{"directory":"orders","query":"refund","limit":10}`. The directory is
   relative to the workspace root. Search matches a case-insensitive substring
   of a relative path or flow name. Only entry suffixes in `file_suffixes`
   qualify. The list never includes YAML. Names over 1,024 UTF-8 bytes or
   containing line breaks or tabs can match a query even when omitted
   from the result. Protected names and URLs are excluded from name search.
   An omitted name sets `truncated` on both listing and reading.
2. Follow `next_offset` as `offset` with unchanged filters until it is null.
   Entries are sorted by relative path. The offset counts candidates before
   matching, so an empty page can have a continuation. Restart after filesystem
   changes. Each page defaults to 25 results and accepts 1 through 100.
3. Call `read_flow` with the selected entry, e.g. `{"path":"entry.flow.yml"}`.
   In the [split example](../postman-flow/examples/includes/entry.flow.yml),
   `includes` lists both uses of `steps.yml` and their original include sites.
   The expanded IDs `state` and `again_state` in `locations` point to the same
   `source_field` in that fragment. Include paths are workspace-relative.
4. If authorized, request `{"path":"entry.flow.yml","fragment":"steps.yml","include_source":true}`.
   Omit `fragment` for the entry. Only a file loaded through that entry can
   be selected. `source_yaml` preserves comments and line endings. For a valid
   entry, `merged_yaml` matches the canonical `validate_flow` preview.
   Keep the original sources for editing. Saving the preview would flatten them.

`source_revision` hashes the exact selected file bytes. `revision` covers the
entry path and every distinct loaded file's path and bytes, including comments.
Treat both as opaque values. If expansion fails, the include map may be
partial. The response sets `truncated: true` and `revision: null` and keeps
`source_revision` for the selected file. Reread the entry after repair.

With source access disabled, requesting YAML is a tool error.
`validate_flow` withholds canonical YAML for paths. Both `validate_flow`
and `create_flow` return `canonical_yaml: null` for drafts importing workspace
files when access is disabled or the preview contains protected host data.
The saved file still contains the complete flattened document.
Self-contained drafts still return a preview.
Grant source access only to trusted clients because comments and literal
values can be sensitive. Host configuration files are excluded from reads.

Discovery never runs the flow. Each call reads at most 8 MiB including
imports, with the loader's 2 MiB limit per file, 16 nested files and 64
total loads. Listing visits up to 4,096 directory entries, 12 directory
levels and 256 candidate flows per request. Paths and search terms are
limited to 1,024 UTF-8 bytes. A read returns up to 128 step locations and
32 diagnostics. If `truncated` is true, resume when possible, narrow the
directory or reduce the graph before relying on the result.

Inaccessible directories contribute to `inaccessible`. Unreadable, oversized
or non-UTF-8 entries have `valid: null` and `error_code: SourceUnavailable`.
Analysis limits can also leave validity unknown. Malformed entries have
`valid: false` with whatever metadata was recoverable. A missing import
points to the owning include site. Syntax errors in loaded fragments point
to the fragment itself, even if the last file exactly fits the byte allowance.

## Patch one original source

Use `patch_flow` for an existing flow. It works with execution and raw source
access disabled. Only the named entry and its already loaded files take part
in validation. A shared fragment can affect other entries too. Review those
separately before approving the write.

1. Call `read_flow` with `{"path":"entry.flow.yml"}`. Find the step in
   `locations`. Use its `file` and original `source_field` even when the
   expanded step ID has a prefix. For a fragment, read again with
   `{"path":"entry.flow.yml","fragment":"steps.yml"}`. Use all four path
   and revision fields from this last response. An incomplete expansion
   cannot be patched. A complete graph with a compilation error can be repaired.
2. For example, if the fragment's first HTTP step checks a status, send
   these arguments to `patch_flow`, substituting the two revisions.

   ```json
   {
     "path": "entry.flow.yml",
     "source_path": "steps.yml",
     "revision": "<graph revision>",
     "source_revision": "<selected file revision>",
     "operations": [
       {"op":"replace","field":"flow.steps[0].checks[0].equals","value":201}
     ]
   }
   ```

3. The dry run recomposes and compiles the entry in memory. It returns
   `applied: false`, the current revisions, the proposed `preview_revision`,
   `changes` with field coordinates and operation names, and `affected_uses`
   with each include location and prefix. For nested references, each use
   includes its `ancestors` from the entry to the immediate parent. The
   same leaf can appear under different outer prefixes. The entry has no include
   sites. Review the proposed inputs alongside this metadata. Responses omit
   old and new values, comments and raw compiler messages.
4. After approval, repeat the request with `"apply":true` and
   `"preview_revision"` copied from the dry run. The server reconstructs the
   proposal, checks every source again before atomic publication and replaces
   one existing file. On success `applied` is true, `revision` matches the
   preview and `source_revision` identifies the new file. After a conflict,
   reread, review the changes and preview again. Never retry a rejected patch
   with `create_flow`. Its canonical save would flatten the includes.

Use one spelling per physical file. Preview and apply reject multiple paths
to the same file, including hard links and case variants on case-insensitive
filesystems. Repeated imports using the same path remain supported.

Both save tools coordinate publication across MCP processes. They lock the
workspace directory on Unix. On Windows they use a lock file keyed by the
canonical workspace path in the shared temporary directory. A busy lock
aborts the write. Reread and preview again before retrying. The lock cannot
prevent an unrelated editor from writing between verification and replacement.
Avoid concurrent changes from tools that do not share the lock. On Unix a
patch preserves the file's read, write and execute bits. Creation and
canonical overwrites retain their existing permission policy.

Use 1–16 operations in order. Each sees the results of earlier operations.
`replace` needs an existing field and a JSON `value`. For `insert_step`,
supply a `step` object and a field like `flow.steps[1]`. This inserts before
index 1, or appends if the length is 1. `remove_step` takes the same field
and removes a concrete step. Indices are zero-based and can refer to nested
step lists. New values use JSON flow style. Bytes outside the edit stay intact.

The compact operations must fit in 64 KiB. The graph read and accumulated
source sizes across edits each have an 8 MiB budget. Each file is limited
to 2 MiB and the editor accepts at most 131,072 YAML or JSON events per pass.
Use ordinary YAML or JSON without aliases, anchors, explicit tags or a BOM.
Editing an include, changing the schema version, replacing a whole step list,
or deleting a subtree that would lose comments or block scalars is unsupported.
Use a smaller field or edit the file manually if the layout cannot be preserved.

Run the split-flow example and conflict tests with
`cargo test --locked -p postman-flow-mcp --test stdio patch::`.

## Focused DSL help and examples

These lookups work offline. They use embedded sources and the host compiler
without reading the workspace, opening database connections or sending requests.

| Tool and arguments | Result in `structuredContent` |
| --- | --- |
| `get_dsl_help` with `{}` | A list of `topics` with stable keys and summaries. |
| `get_dsl_help` with `{"topic":"filter"}` | One `topic` with `required_fields`, a JSON `example`, `common_mistakes`, `related_topics` and eligible `example_ids`. |
| `list_flow_examples` with `{"index":true}` | Metadata for each compatible example, omitting documents and files. |
| `list_flow_examples` with `{"query":"SQLite"}` | A filtered index. Search matches a case-insensitive substring of the ID, flow name, description, features, topics, domains or profile names. |
| `get_flow_example` with `{"id":"json_transform"}` | One index entry plus its complete `document` for validation. |

On a host with HTTP, follow `filter` to `json_transform` to see how to select
cart items before mapping them into an order. Its `topics` link back to both
`filter` and `map`. On a host with SQL and the SQLite profile `demo`, fetch
`sqlite_code` and use `{"code":"00123"}` as the run inputs to preserve the
leading zeros. The example defaults to `A17` when the input is omitted.

`required_fields` lists the fields required by the syntax shown in the
snippet. Nested fields use dotted paths. When a requirement depends on
other content, `conditional_fields` maps the field path to its condition.
APIs with parameters require `request.bindings` in v1 or `bindings` in v2.
SQL statements with placeholders require `params`.

For `sql_parameters` and `transactions`, a restricted host uses the first
profile by name visible in `get_capabilities` and its dialect. When the
catalog has no visible profiles, `example_note` identifies `db` and `sqlite`
as placeholders to replace before validation. Hosts that allow flow-declared
profiles use `db` and `sqlite` directly.

All three tools accept optional `schema_version` and `domains` filters.
Help defaults to v2. The index and single fetch accept either version by
default. Pass the entry's `schema_version` and `domains` back to help to stay
within the same scope. V1 requires HTTP alone. In v2, `domains: []` selects
only the kernel. Examples must compile with the host's domain selection,
datasource catalog and nested step budget. A narrower domain filter must
still include every domain the example uses. A topic can have no matching
examples. Unknown keys and unavailable IDs return alternatives in scope.

Topic keys include `references`, `scope`, `calc`, `loop_exports` and `includes`.
V2 adds `get`, `merge`, `map`, `filter` and `iteration_outcome`. HTTP adds
`api_bindings`, SQL adds `sql_parameters` and `transactions`, and either
domain enables `assertions`.

Check `required_profiles`, `required_inputs` and `run_requirements` before
running. The latter flags disabled execution, missing HTTP client support,
runtime profile setup, required inputs and prerequisites such as an
allowlisted target, a service fixture or provisioned tables. Discovery
cannot verify a live service, a database schema or permission to run.

The split example `includes` also returns `entry_path` and a `files` map from
workspace-relative paths to original YAML text. The entry and its companions
are limited to five files and 64 KiB of source text in total. To preserve the
nested includes, write the files in an isolated workspace and validate the
entry by path. The returned `document` is the flattened equivalent.

Calling `list_flow_examples` without arguments or with `{}` keeps the original
order and full `name`, `description`, `flow_name` and `document` records for
eligible legacy examples. Use `index: true` or any search or scope filter to
include the new examples.

## Resolve references and trace dependencies

Both tools accept exactly one of `document`, `yaml` or workspace-relative
`path`. They run the configured v1 or v2 compiler and never execute a flow.
`inspect_flow` continues to return the compact source summary.

1. Fetch `api_db_verification` with `get_flow_example`. Change the SQL binding
   at `flow.steps[1].params.id` to `{"step":"register","output":"user_id"}`.
2. Call `explain_flow` on this document. On `valid: false`, inspect the compiler
   diagnostics. For reference errors, use an expanded path from `scope_fields`
   with `resolve_scope` as the `field` argument. The result includes visible
   `candidates` even when a reference prevents full compilation.
3. Use the `register.id` candidate's `reference` in the SQL binding. Validate
   again, then call `explain_flow` with the corrected document and
   `"step_id":"persisted"`. The focused step's incoming and outgoing
   dependencies show the binding from `register` and where `verify` reads
   `persisted.name` and `persisted.state`.

Use `flow.steps[0]` before the first step, the group length to append, or
`flow.outputs` for the final scope. Nested step lists use the same convention.
Empty groups retain their input and built-in names while reporting `EmptyFlow`.
For an existing expression, pass its exact field. Step IDs, SQL text,
JSONPath selectors and literal contents are outside the expression grammar.
`collect` and `carry.from` return only body outputs in step/name syntax.
For a whole condition such as `when`, candidates compare a value with
`true`. Select an operand such as `when.eq[0]` to insert a value directly.
At a `calc` field, references are quoted symbols. An exact local name wins
over a dotted output name. A request in `apis` sees its parameters and
built-ins. Its caller supplies bindings from the caller's scope. Copy
`reference` verbatim to retain spaces, Unicode names and quoting. Escape
dots, brackets and backslashes in map keys with a backslash.

Step IDs and `field` use the expanded document. `file` and `source_field` locate
the original declaration or use in included files. Types describe static
shapes, with `unknown` for data-dependent values. Each edge goes from a
producer to a direct use. Repeated symbols in the same calculation share
one edge. Loop limits include compiler defaults. Treat `conditional` and
`possible_write` as possibilities. Invalid drafts can provide repair positions
and candidates, but cannot produce an executable graph.

The tools omit runtime values, raw headers and SQL text. API parameter
sensitivity covers all calls at the definition and each call's own bindings
on dependency edges. SQL results inherit the effective host profile's
sensitivity, including stricter runtime metadata. Legacy HTTP exports
include inspection sensitivity for credential names and sensitive steps.
These labels propagate through downstream reads, loop collections and
repeat bindings during authoring, including recoverable reference errors.
Legacy execution retains its existing explicit sensitivity rules.

A response includes up to 64 steps, 128 direct dependencies, 256 output
declarations or candidates, and 32 diagnostics. Analysis reserves up to
96 KiB for compact structured JSON, with 1 KiB per metadata string.
Use a step ID to focus before applying these limits. `truncated` also marks
omissions for host secrets, control characters, URL-like identifiers or
private datasource aliases. Source and expanded field indexes each have
a 16 MiB path budget. Literal payloads are indexed only at their root.
Static analysis separately
limits estimated work to 16 MiB of weighted data, accounting for nodes,
repeated templates, bindings and loop scopes. On `AnalysisLimit`, simplify
the draft or split up repeated calls before retrying.

## Agent workflow

Start with [host discovery](#discover-host-capabilities) to select a version, domains
and any datasource profiles. Use the returned file suffixes when choosing a path.

1. Call `get_dsl_schema` with an empty object for v2 and the active domains. Optional `domains` is a list such as `["http"]`. For the legacy DSL pass `{"schema_version":1}`. Disabled domains are rejected. `get_dsl_reference` reports the active domains and describes both DSL versions. Use [focused help and examples](#focused-dsl-help-and-examples) to look up one feature or fetch a compatible starting document.
2. Draft JSON with `schema_version` and `flow`. V2 supports `http` (inline or an `apis` binding), `sql`, `sql_transaction`, `for_each`, `repeat_until` and `iteration_outcome`. Use `literal`, `typed`, `input`, step outputs and `calc` in expression fields. SQL values belong in named or positional `params`.
3. Call `validate_flow` with exactly one of `document`, `yaml` or `path`. An invalid draft returns `valid: false`, the schema version when known, null summary and canonical YAML, and diagnostics. Each diagnostic supplies a stable code, field location, message and repair hint. YAML errors can include line and column. For example,

   ```json
   {
     "code": "SqlInterpolation",
     "location": {"field": "flow.steps[0].sql", "step_id": "lookup"},
     "message": "SQL text interpolation is forbidden",
     "hint": "replace {{...}} with :name or ? and bind its value in params"
   }
   ```

4. Revise the field and validate again. A valid result includes the summary and, when permitted, verified canonical YAML. `inspect_flow` returns a validated summary with ordered nested steps, check or assertion counts, exports, inputs and outputs. `step_count` counts top-level steps.
5. Call `create_flow` with `path`, `document` and optional `overwrite`. Compilation and a canonical round trip must succeed before a file is written.
6. On an execution-enabled host call `run_flow` with one flow source and optional `inputs`, for example `{"path":"account.flow.yaml","inputs":{"customer":"Ada"}}`. Host policy, budgets and connection details come exclusively from the server configuration.
