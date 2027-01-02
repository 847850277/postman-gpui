# Postman GPUI

[![下载量](https://img.shields.io/github/downloads/847850277/postman-gpui/total?v=08dc9a261f6d48efbf347e101b3f9707)](https://github.com/847850277/postman-gpui/releases)

Postman GPUI 既是 **基于 Rust + GPUI 的原生跨平台接口客户端**，
也是 **Git 原生、AI 友好的 HTTP + SQL 端到端（E2E）Flow 工具链**。

[下载 macOS、Windows 与 Linux 版本](https://github.com/847850277/postman-gpui/releases) · [安装说明](docs/installation.md) · [MCP 快速接入](#接入-mcp-客户端) · [English](README.md)

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="assets/readme/tour-zh-poster.png">
  <img src="assets/readme/tour-zh.gif" alt="界面导览：首页、HTTP、Body、历史、搜索、环境、cURL、保存、Cookie、快捷键、分屏与 Flows">
</picture>

[高清 MP4](assets/readme/tour-zh.mp4) · *导览使用示例数据。发布包可能尚未包含[最新源码](https://github.com/847850277/postman-gpui)中的功能。请以所用版本的发布说明和构建信息为准。另见[发布流程](docs/releasing.md)。*

- **原生 GPUI 桌面端** — 交互式调试 HTTP 请求，操作流畅，无 Electron 运行时开销。
  在可视化编辑器中编排并运行 Flow，查看每一步的耗时和响应。
- **Git 原生的 HTTP + SQL E2E 测试** — 用 [Flow DSL v2](crates/postman-flow/README.md) 串联 HTTP 请求与 SQL 断言。
  在 PR 中直接审阅纯文本 `.http` 请求和 `.flow.yaml` 流程，
  用无头 CLI `postman-g` 在 CI 中跑回归测试。
- **为 AI 协作而设计** — `postman-g mcp` 提供 `schema`、`check`、`run` 三个工具，
  先用 `schema {}` 获取当前启用域的 v2 Schema，再用 `check` 校验，最后用 `run` 执行。
  HTTP 默认可执行，SQL 通过 `--datasources` 配置连接后即可执行。
  用 `--policy` 限制访问范围，或用 `--disable-run` 关闭执行。

## 安装桌面端

从 [GitHub Releases](https://github.com/847850277/postman-gpui/releases) 下载适用于 macOS、Windows 或 Linux 的 Postman GPUI 桌面端。
在 Windows（x86_64）上也可以用 **WinGet** 安装。

```powershell
winget install 847850277.PostmanGPUI
```

## 安装 CLI

**Homebrew**（macOS 或 x86_64 Linux）

```sh
brew install 847850277/tap/postman-g
```

**Windows PowerShell**（x86_64）

```powershell
irm https://raw.githubusercontent.com/847850277/postman-gpui/main/install.ps1 | iex
```

**Bash**（macOS 或 Linux）

```sh
curl -fsSL https://raw.githubusercontent.com/847850277/postman-gpui/main/install.sh | bash
```

也可以[用 Cargo 安装](docs/installation.md#install-with-cargo)或[下载预编译压缩包](docs/installation.md#download-prebuilt-binary)。
在 GitHub Actions 中可用 [setup-postman-g](docs/installation.md#github-actions) 一步安装。
安装后运行 `postman-g --help` 验证。

## 离线校验 HTTP 流程

纯 HTTP 流程也使用 `schema_version: 2`。[最小示例](crates/postman-flow/examples/flows/httpbingo_minimal.http.yml)
将 `kind: http` 直接写在步骤下，先提取 UUID，再通过 POST 复用它。
在仓库根目录运行以下命令即可校验全部八个示例，无需配置 SQL，也不会发送请求。

```sh
postman-g check crates/postman-flow/examples/flows/
```

[编辑器 Schema](crates/postman-flow/flow-v1.schema.json) 按文档版本选择 v2 分支。
已有 v1 流程请参考[手动升级指南](docs/guide-zh.md#从-v1-手动升级-http-流程到-v2)。

## 24 行串起 HTTP → SQL → HTTP

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="assets/readme/e2e-demo-poster.png">
  <img src="assets/readme/e2e-demo.gif" alt="Codex 通过 postman-g mcp 校验结账 Flow，依次检查 POST 响应、SQLite 发票记录和 GET 回读结果。落库金额差一分就会让 CI 失败。">
</picture>

[高清 MP4（23 秒）](assets/readme/e2e-demo.mp4) · 在 CI 中做后端 E2E 回归。串联 HTTP 请求，用 JSONPath 校验响应，再用参数化 SQL 验证 SQLite、MySQL 或 PostgreSQL 中的落库数据。

确认结账响应的状态为 `paid` 并提取 `order_id`。在 SQLite 中校验该订单恰好有一张发票，
且 `status` 为 `issued`、`amount_cents` 为 `4900`。将发票号导出为 `invoice_no`，
再通过 HTTP 回读发票，核对订单 ID 和发票状态。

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

保存为 `checkout.flow.yaml`，用以下命令校验这三个步骤。校验期间不会发送请求或连接数据库。

```sh
postman-g check checkout.flow.yaml
```

## 接入 MCP 客户端

[预编译的 CLI](#安装-cli) 已包含 stdio 服务。
运行 `postman-g --help`，确认命令列表包含 `mcp`，并确保客户端能在 `PATH` 中找到 `postman-g`。
使用 Codex 或 Claude Code 时，进入 Flow 所在目录，执行对应的命令。

```sh
codex mcp add postman-flow -- postman-g mcp --root "$PWD"
```

```sh
claude mcp add postman-flow -- postman-g mcp --root "$PWD"
```

<details>
<summary>Cursor 和其他 MCP 客户端的 JSON 配置</summary>

Cursor 使用项目下的 `.cursor/mcp.json`。其他客户端可在 `mcpServers` 下添加 `postman-flow`。
将 `<DIR>` 替换为 Flow 目录的绝对路径。Windows 路径请用正斜杠，例如 `C:/work/flows`。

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

更多选项请参考[服务参数](crates/postman-flow-mcp/README.md#host-configuration)，也可查看 [Glama MCP 收录页](https://glama.ai/mcp/servers/847850277/postman-gpui) 或 [Awesome MCP Servers 收录页](https://mcpservers.org/zh-CN/servers/847850277/postman-gpui)。
原有的独立 `postman-flow-mcp` 配置仍然可用。

---

[使用与开发指南](docs/guide-zh.md) · [Flow CLI](crates/postman-cli/README.md) · [MCP](crates/postman-flow-mcp/README.md) · [参与贡献](CONTRIBUTING.md) · [更新日志](CHANGELOG.md) · [MIT 许可](LICENSE)
