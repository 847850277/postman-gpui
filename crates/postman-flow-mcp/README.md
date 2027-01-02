# postman-flow-mcp

Start an HTTP workflow with **Flow DSL v2** (`schema_version: 2`). Declare `kind: http`
on the step with `method` and `url`, or `api` and `bindings`. No SQL configuration is
needed. Optionally [verify stored data with SQL](../postman-flow/examples/multi_domain/api_db_verification.flow.yaml).
The `postman-g mcp` stdio server shares the [CLI](../postman-cli/README.md) runtime
and exposes exactly three tools.

| Tool | Arguments | Result |
| --- | --- | --- |
| `schema` | `{}` for v2 with enabled domains or `{"domains":["http"]}` for HTTP alone | JSON Schema and usage rules for the selected domains |
| `check` | `{"path":"composed_includes.flow.yml"}` | `valid`, a summary with version, name and step count, or diagnostics with source locations and repair hints |
| `run` | `{"path":"minimal_http.flow.yml","inputs":{"token":"demo-only"}}` | Outcome, step results, outputs and diagnostics |

Use `schema {}` to discover the server's v2 schema. The checked-in
[editor schema](../postman-flow/flow.schema.json) requires `schema_version: 2`.
Starting with v0.1.9, [upgrade v1 files manually](../postman-flow/README.md#upgrading-http-flows-from-v1-to-v2)
and fix diagnostics with `check` or `postman-g check`. MCP summaries and run results
identify the document version. The CLI's `SuiteReport.schema_version` identifies
the JSON report format and remains 1.

Edit files in your editor. Both `check` and `run` take exactly one of `path`,
`yaml` (full YAML text) or `document` (a complete JSON object). Both resolve
[local includes](../postman-flow/README.md#local-file-composition)
under `--root` and leave the source files untouched. Only `run` accepts runtime
`inputs`. It can have external effects.

**HTTP runs by default.** When a client calls `run`, requests can reach any
HTTP or HTTPS address reachable from the host, including local services.
Use `--policy FILE` to restrict targets or `--disable-run` to disable execution.
Starting the server and validating flows never send requests.

## Connect an MCP client

The prebuilt `postman-g` CLI includes the server. On macOS or Linux, use the
command below. On Windows, [install via PowerShell](../../docs/installation.md#windows-powershell)
or [download the CLI ZIP](../../docs/installation.md#download-prebuilt-binary).

```sh
curl -fsSL https://raw.githubusercontent.com/847850277/postman-gpui/main/install.sh | bash
```

Check that `postman-g --help` lists `mcp` and the client can find `postman-g` on its
`PATH`. Choose one command and replace `<DIR>` with the absolute path to your Flow
directory, keeping the quotes. From that directory, you can also use `"$PWD"`.

```sh
codex mcp add postman-flow -- postman-g mcp --root "<DIR>"
```

```sh
claude mcp add postman-flow -- postman-g mcp --root "<DIR>"
```

For Cursor, use `.cursor/mcp.json` in your project. For other clients, add `postman-flow`
under `mcpServers`. Replace `<DIR>` with the absolute path. In JSON, `$PWD` stays literal.
On Windows, use forward slashes, e.g. `C:/work/flows`.

```json
{
  "mcpServers": {
    "postman-flow": {
      "type": "stdio",
      "command": "postman-g",
      "args": ["mcp", "--root", "<DIR>"]
    }
  }
}
```

Existing clients can keep using the standalone `postman-flow-mcp` binary. Both entry
points accept the same flags. Append any extra flags after `--root "<DIR>"` or to the
JSON `args` array and restart the server.

| Mode | Additional arguments |
| --- | --- |
| SQL connections | `"--datasources", "/path/to/host/datasources.yml"` with the [database setup](#run-the-examples) below |
| Restricted HTTP and SQL | `"--policy", "/path/to/host/policy.yaml"` |
| Authoring only | `"--disable-run"` keeps `schema` and `check` available |

The server sends its workflow, active domains, step limit and execution status in
`initialize.instructions`. Clients can read the same text again with
`resources/read` and `{"uri":"flow://protocol"}`. Each tool also describes its
usage in `tools/list`.

Browse the [Glama MCP server listing](https://glama.ai/mcp/servers/847850277/postman-gpui),
the [Awesome MCP Servers listing](https://mcpservers.org/servers/847850277/postman-gpui),
or the [Official MCP Registry entry](https://registry.modelcontextprotocol.io/v0.1/servers/io.github.847850277%2Fpostman-flow/versions/latest).

## Check the HTTPBingo examples offline

From the repository root, use the CLI or point an MCP client at the same directory.

```sh
postman-g check crates/postman-flow/examples/flows/
postman-g mcp --root crates/postman-flow/examples/flows --domains http --disable-run
```

With this root, `schema {}` returns HTTP-only v2. Send these `tools/call` parameters
to check the [two-step example](../postman-flow/examples/flows/httpbingo_minimal.http.yml).

```json
{"name":"check","arguments":{"path":"httpbingo_minimal.http.yml"}}
```

```json
{"valid":true,"summary":{"schema_version":2,"name":"httpbingo-minimal","step_count":2},"diagnostics":[]}
```

## Run the examples

For the remaining examples, restart the server with the [example workspace](examples/workspace/)
as `--root` and the default domains and execution settings.
All six entry files pass `check` with just `--root`. Paths in tool arguments
and includes are relative to that workspace. To test the examples offline,
run `cargo test --locked --offline -p postman-flow-mcp --test examples`.

| Entry | What to try |
| --- | --- |
| [minimal_http.flow.yml](examples/workspace/minimal_http.flow.yml) | GET an account, check its JSON state and inspect a redacted output. |
| [sqlite_query.flow.yml](examples/workspace/sqlite_query.flow.yml) | Bind `:id` and assert that exactly one active account matches. |
| [sqlite_tx_write.flow.yml](examples/workspace/sqlite_tx_write.flow.yml) | Insert inventory, read it inside the transaction, roll back and count the remaining rows. |
| [http_sql_e2e.flow.yml](examples/workspace/http_sql_e2e.flow.yml) | Extract an ID with `get`, verify the name in SQLite, fetch orders `when` active and `merge` the results. |
| [composed_includes.flow.yml](examples/workspace/composed_includes.flow.yml) | Import [common/apis.yml](examples/workspace/common/apis.yml) with `includes`. Reuse [common/verify_step.yml](examples/workspace/common/verify_step.yml) twice with `- include`. The second use sets `prefix: again` to produce `again_verify`. |

For HTTP, serve only the [account](examples/http/account.json) and
[orders](examples/http/orders/7.json) fixtures from a separate terminal at the
repository root. Use only dummy inputs with this local server.

```sh
python3 -m http.server 8080 --bind 127.0.0.1 --directory crates/postman-flow-mcp/examples/http
```

For SQL, copy the host templates outside the workspace and initialize a fresh
database with [seed.sql](examples/seed.sql). Run from the repository root.

```sh
examples="$PWD/crates/postman-flow-mcp/examples"
host=$(mktemp -d)
cp "$examples/datasources.yml" "$examples/policy.yaml" "$host/"
python3 -c 'import sqlite3, sys; sqlite3.connect(sys.argv[1]).executescript(sys.stdin.read())' \
  "$host/demo.sqlite" < "$examples/seed.sql"
echo "$host"
```

Use the printed directory for `/path/to/host`. SQLite paths resolve beside the
configuration file. [datasources.yml](examples/datasources.yml) also demonstrates
MySQL via `url_env`. The server reads it at startup. For SQLite alone, remove
the `orders` profile from the copy or set `EXAMPLE_MYSQL_URL=mysql://127.0.0.1/example`
in the server environment. No example opens a MySQL connection.
[policy.yaml](examples/policy.yaml) works independently and marks both SQLite
profiles sensitive because they share a file. Stop the servers and remove the
temporary directory after use.

### PostgreSQL account verification

Copy [accounts.flow.yaml](../postman-flow/examples/multi_domain/accounts.flow.yaml) into a separate `flows/` directory. Set `ACCOUNTS_DATABASE_URL` in the server environment to a `postgres://` or `postgresql://` URL for a least-privilege role. Require TLS with `sslmode=require` for remote servers. The [host file](examples/postgres.yml) stays outside `--root`. Launch either server from the repository root.

```sh
postman-g mcp --root ./flows --datasources crates/postman-flow-mcp/examples/postgres.yml
postman-flow-mcp --root ./flows --datasources crates/postman-flow-mcp/examples/postgres.yml
```

Use `schema` for the v2 SQL dialects, then `check` with `{"path":"accounts.flow.yaml"}`. For a service implementing the [account API](../postman-cli/README.md#postgresql-account-verification), call `run` with `{"path":"accounts.flow.yaml","inputs":{"host":"http://127.0.0.1:8080"}}`. The SQL step binds `:id::bigint`. Only the host can supply a connection. With `--policy`, put the connection in that policy alongside the HTTP allowlist. Additional `--datasources` files can only restrict the metadata. Use `--disable-run` for offline authoring. All three tools remain discoverable.

## Tool examples

Each request below is the `params` object for `tools/call`. Responses show
`result.structuredContent` unless indicated otherwise.

### A. Check and repair an include

```json
{"name":"schema","arguments":{}}
```

The default response includes the full v2 schema. Only `title` and `required`
are shown inside `schema` here.

```json
{
  "schema_version": 2, "domains": ["http", "sql"],
  "schema": {"title": "postman-flow document v2", "required": ["schema_version", "flow"]},
  "rules": [
    "Use declared inputs, loop bindings and exports of earlier visible steps.",
    "Bound for_each and repeat_until. Use collect exports and carry to share results across loop boundaries.",
    "Use check after edits. Fix diagnostics before requesting a run.",
    "Use inline HTTP requests or named API bindings. Supply credentials as sensitive runtime inputs.",
    "Declare credential-free datasources. Bind SQL parameters using :name and a params map for postgres. Use only writes and tables permitted by the host."
  ]
}
```

Suppose a copy of `common/verify_step.yml` says `api: acount`. Check the entry file.

```json
{"name":"check","arguments":{"path":"composed_includes.flow.yml"}}
```

```json
{
  "valid": false, "summary": null,
  "diagnostics": [{
    "code": "UnknownApi",
    "location": {"file":"common/verify_step.yml","field":"flow.steps[0].api","step_id":"verify"},
    "message": "Unknown API",
    "hint": "Declare the API under apis or use an inline request."
  }]
}
```

Restore `api: account` in the indicated fragment and repeat the same call.
The summary counts both expanded steps.

```json
{"valid":true,"summary":{"schema_version":2,"name":"Verify account twice","step_count":2},"diagnostics":[]}
```

### B. Run HTTP with a sensitive input

With the local HTTP server running, pass a dummy token at runtime. The client
can see the arguments and the server sends the token in the Authorization
header. Because `fetch` reads a `sensitive: true` input, its exported account ID
also becomes sensitive in v2.

```json
{"name":"run","arguments":{"path":"minimal_http.flow.yml","inputs":{"token":"demo-only"}}}
```

```json
{
  "outcome": "succeeded", "schema_version": 2, "flow_name": "Read account",
  "steps": [{"id":"fetch","outcome":"succeeded"}],
  "outputs": {"account_id":"[REDACTED]"},
  "redacted_outputs": ["account_id"], "diagnostics": []
}
```

### C. Query SQLite and roll back a write

Use `--datasources` with the seeded database. Both runs work offline.

```json
{"name":"run","arguments":{"path":"sqlite_query.flow.yml","inputs":{"account_id":7}}}
```

```json
{
  "outcome": "succeeded", "schema_version": 2, "flow_name": "Find account",
  "steps": [{"id":"lookup","outcome":"succeeded"}],
  "outputs": {"customer":"Ada"}, "redacted_outputs": [], "diagnostics": []
}
```

The transaction reads the new quantity before rollback. The last query runs
outside the transaction, so the same SKU can be used again.

```json
{"name":"run","arguments":{"path":"sqlite_tx_write.flow.yml","inputs":{"sku":"B22","quantity":3}}}
```

```json
{
  "outcome": "succeeded", "schema_version": 2, "flow_name": "Preview inventory",
  "steps": [
    {"id":"begin","outcome":"succeeded"}, {"id":"insert","outcome":"succeeded"},
    {"id":"verify","outcome":"succeeded"}, {"id":"rollback","outcome":"succeeded"},
    {"id":"remaining","outcome":"succeeded"}
  ],
  "outputs": {"quantity_in_tx":3,"rows_after_rollback":0},
  "redacted_outputs": [], "diagnostics": []
}
```

### D. Diagnose a blocked run

Repeat the HTTP call from B with `--policy` and the example policy. Its only
allowed origin is `https://api.example.org`, so the host blocks the loopback
request before sending it. Other transport failures can produce the same code.

```json
{
  "outcome": "failed", "schema_version": 2, "flow_name": "Read account",
  "steps": [{"id":"fetch","outcome":"failed"}],
  "outputs": {}, "redacted_outputs": [],
  "diagnostics": [{
    "code": "HttpTransport",
    "location": {"file":"minimal_http.flow.yml","field":"flow.steps[0]","step_id":"fetch"},
    "message": "Host policy denied the HTTP request.",
    "hint": "Check the target, redirects, headers and body against host policy.",
    "execution": {"category":"host_policy","origin":"step","step_index":0}
  }]
}
```

With `--disable-run`, the same call fails before the host reads the file.
The entire MCP `result` is a tool error with no `structuredContent`.

```json
{"isError":true,"content":[{"type":"text","text":"execution disabled by the host (--disable-run)"}]}
```

### E. Find a failed check in an included file

Suppose the second request in the composed example returns the same account
with HTTP 503. The first check in the shared fragment expects 200.

```json
{"name":"run","arguments":{"path":"composed_includes.flow.yml"}}
```

```json
{
  "outcome": "failed", "schema_version": 2, "flow_name": "Verify account twice",
  "steps": [{"id":"verify","outcome":"succeeded"},{"id":"again_verify","outcome":"failed"}],
  "outputs": {}, "redacted_outputs": [],
  "diagnostics": [{
    "code": "HttpCheck",
    "location": {"file":"common/verify_step.yml","field":"flow.steps[0].checks[0]","step_id":"again_verify"},
    "message": "HTTP response check failed.",
    "hint": "Compare the response with the indicated check.",
    "execution": {
      "category":"http_check","origin":"step","step_index":1,"check_index":0,
      "context":{"expected_status":200,"actual_status":503}
    }
  }]
}
```

Use `location.file` and `location.field` to edit the original source. Here
`step_index` is 1 because this is the second step in the expanded list.
The fragment defines it at position 0. All indices are zero-based.

- Each failed HTTP check gets a diagnostic. A failed SQL assertion can include
  `assertion_index`, projection, predicate and value types when the execution
  trace supplies that evidence. Missing or sensitive details are omitted.
- `execution.iteration` lists enclosing loops from outermost to innermost,
  for example `[{"step_id":"batches","index":0},{"step_id":"accounts","index":2}]`.
  Check diagnostics even on `completed_with_errors` for failures handled by
  `on_error: continue`.
- `origin` distinguishes `step`, `run_start`, `run_finish`, `flow_output` and
  run-wide interruptions (`run`). `HttpTransport` can indicate a policy denial
  (`host_policy`), a request timeout (`http_timeout`), cancellation (`cancelled`)
  or a transport error (`http_transport` with a categorical `transport_error`).
  A host deadline returns `timed_out` and `RunTimeout` with the active step
  when known.
- For `sql_result_limit`, reduce the result size with `LIMIT`, filtering or
  aggregation. For `sql_parameters`, match declared parameter bindings to
  the placeholders in the statement.
- The `diagnostics` array holds at most 32 entries and 16 KiB of compact JSON.
  When either limit excludes entries, `omitted_diagnostics` gives the number
  left out. If that number matches a credential, the count is withheld and
  `omitted_diagnostics_redacted` is `true`. Both fields are absent when all
  diagnostics fit. Diagnostic labels longer than 1,024 bytes or containing control
  characters are masked. Successful runs keep the compact shape shown in B and C.

## Host configuration

| Flag | Meaning |
| --- | --- |
| `--root DIRECTORY` | Existing directory for reading flows and includes. Defaults to the current directory. |
| `--max-steps N` | Maximum number of step definitions including nested steps. Positive integer, default 256. |
| `--domains LIST` | `http`, `sql`, `http,sql` (default), or `none`. Kernel steps remain available in v2. |
| `--datasources FILE` | SQL connections or compile-time metadata in YAML or JSON. Repeat for distinct profile names. |
| `--policy FILE` | Optional host restrictions, SQL connections and budgets. HTTP requires an explicit matching rule in this mode. |
| `--disable-run` | Disable `run` while keeping `schema` and `check` available. |

Existing `--enable-run --policy FILE` configurations still work. The legacy
`--enable-run` flag is redundant and conflicts with `--disable-run`.

### Run SQL

Keep [connection files](examples/datasources.yml) outside the flow workspace.
Use the same host profiles as the CLI. Declare only names, dialects,
permissions and sensitivity in the flow.

SQL defaults to read-only. A profile containing just `dialect` and optional
`sensitive` or `write_policy` supports offline validation only. With no catalog,
`check` uses the flow's own declarations. Missing connections stop a
run before the first step, including any HTTP calls.

When using `--policy`, put all connections in that file. An additional
`--datasources` file may only narrow the policy's catalog with metadata.

### Execution policy

Without a policy, the server limits a flow to 256 step definitions by default,
each request to 10 seconds and the entire run to 30 seconds. A [policy](examples/policy.yaml)
can restrict the domains, destinations and budgets. Omitted policy budgets default
to 64 steps, 10,000 ms per request and 30,000 ms per run. Set positive integers.
Keep the policy outside the agent-writable workspace. Unknown fields fail startup.

All four top-level sections are optional. Omitted `domains` uses the CLI selection.
An empty list permits kernel steps only. Omitted `http_allowlist` and `datasources`
are empty. Each HTTP rule requires a nonempty list of `http` or `https` schemes
and one exact ASCII host or IP. Omitted or empty `ports` uses the scheme default
(80 or 443). A nonempty list matches exactly. The first matching rule supplies
`allow_redirects`, which defaults to false.

A SQLite profile requires `path`. MySQL and PostgreSQL profiles require exactly one of `url_env` or `url`. All three accept `sensitive` (default false) and `write_policy`. All four write switches default to false and the table list defaults to empty. Enabling writes requires exact table names and the corresponding operation. An overwriting upsert requires insert, update and upsert permission. Grant the database login only the privileges needed by its flows.

After the [example setup](#run-the-examples), use the copied policy in `$host`.

```sh
postman-g mcp --root crates/postman-flow-mcp/examples/workspace \
  --max-steps 100 --domains http,sql --policy "$host/policy.yaml"
```

The default `http-client` feature supplies the live RequestClient. A build with `--no-default-features` supports authoring, SQL execution and an embedding application's injected HTTP transport without OpenSSL. Injected transports pass through the same policy wrapper and must honor its single-exchange DoNotFollow setting.

### Execution boundaries

- The server checks every run's domains, recursive step budget and datasource metadata during compilation. The effective step budget is the smaller CLI or policy limit. Execution takes the resulting immutable FlowPlan. MCP arguments can supply only the flow source and its declared inputs.
- The server checks each rendered URL before the exchange. Userinfo, host overrides, file bodies and multipart file parts are rejected. A follow-enabled step can follow bounded redirects after checking each destination. With a policy, the matching rule must also allow redirects. Cross-origin hops drop credential and custom headers. The live client uses direct connections without a shared cookie jar.
- Each request uses the smaller positive step timeout or host cap. A zero or omitted step timeout uses the cap. A wall-clock deadline covers the run across loops, database work and HTTP calls. On expiry the server cancels the stream, briefly polls its cleanup hooks and drops remaining work. An open transaction rolls back. A previously committed transaction or completed HTTP side effect persists.
- SQL compilation checks the dialect, one-statement rule, bound parameters, mode, table and operation permissions. Document metadata only narrows the host permissions. `UPDATE` and `DELETE` require a WHERE clause. Queries enlist in a transaction by name. A write transaction specifies `mode: write` on begin and every enlisted statement, including `SELECT`. Commit and rollback carry the transaction name and default mode.
- The run result contains the outcome, flow name, version, step outcomes, inspected outputs, redacted output names and categorical diagnostics. Sensitive values appear as `[REDACTED]`. It omits raw requests, headers, driver errors and SQL text. Use sensitive inputs for credentials.
- Flow paths must be relative to `--root` and end in `.http.yml`, `.http.yaml`, `.flow.yml` or `.flow.yaml`. The shared file loader rejects dot components, absolute paths and symlinks.
