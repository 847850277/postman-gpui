# http-flow

HTTP domain adapter for F2 (#269), over the protocol-agnostic `common-flow`
microkernel. Product callers use the compatible `postman-flow` facade; this crate
can compile and execute HTTP workflows with only `postman-http::HttpTransport`.
It does not depend on a concrete HTTP client, OpenSSL, SQL, or a network service.

## Compilation and execution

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
Typed Decimal arithmetic stays opt-in in the kernel. HTTP projects structured
kernel events into the exact v1 event fields and ordering, including source-order
exports, polling waits, cancellation, and failures.

The bounded v1 `InspectionValue` API preserves explicit local originals and safe
JSON/Debug/Display output. The shared sensitive-name policy exempts CORS
`Access-Control-Allow-*` headers. Auth, secret, token and cookie values remain
redacted. The inspection hook supplies active lexical values without requiring
an HTTP copy of the loop engine.

HTTP execution intentionally keeps the `postman_flow::runtime` tracing target, so
existing CLI logging filters continue to work.

[`flow-v1.schema.json`](flow-v1.schema.json) and `http_flow::FLOW_DOCUMENT_SCHEMA_JSON`
remain pure HTTP v1 schemas. The facade's existing
[`postman-flow/flow-v1.schema.json`](../postman-flow/flow-v1.schema.json) URL now serves
a Draft 2020-12 v1/v2 union for editors; its v1 branch is checked against this file
after restoring the standalone definition names. The facade still reexports the
pure v1 constant under the original name,
and exposes the editor union as `VERSIONED_FLOW_DOCUMENT_SCHEMA_JSON`.
The MCP server defaults to a dynamic v2 schema with the selected domains, while
`schema` with `{"schema_version":1}` returns this pure v1 schema only if the server
enables HTTP and the request selects HTTP alone (`domains: ["http"]`, also the v1
default when omitted). Otherwise the request is rejected, including on a
`--domains sql` server. V2-only expressions
and SQL steps remain invalid in v1. See [`postman-flow/README.md`](../postman-flow/README.md)
for both protocols and examples.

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
