# http-flow

For HTTP workflows, start with [Flow DSL v2](../postman-flow/README.md#http-workflows-in-v2).
Use `schema_version: 2` and put `kind: http` on the step alongside `method` and
`url` or `api` and `bindings`. Check the [HTTPBingo examples](../postman-flow/examples/flows/)
from the repository root without configuring SQL.

```sh
postman-g check crates/postman-flow/examples/flows/
```

In Rust, use `postman_flow::multi` with `DomainSet::HTTP`. This crate supplies
HTTP protocol support and the legacy HTTP API on top of [common-flow](../common-flow/README.md).
It depends on the `postman_http::HttpTransport` interface and requires no concrete
client, OpenSSL, SQL or network service.

## Schema discovery

The [editor schema](../postman-flow/flow-v1.schema.json) selects the v2 branch
by document version. MCP `schema {}` returns v2 for the enabled domains.
Use `schema {"domains":["http"]}` for HTTP alone, `check` for offline compiler
diagnostics and `run` to execute. See the [manual v1 upgrade](../postman-flow/README.md#upgrading-http-flows-from-v1-to-v2)
before the planned v0.1.9 cutover.

## Legacy HTTP compilation and execution

The YAML v1 codecs and source model retain their public shape. The source
compiler preserves v1 diagnostics, field paths, catalog validation and immutable
request snapshots. `lower` translates the validated source into common expression
and condition ASTs, loop actions, and HTTP `DomainStep` contracts. Every executable
plan contains a successfully compiled `common-flow::FlowPlan`. Retained source
metadata supports the old `FlowPlan` accessors, equality and Debug representation;
it is not an alternative execution plan.

HTTP contracts declare request/check expressions in `Reads` and response exports
in `Writes`. Catalog parameters use lazy lexical scopes in the kernel. The
executor uses declared lazy reads so missing exports can be handled by coalesce
and response checks are evaluated at their original execution point. HTTP owns
URL/header/body rendering, signing, response checks, JSONPath exports, and bounded
request/response inspection. The kernel owns all expression evaluation, control
flow, iteration scopes, output availability and deadlines.

A run hook installs an HTTP session in `ResourceBag`. A bounded channel bridges
HTTP operations to the caller-supplied, possibly borrowed transport. Both the
kernel and transport run in the caller's stream polling task. `RequestPrepared`
is yielded before transport I/O; pending I/O is polled together with kernel
deadlines. Dropping the stream drops the pending transport future synchronously.
No background task, scheduler or retry is introduced.

## Compatibility

`common-flow::compile_legacy_flow` selects v1 behavior on the shared engine:
legacy f64 `calc` and single-argument `round`, original JSON number projection,
explicit sensitivity flags, shadowable built-ins, and v1 loop/error semantics.
V2 uses Decimal arithmetic by default. HTTP projects structured
kernel events into the exact v1 event fields and ordering, including source-order
exports, polling waits, cancellation, and failures.

The bounded v1 `InspectionValue` API preserves explicit local originals and safe
JSON/Debug/Display output. The shared sensitive-name policy exempts CORS
`Access-Control-Allow-*` headers. Auth, secret, token and cookie values remain
redacted. The inspection hook supplies active lexical values without requiring
an HTTP copy of the loop engine.

HTTP execution intentionally keeps the `postman_flow::runtime` tracing target, so
existing CLI logging filters continue to work.

This crate's [flow-v1.schema.json](flow-v1.schema.json) and
`http_flow::FLOW_DOCUMENT_SCHEMA_JSON` describe legacy HTTP v1 alone.
The facade reexports this constant and exposes the versioned editor schema
as `VERSIONED_FLOW_DOCUMENT_SCHEMA_JSON`.

## Offline regression tests

Run `cargo test --offline -p http-flow` without a concrete HTTP client.

- `v1_compat.rs` includes all ten authoritative facade mock/codec/schema suites
  directly, so their original assertions execute against this adapter. The two
  tests requiring `postman-request` remain in the facade's `tests/transport.rs`.
- `parity.rs` compares full event streams, diagnostics, immutable-plan Debug,
  canonical YAML, inspections and originals, request bytes, raw outputs and
  sensitivity with golden snapshots recorded from base commit `e692ea7` using
  the same runner. Cases include both committed `tests/fixtures/flows` documents.
  Golden expectations must be generated with the base engine, never the new one.
  The second golden fixture, `v1-ordered-sha256.json`, was recorded against
  `postman-flow` at commit `0d857c8` with `serde_json/preserve_order` enabled.
- `session.rs` tests an indefinitely pending mock transport, enclosing deadlines,
  lazy start, synchronous stream-drop cancellation, and schema equality.
- The moved unit tests cover bounded inspection and credential discovery.
