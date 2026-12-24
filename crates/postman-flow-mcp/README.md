# postman-flow-mcp

This stdio server exposes three tools for YAML flows. It calls the same Rust
library as [postman-g](../postman-cli/README.md) for compilation, input binding
and execution. The MCP client needs only the server executable.

| Tool | Arguments | Result |
| --- | --- | --- |
| `schema` | `{}` for v2, `{"schema_version":1}` for legacy HTTP, or `{"domains":["sql"]}` for a v2 subset | JSON Schema and usage rules for the selected domains |
| `check` | `{"path":"account.flow.yml"}` | `valid`, a summary with version, name and step count, or diagnostics with source locations and repair hints |
| `run` | `{"path":"account.flow.yml","inputs":{"customer":"Ada"}}` | Outcome, step results, outputs and diagnostics |

Edit files in your editor. Both `check` and `run` take exactly one of `path`,
`yaml` (full YAML text) or `document` (a complete JSON object). Both resolve
[local includes](../postman-flow/README.md#local-file-composition-v1-and-v2)
under `--root` and leave the source files untouched. Only `run` accepts runtime
`inputs`. It can have external effects.

**HTTP runs by default.** When a client calls `run`, requests can reach any
HTTP or HTTPS address reachable from the host, including local services.
Use `--policy FILE` to restrict targets or `--disable-run` to disable execution.
Starting the server and validating flows never send requests.

```sh
cargo run --locked -p postman-flow-mcp -- --root ./flows
```

## Connect an MCP client

Build once with `cargo build --locked -p postman-flow-mcp`. For clients using
`mcpServers`, replace both paths below with absolute paths on the host.

```json
{
  "mcpServers": {
    "postman-flow": {
      "command": "/path/to/postman-gpui/target/debug/postman-flow-mcp",
      "args": ["--root", "/path/to/project/autotest/e2e"]
    }
  }
}
```

The server sends its workflow, active domains, step limit and execution status in
`initialize.instructions`. Clients can read the same text again with
`resources/read` and `{"uri":"flow://protocol"}`. Each tool also describes its
usage in `tools/list`.

## Host configuration

| Flag | Meaning |
| --- | --- |
| `--root DIRECTORY` | Existing directory for reading and saving flow files. Defaults to the current directory. |
| `--max-steps N` | Maximum number of step definitions including nested steps. Positive integer, default 256. |
| `--domains LIST` | `http`, `sql`, `http,sql` (default), or `none`. Kernel steps remain available in v2. Version 1 requires HTTP. |
| `--datasources FILE` | SQL connections or compile-time metadata in YAML or JSON. Repeat for distinct profile names. |
| `--policy FILE` | Optional host restrictions, SQL connections and budgets. HTTP requires an explicit matching rule in this mode. |
| `--disable-run` | Disable `run` while keeping `schema` and `check` available. |

Existing `--enable-run --policy FILE` configurations still work. The legacy
`--enable-run` flag is redundant and conflicts with `--disable-run`.

### Run SQL

Add `--datasources /path/to/datasources.yml` to the server arguments.
Use the same host profiles as the CLI. Keep connection files outside the flow
workspace and declare only the profile name, dialect and permissions in the flow.

```yaml
datasources:
  accounts:
    dialect: sqlite
    path: data/accounts.sqlite  # Relative to this file
  audit:
    dialect: mysql
    url_env: AUDIT_DATABASE_URL
```

SQL defaults to read-only. A profile containing just `dialect` and optional
`sensitive` or `write_policy` supports offline validation only. With no catalog,
`check` uses the flow's own declarations. Missing connections stop a
run before the first step, including any HTTP calls.

When using `--policy`, put all connections in that file. An additional
`--datasources` file may only narrow the policy's catalog with metadata.

### Execution policy

Without a policy, the server limits a flow to 256 step definitions by default,
each request to 10 seconds and the entire run to 30 seconds. A policy can
restrict the domains, destinations and budgets. Keep it outside the agent-writable
workspace. Unknown policy fields fail startup.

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
  --policy /etc/postman-flow/host.yaml
```

The default `http-client` feature supplies the live RequestClient. A build with `--no-default-features` supports authoring, SQL execution and an embedding application's injected HTTP transport without OpenSSL. Injected transports pass through the same policy wrapper and must honor its single-exchange DoNotFollow setting.

### Execution boundaries

- The server checks every run's domains, recursive step budget and datasource metadata during compilation. The effective step budget is the smaller CLI or policy limit. Execution takes the resulting immutable FlowPlan. MCP arguments can supply only the flow source and its declared inputs.
- The server checks each rendered URL before the exchange. Userinfo, host overrides, file bodies and multipart file parts are rejected. A follow-enabled step can follow bounded redirects after checking each destination. With a policy, the matching rule must also allow redirects. Cross-origin hops drop credential and custom headers. The live client uses direct connections without a shared cookie jar.
- Each request uses the smaller positive step timeout or host cap. A zero or omitted step timeout uses the cap. A wall-clock deadline covers the run across loops, database work and HTTP calls. On expiry the server cancels the stream, briefly polls its cleanup hooks and drops remaining work. An open transaction rolls back. A previously committed transaction or completed HTTP side effect persists.
- SQL compilation checks the dialect, one-statement rule, bound parameters, mode, table and operation permissions. Document metadata only narrows the host permissions. `UPDATE` and `DELETE` require a WHERE clause. Queries enlist in a transaction by name. A write transaction specifies `mode: write` on begin and its writes. Commit and rollback carry the transaction name and default mode.
- The run result contains the outcome, flow name, version, step outcomes, inspected outputs, redacted output names and categorical diagnostics. Sensitive values appear as `[REDACTED]`. It omits raw requests, headers, driver errors and SQL text. Use sensitive inputs for credentials.
- Flow paths must be relative to `--root` and end in `.http.yml`, `.http.yaml`, `.flow.yml` or `.flow.yaml`. The shared file loader rejects dot components, absolute paths and symlinks.
