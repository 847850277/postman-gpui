# Postman GPUI

[![Downloads](https://img.shields.io/github/downloads/847850277/postman-gpui/total?v=08dc9a261f6d48efbf347e101b3f9707)](https://github.com/847850277/postman-gpui/releases)

Postman GPUI combines a native, cross-platform HTTP client built with Rust and GPUI with a
Flow DSL for repeatable HTTP workflows. Use the desktop app for interactive requests, or
`postman-g` to check and execute request files and flows from the command line.

[Download for macOS, Windows & Linux](https://github.com/847850277/postman-gpui/releases) · [Installation](docs/installation.md) · [中文](README-zh.md)

![Postman GPUI Home with shortcuts to the HTTP and Flows editors, saved requests, and a two-column Continue editing section](assets/readme/screenshot.png)

<details>
<summary>Animated interface tour with sample data</summary>

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="assets/readme/tour-en-static.svg">
  <img src="assets/readme/tour-en.svg" alt="Interface tour: Home, HTTP, Body, History, Search, Environments, cURL, Save, Cookies, Shortcuts, layouts and Flows">
</picture>

</details>

Current source supports Flow files, Check/YAML, Run/Cancel and detailed results.
Published builds can lag behind these capabilities; check the selected release's tag, notes and build metadata.
See the [release runbook](docs/releasing.md) for candidate verification.

[User & development guide](docs/guide.md) · [Flow CLI](crates/postman-cli/README.md) · [MCP](crates/postman-flow-mcp/README.md) · [Changelog](CHANGELOG.md) · [MIT license](LICENSE)
