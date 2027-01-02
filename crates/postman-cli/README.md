# postman-cli

Use **Flow DSL v2** (`schema_version: 2`) for HTTP-only and mixed HTTP/SQL workflows.
Define `kind: http` on each request step, with either `method` and `url` or `api` and
`bindings`. Plain `.http` files are also supported. The CLI shares the
[Flow compiler](../postman-flow/README.md) with the desktop editor and
[serves three tools over MCP](#connect-an-mcp-client).

From the repository root, check the eight [HTTPBingo examples](../postman-flow/examples/flows/)
offline without datasource configuration.

```sh
postman-g check crates/postman-flow/examples/flows/
```

The [editor schema](../postman-flow/flow.schema.json) requires `schema_version: 2`.
For files created with Flow v1, [upgrade manually](../postman-flow/README.md#upgrading-http-flows-from-v1-to-v2).
There is no `migrate` subcommand. Use MCP `schema {}` for the enabled v2 domains and
`postman-g check` to locate errors in the edited file.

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
  | POSTMAN_VERSION=v0.1.8 POSTMAN_INSTALL_DIR="$HOME/CLI tools/bin" bash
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
cargo install --git https://github.com/847850277/postman-gpui --tag v0.1.8 \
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

From the repository root, check a mixed suite, then send the catalog requests to HTTPBingo
with a sample input. The Cargo commands work without installing the CLI.

```sh
cargo run --locked -p postman-cli -- check crates/postman-cli/examples/cursor-pagination.http crates/postman-flow/examples/flows/
cargo run --locked -p postman-cli -- run crates/postman-flow/examples/flows/httpbingo_catalog.http.yml --input client=hello
```

YAML flows support [local file composition](../postman-flow/README.md#local-file-composition).
To validate and export the [split example](../postman-flow/examples/includes/entry.flow.yml), run
`postman-g check entry.flow.yml --root crates/postman-flow/examples/includes --print-merged`.
The output includes authored literal values, so store it like the source files. With `--root`,
supply explicit relative paths for entries and imports. Otherwise each entry's parent is its import root.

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

`postman-g check` parses and compiles without creating a transport or sending requests.
The `--check` flag on `run` has the same effect. Add `--json` for a versioned
machine-readable suite report, `--timeout-ms N` for a default request deadline,
`--no-follow-redirects` to return the first redirect response, or `-v`/`--verbose` for Flow debug
logs on stderr. A passing file exits with code `0`, an assertion or transport failure exits with
code `1`, and invalid CLI/file/compile input exits with code `2`.

### Detailed execution traces

Use `postman-g run example.flow.yml --json --trace-out trace.json` to write a separate
trace while keeping the usual report on stdout. Choose a new file. The option also works
with plain `.http` files and human-readable reports. Check mode does not execute a flow
and rejects this option. The CLI stages the trace in the destination directory and
publishes the complete file using a hard link. The filesystem must support hard links.
An existing destination is never replaced. After a startup or suite error you can retry
with the same path.

One input file produces a compact JSON `ExecutionTrace`. A suite produces an array of
traces in report order. Each trace includes engine timings, decisions, failure categories
and a summary with omission counts. Detail is limited to 2,000 spans and 4 MiB per file.
Step IDs are zero-based positions in the compiled plan sorted by DSL ID. Iteration
indices in traces are zero-based. The usual report displays them starting at one.
The trace excludes file paths, authored labels, request and response bodies, output
values and error messages.

## Datasource profiles and reports

```sh
postman-g check crates/postman-flow/examples/multi_domain/controlled_batch_renewal.flow.yaml --json
```

Check mode accepts the document's credential-free datasource declarations on their own. A runtime profile must match the declared dialect, permit every declared write operation and table, and preserve any required sensitivity. A shared profile can grant additional permissions or mark more data sensitive. Each flow still enforces its own write policy. Run mode requires a profile for every declared datasource. The CLI compiles the whole suite before sending any requests or queries.

For the renewal example, save these two SQLite profiles as `profiles.yaml`.
Add `--datasources profiles.yaml` to the check above to validate the profiles offline.

```yaml
datasources:
  roster_db:
    dialect: sqlite
    path: data/roster.sqlite
    write_policy: {update: true, table_allowlist: [roster]}
  service_db:
    dialect: sqlite
    path: data/service.sqlite
```

To execute the workflow, first prepare the [databases and grant service](../postman-flow/README.md#reference-flows),
then run the following command with the service URL.

```sh
postman-g run crates/postman-flow/examples/multi_domain/controlled_batch_renewal.flow.yaml \
  --datasources profiles.yaml --input host=http://127.0.0.1:8080 --json
```

Runtime configuration accepts YAML or JSON. Relative SQLite paths resolve against the configuration file's directory. MySQL and PostgreSQL require exactly one of `url_env` (preferred) or a literal `url`, held as a sensitive string. Profile files are applied in command-line order, followed by repeatable `--datasource 'name={profile}'` overrides. Later definitions replace earlier definitions of the same name. SQLite paths in inline overrides resolve against the working directory.

These additional profiles illustrate SQLite writes and MySQL credentials.
Loading this file requires `BILLING_DATABASE_URL` even in check mode.

```yaml
datasources:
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

With `--json`, the top-level `SuiteReport.schema_version` is **1** for both `check`
and `run`. This versions the CLI report format. The input Flow document independently
declares **`schema_version: 2`**.

For a run, each file's report includes `outputs` and `redacted_outputs`. YAML returns
`flow.outputs` and the plain `.http` adapter returns captures. V2 reports use tagged JSON
for Decimal values, such as `{"$flow":"decimal","value":"19.95"}`. Structured HTTP
request bodies encode the same Decimal as the JSON string `"19.95"`.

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

Read `files[i].report.outputs` and `files[i].report.redacted_outputs` in JSON mode.
Human-readable reports print an OUTPUT line for each return. Explicit `sensitive: true`
flags, credential names and sensitive dependencies can all cause an entire output to
be replaced with `"[REDACTED]"`. The redacted names distinguish those replacements
from literal strings. Failed flows and flows without declared returns have empty output maps.

The [catalog example](../postman-flow/examples/flows/httpbingo_catalog.http.yml) returns
`correlation_id` and `document`. Run it with sample data to inspect both values.

~~~sh
cargo run --locked -p postman-cli -- run \
  crates/postman-flow/examples/flows/httpbingo_catalog.http.yml --json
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
times, configured wait intervals, total elapsed time, and termination reason. When trace limits
omit a wait measurement, the report displays `WAIT unavailable` and JSON omits
`wait_elapsed_ms`. A measured zero remains `0`. Requests inside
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

CLI progress and loop reports use **one-based** iteration numbers. The v2
`failures[].iteration[].index` field uses a zero-based index. Nested loop reports include their
enclosing iterations in `loop_path`; each invocation has its own report, even when its step ID
repeats. Requests inside loops have the same `loop_path` field, including their immediate loop.
Flat request reports omit it, and files without loops omit `loops`.

Termination reasons are `completed`, `condition_met`, `failure_condition`, `max_iterations`,
`timeout`, `step_failed`, and `cancelled`. A skipped loop has `skipped: true`, `reason: null`, and
no iterations. The iteration's `success` describes its body: successful HTTP requests can still
lead to a failed loop because its condition failed, its limit was exhausted, or its deadline
expired. Use the loop reason and file-level `success` to assess the whole result. With
`on_error: continue`, later steps in the same iteration can recover and return outputs.
A batch that completes with recorded failures reports `completed_with_errors` and exits 1.

The engine measures loop and iteration durations. Body timing excludes the following
polling wait. The deadline can shorten a wait. If the trace runs out of detail space,
the report keeps the rows, uses zero for unavailable durations and omits unavailable
`wait_elapsed_ms` fields.
Progress and reports include export names, never raw intermediate export values.
Rust callers can use `run_flow_with_progress` to receive `LoopProgress` notifications while
retaining the same final `RunReport` returned by `run_flow`.

## Execution and Exit Codes

- `0`: All flows in the suite completed successfully under their configured error policies.
- `1`: A flow failed, was cancelled or completed with errors.
- `2`: CLI argument error, file read failure, or YAML/HTTP syntax compilation error.

This exit code contract allows `postman-g` to integrate seamlessly into CI/CD pipelines (e.g. GitHub Actions) and automated test platforms.
