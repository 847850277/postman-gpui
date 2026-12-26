# postman-flow-mcp

After a backend change, let your AI agent run an API regression test in one Git-native YAML flow. Send an HTTP request, capture the returned ID and use SQL assertions to verify the row in SQLite or MySQL. This [account registration flow](https://github.com/847850277/postman-gpui/blob/main/crates/postman-flow/examples/multi_domain/api_db_verification.flow.yaml) checks the HTTP status, saved name and account state.

The MCP server runs as a single native `postman-g` binary without Electron. Use `--policy` to restrict targets or `--disable-run` for schema lookup and validation only.

## Connect a client

Requires Node.js 18+ and npm. Replace `<DIR>` with the absolute path to an existing directory of flows. The launcher starts `postman-g mcp` over stdio.

```sh
npx -y postman-flow-mcp --root "<DIR>"
```

**Claude Code**

```sh
claude mcp add postman-flow -- npx -y postman-flow-mcp --root "<DIR>"
```

**Codex**

```sh
codex mcp add postman-flow -- npx -y postman-flow-mcp --root "<DIR>"
```

**Cursor and other MCP clients** can use the following JSON. In Cursor, put it in `.cursor/mcp.json`. Use a literal path such as `C:/work/flows` on Windows.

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

## HTTP + SQL E2E API testing

Ask your agent to use `schema` to look up the YAML syntax, then `check` a flow for errors without executing it. Once you have reviewed the flow and host settings, `run` executes the steps and reports assertions, outputs and diagnostics.

**HTTP execution is enabled by default.** A flow can reach local services and change external state. Append these flags to the command or JSON `args` to control access.

| Flag | Effect |
| --- | --- |
| `--disable-run` | Allow `schema` and `check` while blocking execution. |
| `--policy FILE` | Limit HTTP destinations, SQL permissions and execution budgets. HTTP requires an explicit allowlist entry. |
| `--datasources FILE` | Supply host-managed SQL profiles for SQLite, MySQL or PostgreSQL. SQL defaults to read-only. With a policy, put connections in the policy and use this flag only to narrow metadata. |

Keep credentials and policy files outside the agent-writable workspace. See [host configuration](https://github.com/847850277/postman-gpui/blob/main/crates/postman-flow-mcp/README.md#host-configuration) and [runnable examples](https://github.com/847850277/postman-gpui/blob/main/crates/postman-flow-mcp/README.md#run-the-examples).

## How the launcher works

On first use it downloads the CLI for the exact npm version from [GitHub Releases](https://github.com/847850277/postman-gpui/releases), verifies the archive against that release's `SHA256SUMS` and caches the executable. Supported targets are macOS and Linux on x64 or arm64, and Windows on x64. Subsequent launches reuse the cached binary. Launcher messages go to stderr.

- `POSTMAN_FLOW_MCP_BINARY` selects a trusted local `postman-g` path and bypasses the download and cache.
- `POSTMAN_FLOW_MCP_CACHE_DIR` overrides the per-user cache directory. Use a directory only you can write to.
- `POSTMAN_FLOW_MCP_BASE_URL` replaces `https://github.com/847850277/postman-gpui/releases/download`. Use a trusted mirror serving both files under `v<version>/`.

[Source and MIT license](https://github.com/847850277/postman-gpui) · [Flow reference](https://github.com/847850277/postman-gpui/blob/main/crates/postman-flow/README.md)
