# Postman GPUI

[![Downloads](https://img.shields.io/github/downloads/847850277/postman-gpui/total?v=08dc9a261f6d48efbf347e101b3f9707)](https://github.com/847850277/postman-gpui/releases)

Postman GPUI pairs a **native, cross-platform API client built with Rust + GPUI**
with a **Git-native, AI-friendly Flow toolchain for HTTP + SQL end-to-end (E2E) tests**.

[Download for macOS, Windows & Linux](https://github.com/847850277/postman-gpui/releases) · [Installation](docs/installation.md) · [MCP Quick Start](#connect-an-mcp-client) · [中文](README-zh.md)

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="assets/readme/tour-en-poster.png">
  <img src="assets/readme/tour-en.gif" alt="Interface tour: Home, HTTP, Body, History, Search, Environments, cURL, Save, Cookies, Shortcuts, layouts and Flows">
</picture>

[HD MP4](assets/readme/tour-en.mp4) · *The tour uses sample data. Published builds may lag behind [the source](https://github.com/847850277/postman-gpui). Check your version’s release notes and build metadata. See the [release runbook](docs/releasing.md).*

- **Native GPUI desktop** — Get fast, interactive HTTP debugging without Electron overhead.
  Build and run Flows in the visual editor, then inspect each step’s timing and response.
- **Git-native HTTP + SQL E2E** — Combine HTTP calls and SQL assertions with the [Flow DSL v2](crates/postman-flow/README.md).
  Review plain-text `.http` requests and `.flow.yaml` workflows in pull requests.
  Run regression suites in CI with the headless `postman-g` CLI.
- **AI-friendly by design** — `postman-g mcp` exposes `schema`, `check` and `run` for E2E flows.
  Call `schema {}` to discover v2 for enabled domains, then validate drafts with `check` before using `run`.
  HTTP runs by default. Supply SQL connections with `--datasources`, restrict targets with
  `--policy`, or use `--disable-run` for authoring only.

## Install the desktop app

Download Postman GPUI for macOS, Windows or Linux from [GitHub Releases](https://github.com/847850277/postman-gpui/releases).
On Windows (x86_64), you can also install it with **WinGet**.

```powershell
winget install 847850277.PostmanGPUI
```

## Install the CLI

**Homebrew** on macOS or x86_64 Linux

```sh
brew install 847850277/tap/postman-g
```

**Windows PowerShell** on x86_64

```powershell
irm https://raw.githubusercontent.com/847850277/postman-gpui/main/install.ps1 | iex
```

**Bash** on macOS or Linux

```sh
curl -fsSL https://raw.githubusercontent.com/847850277/postman-gpui/main/install.sh | bash
```

You can also [install with Cargo](docs/installation.md#install-with-cargo) or
[download a prebuilt archive](docs/installation.md#download-prebuilt-binary).
In GitHub Actions, use [setup-postman-g](docs/installation.md#github-actions).
Run `postman-g --help` to check the installation.

## Check an HTTP workflow offline

Use `schema_version: 2` for HTTP-only flows. The [minimal example](crates/postman-flow/examples/flows/httpbingo_minimal.http.yml)
puts `kind: http` directly on each step, extracts a UUID and reuses it in a POST.
From the repository root, check all eight examples without sending requests or configuring SQL.

```sh
postman-g check crates/postman-flow/examples/flows/
```

The [editor schema](crates/postman-flow/flow-v1.schema.json) selects v2 by document version.
See the [manual v1 upgrade guide](docs/guide.md#upgrade-http-flows-from-v1-to-v2) for existing flows.

## HTTP → SQL → HTTP in 24 lines

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="assets/readme/e2e-demo-poster.png">
  <img src="assets/readme/e2e-demo.gif" alt="Codex validates a checkout Flow via postman-g mcp. The test checks the POST response, the SQLite invoice row and the GET response. A one-cent error fails CI.">
</picture>

[HD MP4 (23s)](assets/readme/e2e-demo.mp4) · Run backend E2E tests in CI. Chain HTTP requests, check responses with JSONPath and verify stored rows with parameterized SQL on SQLite, MySQL or PostgreSQL.

Check that checkout returns `paid` and extract `order_id`. In SQLite, verify that the order has
exactly one invoice with `status: issued` and `amount_cents: 4900`. Export its number as `invoice_no`,
then fetch the invoice over HTTP and check that its order ID and status match.

```yaml
schema_version: 2
datasources: {db: {dialect: sqlite}}
flow:
  name: Verify checkout
  steps:
    - {id: checkout, kind: http, method: POST,
       url: "http://127.0.0.1:8080/checkout",
       headers: [{name: Content-Type, value: application/json}],
       body: {kind: json, value: {literal: {amount_cents: 4900}}},
       checks: [{kind: status, equals: 201},
                {kind: jsonpath, path: $.status, equals: {literal: paid}}],
       exports: [{name: order_id, path: $.order_id}]}
    - {id: invoice, kind: sql, datasource: db, dialect: sqlite,
       sql: "SELECT number, status, amount_cents FROM invoices WHERE order_id = :id",
       params: {id: {step: checkout, output: order_id}},
       assertions: [{actual: {kind: row_count}, predicate: eq, expected: {literal: 1}},
         {actual: {kind: cell, row: 0, column: status}, predicate: eq, expected: {literal: issued}},
         {actual: {kind: cell, row: 0, column: amount_cents}, predicate: eq, expected: {literal: 4900}}],
       exports: {invoice_no: {projection: {kind: cell, row: 0, column: number}}}}
    - {id: fetch, kind: http, method: GET,
       url: {concat: ["http://127.0.0.1:8080/invoices/", {step: invoice, output: invoice_no}]},
       checks: [{kind: status, equals: 200},
                {kind: jsonpath, path: $.order_id, equals: {step: checkout, output: order_id}},
                {kind: jsonpath, path: $.status, equals: {literal: issued}}]}
```

Save as `checkout.flow.yaml` and check all three steps without sending requests or opening a database.

```sh
postman-g check checkout.flow.yaml
```

## Connect an MCP client

The [prebuilt CLI](#install-the-cli) includes the stdio server.
Check that `postman-g --help` lists `mcp` and your client can find `postman-g` on its `PATH`.
For Codex or Claude Code, run the matching command from your Flow directory.

```sh
codex mcp add postman-flow -- postman-g mcp --root "$PWD"
```

```sh
claude mcp add postman-flow -- postman-g mcp --root "$PWD"
```

<details>
<summary>Cursor and other MCP clients (JSON)</summary>

For Cursor, use `.cursor/mcp.json` in your project. For other clients, add `postman-flow` under `mcpServers`.
Replace `<DIR>` with the absolute path to your Flow directory. On Windows, use forward slashes, e.g. `C:/work/flows`.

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

</details>

See [server options](crates/postman-flow-mcp/README.md#host-configuration), the [Glama MCP server listing](https://glama.ai/mcp/servers/847850277/postman-gpui), or the [Awesome MCP Servers listing](https://mcpservers.org/servers/847850277/postman-gpui).
Existing `postman-flow-mcp` configurations still work.

---

[User & development guide](docs/guide.md) · [Flow CLI](crates/postman-cli/README.md) · [MCP](crates/postman-flow-mcp/README.md) · [Contributing](CONTRIBUTING.md) · [Changelog](CHANGELOG.md) · [MIT license](LICENSE)
