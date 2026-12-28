# Postman GPUI

[![下载量](https://img.shields.io/github/downloads/847850277/postman-gpui/total?v=08dc9a261f6d48efbf347e101b3f9707)](https://github.com/847850277/postman-gpui/releases)

Postman GPUI 既是 **基于 Rust + GPUI 的原生跨平台接口客户端**，
也是 **Git 原生、AI 友好的 HTTP + SQL 端到端（E2E）Flow 工具链**。

[下载 macOS、Windows 与 Linux 版本](https://github.com/847850277/postman-gpui/releases) · [安装说明](docs/installation.md) · [MCP 快速接入](#接入-mcp-客户端) · [English](README.md)

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="assets/readme/tour-zh-static.svg">
  <img src="assets/readme/tour-zh.svg" alt="界面导览：首页、HTTP、Body、历史、搜索、环境、cURL、保存、Cookie、快捷键、分屏与 Flows">
</picture>

*导览使用示例数据。发布包可能尚未包含[最新源码](https://github.com/847850277/postman-gpui)中的功能。
请以所用版本的发布说明和构建信息为准。另见[发布流程](docs/releasing.md)。*

- **原生 GPUI 桌面端** — 交互式调试 HTTP 请求，操作流畅，无 Electron 运行时开销。
  在可视化编辑器中编排并运行 Flow，查看每一步的耗时和响应。
- **Git 原生的 HTTP + SQL E2E 测试** — 用 [Flow DSL](crates/postman-flow/README.md) 串联 HTTP 请求与 SQL 断言。
  在 PR 中直接审阅纯文本 `.http` 请求和 `.flow.yaml` 流程，
  用无头 CLI `postman-g` 在 CI 中跑回归测试。
- **为 AI 协作而设计** — `postman-g mcp` 提供 `schema`、`check`、`run` 三个工具，
  供 AI 查询[统一的 JSON Schema](crates/postman-flow/flow-v1.schema.json)、校验和执行 E2E 流程。
  HTTP 默认可执行，SQL 通过 `--datasources` 配置连接后即可执行。
  用 `--policy` 限制访问范围，或用 `--disable-run` 关闭执行。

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

## 20 行串起 HTTP → SQL → HTTP

从结账响应中提取 `order_id`，在 SQLite 中断言该订单恰好有一张发票，
再用查到的发票号（`scalar`）通过 HTTP 获取发票详情。

```yaml
schema_version: 2
datasources: {db: {dialect: sqlite}}
flow:
  name: Verify checkout
  steps:
    - {id: checkout, kind: http, method: POST,
       url: "https://shop.example/checkout",
       checks: [{kind: status, equals: 201}],
       exports: [{name: order_id, path: $.order_id}]}
    - id: invoice
      kind: sql
      datasource: db
      dialect: sqlite
      sql: SELECT number FROM invoices WHERE order_id = :id
      params: {id: {step: checkout, output: order_id}}
      assertions:
        - {actual: {kind: row_count}, predicate: eq, expected: {literal: 1}}
    - {id: fetch, kind: http, method: GET,
       url: {concat: ["https://shop.example/invoices/", {step: invoice, output: scalar}]},
       checks: [{kind: status, equals: 200}]}
```

保存为 `checkout.flow.yaml`，用以下命令校验这三个步骤。校验期间不会发送请求或连接数据库。

```sh
postman-g check checkout.flow.yaml
```

## 接入 MCP 客户端

如果本机有 Node.js 18+，可直接用 [`npx` 启动器](npm/postman-flow-mcp/README.md) 零安装启动（首次自动下载、SHA-256 校验并缓存原生 `postman-g` 二进制）。进入 Flow 所在目录后执行：

```sh
claude mcp add postman-flow -- npx -y postman-flow-mcp --root "$PWD"
```

```sh
codex mcp add postman-flow -- npx -y postman-flow-mcp --root "$PWD"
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
      "command": "npx",
      "args": ["-y", "postman-flow-mcp", "--root", "<DIR>"]
    }
  }
}
```

如果已安装[预编译的 CLI](#安装-cli) 或不希望依赖 Node.js，将 `npx -y postman-flow-mcp` 替换为 `postman-g mcp`（`"command": "postman-g"`，`"args": ["mcp", "--root", "<DIR>"]`）即可。

</details>

更多选项请参考[服务参数](crates/postman-flow-mcp/README.md#host-configuration)，也可查看 [Glama MCP 收录页](https://glama.ai/mcp/servers/847850277/postman-gpui) 或 [Awesome MCP Servers 收录页](https://mcpservers.org/zh-CN/servers/847850277/postman-gpui)。
原有的 `postman-g mcp` 和独立 `postman-flow-mcp` 配置仍然可用。

---

[使用与开发指南](docs/guide-zh.md) · [Flow CLI](crates/postman-cli/README.md) · [MCP](crates/postman-flow-mcp/README.md) · [参与贡献](CONTRIBUTING.md) · [更新日志](CHANGELOG.md) · [MIT 许可](LICENSE)
