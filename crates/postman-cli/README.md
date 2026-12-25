# postman-cli

YAML flows support static [local file composition](../postman-flow/README.md#local-file-composition-v1-and-v2).
Use `postman-g check entry.flow.yml --root ./flows --print-merged` to validate and
export one standard merged YAML document. This explicit source export includes
authored literal values, so store it like the source files. `run` uses the same
merge and compiler. `--root` requires explicit relative file paths and protects
both entries and imports; without it, each entry's parent is its import root.

`postman-g` runs plain HTTP files, HTTP v1 documents and multi-domain v2 flows. It also
[serves Flow tools over MCP](#connect-an-mcp-client). All three commands use the
[shared Flow library](../postman-flow/README.md).

## Installation

In GitHub Actions, use [setup-postman-g](../../docs/installation.md#github-actions).

### Homebrew (macOS and x86_64 Linux)

```sh
brew install 847850277/tap/postman-g
```

Upgrade with `brew upgrade postman-g`.

### Windows PowerShell (x86_64)

```powershell
irm https://raw.githubusercontent.com/847850277/postman-gpui/main/install.ps1 | iex
```

The installer verifies the release ZIP and installs `postman-g.exe` under
`%LOCALAPPDATA%\postman-g\bin`. See the [PowerShell options](../../docs/installation.md#windows-powershell)
to pin a tag or change the destination.

### One-line installer (macOS & Linux)

```bash
curl -fsSL https://raw.githubusercontent.com/847850277/postman-gpui/main/install.sh | bash
```

To select a release and destination (including paths with spaces):

```bash
curl -fsSL https://raw.githubusercontent.com/847850277/postman-gpui/main/install.sh \
  | POSTMAN_VERSION=v0.1.7 POSTMAN_INSTALL_DIR="$HOME/CLI tools/bin" bash
```

When omitted, the version is resolved once from the latest release. The default destination
is writable `/usr/local/bin`, then an existing `$HOME/.cargo/bin`, then `$HOME/.local/bin`.
Prebuilt downloads are verified against that release's `SHA256SUMS` before extraction.
Only a missing prebuilt asset (HTTP 404) or unsupported prebuilt platform/architecture falls
back to Cargo, using the same tag and `--locked`. Both paths install
`$POSTMAN_INSTALL_DIR/postman-g` (or the detected default), and report the release and path.
Invalid releases, checksum problems, download errors and build/install failures stop with a
nonzero exit and preserve an existing executable. See the [installation guide](../../docs/installation.md#one-line-installer-macos--linux)
for dependencies and details.

### Install with Cargo

```bash
# Install a specific release from GitHub
cargo install --git https://github.com/847850277/postman-gpui --tag v0.1.7 \
  postman-cli --bin postman-g --locked

# Or install from local workspace
cargo install --path crates/postman-cli --bin postman-g
```

Direct Cargo commands use Cargo's installation root. `POSTMAN_VERSION` and
`POSTMAN_INSTALL_DIR` apply to `install.sh` and `install.ps1`.

### Prebuilt binaries

Choose the [CLI archive](../../docs/installation.md#download-prebuilt-binary) for macOS universal,
Windows x86_64, Linux x86_64 or Linux aarch64 from [GitHub Releases](https://github.com/847850277/postman-gpui/releases).
On Linux, `install.sh` selects `postman-g-linux-aarch64.tar.gz` for both `aarch64` and `arm64`.

## Connect an MCP client

The same binary serves `schema`, `check` and `run` over stdio. Put `postman-g` on the
client's `PATH` and choose one command from your Flow directory.

```sh
codex mcp add postman-flow -- postman-g mcp --root "$PWD"
```

```sh
claude mcp add postman-flow -- postman-g mcp --root "$PWD"
```

HTTP runs by default. Append `--disable-run` for authoring only. See `postman-g mcp --help`
or the [JSON configuration and server options](../postman-flow-mcp/README.md#connect-an-mcp-client).
Existing standalone `postman-flow-mcp` configurations remain supported.

## Run files

Run one or more files/directories and override a binding:

```bash
cargo run --locked -p postman-cli -- run path/to/api.http --var host=https://httpbingo.org
cargo run --locked -p postman-cli -- run path/to/flow.http.yml --input client=hello
cargo run --locked -p postman-cli -- run tests/smoke.http tests/regression/
cargo run --locked -p postman-cli -- run path/to/flow.http.yml --check
```

`--var` and `--input` are aliases. Directories are searched recursively for `.http`, `.http.yml`,
`.http.yaml`, `.flow.yml`, and `.flow.yaml` files and run in sorted path order. Plain `.yml` files
are ignored. All files in one invocation share the same HTTP session, so cookie flows can span
files. A failure stops the remaining requests in that file while independent files still run and
appear in the suite report. Extra bindings that a file did not declare are ignored, so a mixed
directory can share one `--var host=...`.

For `.http` files, overrides replace file variable definitions before nested references are
expanded. For example, with `@url = {{host}}/original`, `--var url=https://example.test/new`
replaces the entire URL in requests and assertions, including references through another file
variable. Override values are literal strings; `{{...}}` inside an override is not interpolated.

`--check` parses and compiles without creating a transport or sending requests. Add `--json` for a
versioned machine-readable suite report, `--timeout-ms N` for a default request deadline,
`--no-follow-redirects` to return the first redirect response, or `-v`/`--verbose` for Flow debug
logs on stderr. A passing file exits with code `0`, an assertion or transport failure exits with
code `1`, and invalid CLI/file/compile input exits with code `2`.

## Datasource profiles and reports

```sh
postman-g check flows/ --json
postman-g check flows/ --datasources profiles.yaml
postman-g run flows/controlled_batch_renewal.flow.yaml --check --datasources profiles.yaml
postman-g run flows/controlled_batch_renewal.flow.yaml --datasources profiles.yaml --input host=http://127.0.0.1:8080 --json
```

Check mode accepts the document's credential-free datasource declarations on their own. A runtime profile must match the declared dialect, permit every declared write operation and table, and preserve any required sensitivity. A shared profile can grant additional permissions or mark more data sensitive. Each flow still enforces its own write policy. Run mode requires a profile for every declared datasource. The CLI compiles the whole suite before sending any requests or queries.

Runtime configuration accepts YAML or JSON. Relative SQLite paths resolve against the configuration file's directory. MySQL and PostgreSQL require exactly one of `url_env` (preferred) or a literal `url`, held as a sensitive string. Profile files are applied in command-line order, followed by repeatable `--datasource 'name={profile}'` overrides. Later definitions replace earlier definitions of the same name. SQLite paths in inline overrides resolve against the working directory.

```yaml
datasources:
  roster_db:
    dialect: sqlite
    path: data/roster.sqlite
    write_policy: {update: true, table_allowlist: [roster]}
  service_db:
    dialect: sqlite
    path: data/service.sqlite
  quotes:
    dialect: sqlite
    path: data/quotes.sqlite
    write_policy: {insert: true, table_allowlist: [prices]}
  billing:
    dialect: mysql
    url_env: BILLING_DATABASE_URL
    sensitive: true
```

Write permissions default to deny. A policy can specify `insert`, `update`, `delete`, `upsert` and `table_allowlist`. The v2 per-file JSON report includes `outcome`, step statuses and loop paths, sanitized failures, outputs and redacted output names. Recovered iteration failures yield `completed_with_errors` and retain the declared outputs. Exit code 0 indicates a successful check or execution, 1 an execution failure, partial completion or cancellation, and 2 an argument, configuration, file or static compilation error.

### PostgreSQL account verification

Copy [accounts.flow.yaml](../postman-flow/examples/multi_domain/accounts.flow.yaml) into your flow directory. The API must return an ID and token from `POST /accounts`, store `id`, `name` and `state` in the `accounts` table, and accept `POST /verify`. Supply a `postgres://` or `postgresql://` URL in the host environment variable `ACCOUNTS_DATABASE_URL`. Use a read-only role with a trusted search path and `sslmode=require` for remote connections.

```sh
postman-g check accounts.flow.yaml
postman-g run accounts.flow.yaml --input host=http://127.0.0.1:8080 \
  --datasource 'accounts={dialect: postgres, url_env: ACCOUNTS_DATABASE_URL}' --json
```

Alternatively, pass `--datasources` with the [PostgreSQL host file](../postman-flow-mcp/examples/postgres.yml). The query binds `:id::bigint` to the registration result. A failed SQL assertion cannot roll back the HTTP registration.

## Supported `.http` subset

- `###` request separators
- `@name = value` file variables and `{{name}}` interpolation
- GET, POST, PUT, PATCH, DELETE, HEAD, and OPTIONS request lines
- headers and JSON, raw, or URL-encoded text bodies
- `#` and `//` comments
- per-request `@timeout-ms N`, `@redirect follow|no-follow`, and `@max-redirects N` wire options
- sequential response assertions and captures:

```http
@host = https://httpbingo.org

### Generate an id
# @name seed
# @assert status == 200
# @capture request_id = jsonpath "$.uuid"
GET {{host}}/uuid

### Reuse it
# @name echo
# @assert status == 200
# @assert jsonpath "$.json.request_id" == "{{request_id}}"
POST {{host}}/anything/{{request_id}}
Content-Type: application/json

{"request_id":"{{request_id}}"}
```

A longer, copy-ready example that pages through an API by reusing a cursor across three requests is in
[`examples/cursor-pagination.http`](examples/cursor-pagination.http). Validate it without sending requests with
`postman-g check crates/postman-cli/examples/cursor-pagination.http`. The offline test
`runner::tests::cursor_pagination_example_reuses_the_latest_cursor` runs that file with simulated responses
through a fake transport, so no live service or placeholder-host access is needed.

Supported assertion forms are `status == CODE`, `redirects == COUNT`,
`error == timeout|redirect-limit|network|invalid-request|invalid-response|response-too-large|cancelled`,
`header "Name" exists`, `header "Name" contains VALUE`, `body contains VALUE`, and
`jsonpath "$.path[0]" == VALUE`. An expected transport error is a passing flow step, so timeout and
redirect-limit behavior can be tested without making the whole suite fail.

## Flow return values

Each file's report includes an outputs object and a redacted_outputs array. These are additive
fields in the version 1 suite report. Native YAML returns the values declared in flow.outputs;
the .http adapter declares its captures as flow outputs, so those values are now reported too.
Objects, arrays, numbers, booleans, null and strings retain their JSON types.

~~~json
{
  "success": true,
  "requests": [],
  "outputs": {
    "order_data": {"count": 1, "list": [{"id": "00123", "paid": true}]},
    "token": "[REDACTED]"
  },
  "redacted_outputs": ["token"]
}
~~~

In --json mode, read these fields at files[i].report.outputs and
files[i].report.redacted_outputs. Human-readable reports print an OUTPUT line for each return.
Sensitive values, as marked by a Flow input or export's sensitive: true, are replaced with
the string "[REDACTED]" before the RunReport is constructed. The redacted_outputs list
distinguishes these from an ordinary literal "[REDACTED]" value. An output object marked
sensitive is redacted as a whole; unmarked output values are returned unchanged.
Failed flows and flows without declared returns have empty output maps.

The HTTPBingo order-chain example simulates an order workflow using echoed JSON.
It requires no account or credentials. To run the YAML:

~~~sh
cargo run --locked -p postman-cli -- run \
  crates/postman-flow/examples/flows/httpbingo_order_chain.http.yml --json
~~~

## Loop progress and reports

Native YAML `for_each` and `repeat_until` steps report live progress on stderr in human mode:

```text
LOOP wait-task [1/3] — running
WAIT wait-task [1/3] — interval 1000 ms
LOOP wait-task [2/3] — running
PASS LOOP wait-task [2/3] — condition_met (1035 ms)
```

The final stdout report includes each loop's iteration outcomes, body times, actual waiting
times, configured wait intervals, total elapsed time, and termination reason. Requests inside
nested loops carry a path such as `outer[2/3] > wait-task[1/5] > query`. Loop invocations and HTTP
requests have separate counts; loops skipped by `when` are counted as skipped loops.

With `--json`, live progress is disabled and stdout remains one JSON suite report. The existing
version 1 fields remain; files with loops additionally include `files[i].report.loops`:

```json
{
  "step_id": "wait-task",
  "name": "wait-task",
  "kind": "repeat_until",
  "limit": 3,
  "loop_path": [],
  "total_executed": 2,
  "elapsed_ms": 1035,
  "success": true,
  "skipped": false,
  "reason": "condition_met",
  "iterations": [
    { "iteration": 1, "success": true, "elapsed_ms": 17, "error": null,
      "wait_interval_ms": 1000, "wait_elapsed_ms": 1001 },
    { "iteration": 2, "success": true, "elapsed_ms": 17, "error": null }
  ],
  "captures": [],
  "error": null
}
```

Iteration numbers are **one-based** in both CLI text and JSON. Nested loop reports include their
enclosing iterations in `loop_path`; each invocation has its own report, even when its step ID
repeats. Requests inside loops have the same `loop_path` field, including their immediate loop.
Flat request reports omit it, and files without loops omit `loops`.

Termination reasons are `completed`, `condition_met`, `failure_condition`, `max_iterations`,
`timeout`, `step_failed`, and `cancelled`. A skipped loop has `skipped: true`, `reason: null`, and
no iterations. The iteration's `success` describes its body: successful HTTP requests can still
lead to a failed loop because its condition failed, its limit was exhausted, or its deadline
expired. Use the loop reason and file-level `success` to assess the whole result. A failure
handled by `on_error: continue` remains visible in the report even if the enclosing flow passes.

Loop timing is wall-clock time observed by the CLI; body timing excludes the following polling
wait, and the actual wait may be shorter than the configured interval at the loop deadline.
Progress and reports include export names, never raw intermediate export values.
Rust callers can use `run_flow_with_progress` to receive `LoopProgress` notifications while
retaining the same final `RunReport` returned by `run_flow`.

## Execution and Exit Codes

- `0`: All flows in the suite completed successfully under their configured error policies.
- `1`: A flow failed, including an unhandled assertion/transport failure or loop failure/timeout.
- `2`: CLI argument error, file read failure, or YAML/HTTP syntax compilation error.

This exit code contract allows `postman-g` to integrate seamlessly into CI/CD pipelines (e.g. GitHub Actions) and automated test platforms.
