# postman-flow-mcp

All authoring and execution tools use the shared static
[file pre-merge](../postman-flow/README.md#local-file-composition-v1-and-v2).
`includes` and step-position `include` paths in files, YAML and JSON drafts resolve
under the host's existing `--root`, with the same traversal, symlink and size limits.
Validation returns flattened canonical YAML; `create_flow` saves that document.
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
- Tool file paths are relative to `--root` and end in `.http.yml`, `.http.yaml`, `.flow.yml` or `.flow.yaml`. The server rejects dot components, absolute or prefixed paths and symlinked ancestors or destinations. It validates the directory chain around directory creation and publication. Successful saves publish a complete file atomically. Replacing an existing flow requires `overwrite: true`.

## Discover host capabilities

Call `get_capabilities` first, with `{}` or no arguments. It reads the effective settings
already held by the server. It does not open a database, send a request or scan the workspace.
The default host returns this `structuredContent`.

```json
{
  "schema_versions": [1, 2],
  "domains": ["http", "sql"],
  "execution_enabled": false,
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
  For example, a profile can appear as
  `"audit": {"dialect":"mysql","sensitive":true,"allowed_operations":["select","insert"]}`.
  A static catalog can narrow the runtime catalog. Writes still require an approved table
  and an explicit declaration in the flow. Runtime redaction may be stricter.
  Connection details, table lists and aliases resembling paths or protected values are omitted.

## Agent workflow

Start with [host discovery](#discover-host-capabilities) to select a version, domains
and any datasource profiles. Use the returned file suffixes when choosing a path.

1. Call `get_dsl_schema` with an empty object for v2 and the active domains. Optional `domains` is a list such as `["http"]`. For the legacy DSL pass `{"schema_version":1}`. Disabled domains are rejected. `get_dsl_reference` reports the active domains and describes both DSL versions. `list_flow_examples` returns documents that compile within the current host scope.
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

4. Revise the field and validate again. A valid result includes the summary and verified canonical YAML. `inspect_flow` returns a validated summary with ordered nested steps, check or assertion counts, exports, inputs and outputs. `step_count` counts top-level steps.
5. Call `create_flow` with `path`, `document` and optional `overwrite`. Compilation and a canonical round trip must succeed before a file is written.
6. On an execution-enabled host call `run_flow` with one flow source and optional `inputs`, for example `{"path":"account.flow.yaml","inputs":{"customer":"Ada"}}`. Host policy, budgets and connection details come exclusively from the server configuration.
