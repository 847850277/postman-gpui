# Contributing to Postman GPUI

## Welcome & Vision

Welcome! We're building **Postman GPUI** as a fast, practical, **AI-friendly** open-source
toolkit that turns everyday API debugging into repeatable end-to-end verification.

The project moves forward on **two complementary legs**:

- **Native GPUI desktop app**: built with Rust and GPUI Kit 1.0.0 for macOS, Windows, and
  Linux. Debug HTTP requests interactively, turn them into flows in the native editor, and
  inspect every step's request, response, and typed outputs without Electron overhead.
- **Declarative, AI-friendly [Flow DSL v2](crates/postman-flow/README.md)** lets you write HTTP
  and SQL workflows in YAML. Review them in Git and run them in CI with the standalone
  [`postman-g` CLI](crates/postman-cli/README.md), which also supports plain-text `.http` files.

Because the DSL is declarative and backed by strict JSON schemas and compiler diagnostics,
humans and AI coding agents speak the exact same contract. With the [`postman-flow-mcp` server](crates/postman-flow-mcp/README.md),
agents can use `schema {}`, `check` and `run` to look up the DSL, validate flows and execute them.
The host supplies SQL connections with `--datasources`, can restrict access with `--policy`
and can disable execution with `--disable-run`.

**Everyone is welcome to jump in!** Whether you enjoy backend systems, DSL/compiler design,
CLI ergonomics, testing, native GPUI interfaces, or crisp documentation and examples, there is
meaningful, well-scoped work waiting for you here.

## Where You Can Contribute

The desktop app lives in `src/`. Every crate under `crates/` is headless and free of
GPUI dependencies. Once dependencies are built, focused unit tests can run in seconds
without a display server or desktop libraries.

| Area | What you can work on |
| --- | --- |
| [`src/`](src/) | Desktop HTTP workspace, native Flow editor and result views |
| [`postman-http`](crates/postman-http/) | HTTP request and response types, errors and the transport interface |
| [`postman-request`](crates/postman-request/) | HTTP client, cookies, redirects and multipart uploads |
| [`common-flow`](crates/common-flow/) | Shared compiler, expressions, control flow and execution |
| [`http-flow`](crates/http-flow/) | HTTP protocol, response inspection and legacy v1 compatibility |
| [`sql-flow`](crates/sql-flow/) | Parameterized SQL, transactions and SQLite/MySQL drivers |
| [`postman-flow`](crates/postman-flow/) | File composition, schemas and the multi-domain compiler and runtime |
| [`postman-cli`](crates/postman-cli/) | `postman-g` commands, `.http` parsing and test reports |
| [`postman-flow-mcp`](crates/postman-flow-mcp/) | Agent tools, validation and host execution policy |
| [`postman-flow-e2e`](crates/postman-flow-e2e/) | Integration suites against open-source services |
| [`fuzz/`](fuzz/) | Standalone workspace for fuzzing parsers and expressions |
| [`docs/`](docs/) | User guides, developer references and release checks |

## Finding & Claiming an Issue

1. Browse open issues labeled [good first issue](https://github.com/847850277/postman-gpui/issues?q=is%3Aopen+is%3Aissue+label%3A%22good+first+issue%22).
2. Read the comments and check for an assignee or linked pull request before claiming
   a task. If someone has started, ask where you can help.
3. Claim an available issue with a short comment about your scope and test plan.
   For a larger idea, propose a small first PR that reviewers can try on its own.

A comment can be as simple as “I’ll add a test for repeated headers across redirects
in `postman-request` and use it to reproduce the bug before changing the client.”

## Local Setup & Fast Verification

Run commands from the repository root. With rustup installed, [`rust-toolchain.toml`](rust-toolchain.toml)
selects **Rust 1.100.0** with `rustfmt` and `clippy`.

### Start with a headless crate

`postman-http` has zero external dependencies—it builds and tests in seconds. Try its unit
tests, formatting, and lint checks first, then swap in the crate you are working on.

```sh
cargo test --locked -p postman-http
cargo fmt -p postman-http -- --check
cargo clippy --locked -p postman-http --all-targets -- -D warnings
```

### Try a Flow without contacting a service

Write new HTTP workflows with `schema_version: 2` and step-level `kind: http`.
Run `postman-g check crates/postman-flow/examples/flows/` to compile the
[HTTPBingo examples](crates/postman-flow/examples/flows/) offline without SQL.
Keep [legacy v1 test data](crates/postman-flow/tests/fixtures/v1/) separate from
the executable examples. See the [upgrade table](crates/postman-flow/README.md#upgrading-http-flows-from-v1-to-v2)
and [editor schema](crates/postman-flow/flow-v1.schema.json) when updating examples.

The [account verification example](crates/postman-flow/examples/multi_domain/api_db_verification.flow.yaml)
registers an account over HTTP, checks the stored row with SQL and sends those values
back to the API. Use `check` to compile all three steps without sending a request or
opening a database connection.

```sh
cargo run --locked -p postman-cli --bin postman-g -- check \
  crates/postman-flow/examples/flows/ crates/postman-flow/examples/multi_domain/api_db_verification.flow.yaml
cargo test --locked -p postman-flow --no-default-features --features http --test versioned_schema --example run_yaml
```

### Choose checks for your change

- **HTTP transport** tests that start local servers need permission to bind loopback ports.
- **Desktop** contributors on Linux should install the [native dependencies](docs/installation.md#linux).
  Use [editor regression checks](docs/editor-state.md#regression-checks) for focused tests
  and [build from source](docs/guide.md#build-from-source) for the app and full workspace suite.
- **End-to-end tests** use dedicated services. Follow the [suite setup](crates/postman-flow-e2e/README.md)
  for the service you’re testing.
- **Fuzzing** uses nightly Rust and `cargo-fuzz` in a [separate workspace](fuzz/README.md).
- **Documentation** links and heading anchors can be checked with Python alone.

```sh
python3 -m unittest discover -s scripts/tests -p test_release.py -k documentation_links -v
```

## Pull Request Expectations

- Link the related issue and explain the behavior before and after the change.
  Keep each PR focused on one fix or improvement.
- Cover bug fixes with regression tests. For new behavior, include tests and an example.
  List the commands you ran, their results and any checks you couldn’t run.
- Keep GPUI dependencies in the desktop app. Shared engines, the CLI, MCP server
  and test crates must remain usable without a graphical environment.
- Use synthetic or redacted data in fixtures, logs, screenshots and PR descriptions.
  Never commit real credentials, tokens, cookies or private connection strings.

Not sure where to start? Drop a comment on any [good first issue](https://github.com/847850277/postman-gpui/issues?q=is%3Aopen+is%3Aissue+label%3A%22good+first+issue%22)
or open a new issue with your idea—we're always happy to help you pick a crate and get set up.
