# F2 migration report — #269 / parent #267

Implemented in worktree branch `issues_269`, based on `e692ea7`. No commit, push,
PR, MCP/config changes, SQL implementation, or multi-domain product wiring.

## Architecture and compatibility decisions

| Crate | Responsibility |
| --- | --- |
| `common-flow` | Protocol-agnostic compiler/contracts, expression AST and evaluation, control flow, loops, deadlines, cancellation, typed values and run resources. No HTTP/SQL dependency. |
| `http-flow` | V1 document/source model, exact source diagnostics, catalog resolution, lowering to kernel contracts, HTTP request templates/signing, checks, JSONPath exports and HTTP inspection/event projection. Depends on `common-flow` and `postman-http`; no concrete client or OpenSSL. |
| `postman-flow` | Public HTTP v1 facade via `pub use http_flow::*`; no parallel compiler or execution engine. Planned shared multi-domain aggregation facade for F4 #271. |

Every successful HTTP compilation produces a kernel plan. Retained HTTP plan
metadata is used for old accessors, Debug and PartialEq and event names, never
for a second scheduler. The original source validation remains the v1 frontend
so diagnostics retain their codes, exact locations, messages and ordering.
Public source structs, fields, enums, conversions, codecs and inspection APIs
remain unchanged. `FlowPlan` also explicitly retains its unwind-safety traits:
only immutable HTTP executor snapshots can enter the private plan constructor.

V1 calls `compile_legacy_flow` and the kernel's existing legacy f64 calculation
path (`evaluate_calc` / `evaluate_legacy_json` and legacy text formatting).
It does not opt into Decimal arithmetic or two-argument round. JSON provenance
preserves `1.0`, `-0.0`, large unsigned integers and f64 serialization. The legacy
policy preserves explicit sensitivity separately from safe kernel serialization,
including unused-branch loop taint, iteration scope, built-in shadowing and
`on_error: continue` skipping the remainder of a failed iteration. Native F1
behavior remains the default for typed domains.

HTTP uses `DomainStep`, `StepContract`/Reads/Writes, `StepExecutor`, `StepContext`
and `ResourceBag`. A session hook bridges HTTP operations to the borrowed or owned
transport in the stream caller's task. `RequestPrepared` precedes I/O; kernel
deadlines continue to be polled while transport is pending. Drop synchronously
cancels the pending future. There is no spawned runtime, retry or parallel scheduler.

The v1 schema and YAML codecs are unchanged. Schema copies at the old and new
crate paths are byte-identical and tested. CORS policy headers stay visible;
authentication, secret/token/cookie fields, known secret echoes and bounded
inspection originals retain the v1 rules. The existing `postman_flow::runtime`
tracing target is preserved for CLI filters.

## Additive common-flow extensions

- `compile_legacy_flow` selects a compatibility policy in the existing compiler
  and runtime; the compiled plan privately records that policy.
- `ValueReference::Scope` supplies bounded, lazy lexical parameters and uses the
  existing expression evaluator. Both caller and local scopes are validated.
- `StepExecutor::lazy_reads` defaults to false; `StepContext::resolve`, `redact`
  and `remaining_ms` support conditional declared reads, diagnostics and deadlines.
- `RunHooks::on_inspection_context` provides borrowed lexical values to authorized
  host projections before domain execution and value events. The default is a
  no-op. Execution dependencies still must be declared in Reads.
- Structured `StepFailed`, `LoopStarted` and `LoopWaiting` events plus `LoopKind`
  carry lifecycle detail needed for faithful adapter projections.
- `FlowValue::{from_legacy_json,to_legacy_json,legacy_text,is_legacy_sensitive}`
  preserve explicit JSON/v1 projection. Optional numeric/sensitivity provenance
  also survives tagged round-trips. Debug/Serialize keep inferred taint.
- `sensitive_name` exposes the existing shared credential policy. JSON v1
  comparisons and diagnostic redaction are protocol-agnostic kernel helpers.
- The stream channel has no extra prefetch slot, preserving lifecycle boundaries.

`src/tests/compatibility.rs` exercises policy separation, f64/projection,
shadowed built-ins, Continue, lazy declarations, scoped binding validation/bounds,
deadlines, inspection scopes, explicit versus safe taint, CORS and diagnostics.
The original precise-number comparison regression also moves to `legacy_json`.

## Verification

All cargo invocations used offline mode. Final required commands:

| Exact command | Result |
| --- | --- |
| `cargo tree --offline -p common-flow` | PASS; zero HTTP or SQL dependencies. |
| `cargo test --offline -p common-flow` | PASS; 41 unit tests and 2 doc tests. |
| `cargo test --offline -p http-flow` | PASS; 99 tests: 12 unit, 82 shared v1, 4 session/API and 1 golden comparison covering 33 baseline cases. |
| `cargo check --offline -p postman-flow` | PASS. |
| `cargo clippy --offline -p common-flow --all-targets --all-features -- -D warnings` | PASS. |
| `cargo clippy --offline -p http-flow --all-targets --all-features -- -D warnings` | PASS. |
| `cargo clippy --offline -p postman-flow --lib -- -D warnings` | PASS. |
| `cargo test --offline -p postman-flow-mcp` | PASS; 5 library tests and 1 binary test; no OpenSSL dependency. |
| `cargo --offline fmt -- --check` | PASS; workspace format check (offline spelling of the requested fmt command). |

Additional commands:

| Exact command | Result |
| --- | --- |
| `cargo tree --offline -p http-flow` | PASS; no `postman-request`, `reqwest`, or `openssl-sys`, including dev dependencies. |
| `cargo check --offline -p postman-cli -p postman-flow-e2e --tests` | BLOCKED in `openssl-sys v0.9.117`: missing system pkg-config/OpenSSL development files. |
| `cargo test --offline --manifest-path target/f2/cli-audit/Cargo.toml --target-dir target/f2/audit-build` | PASS; 28 unchanged CLI library tests, 9 CLI loop-report tests, 4 E2E task-wait tests. |
| `cargo test --offline --manifest-path target/f2/desktop-audit/Cargo.toml --target-dir target/f2/audit-build` | PASS; 12 desktop document-model/request-source tests; execution model/results modules also compile. |
| `cargo test --offline -p http-flow --test parity` | PASS; exact comparisons against the base engine, including both committed flow fixtures. |
| `git diff --check` | PASS. |

The temporary audit manifests and logs are in ignored `target/f2/` within this
worktree. Their lockfiles were seeded from the workspace lockfile; final
replays verified zero registry versions outside it, and the pinned baseline
output is byte-identical to the committed golden file. The CLI harness points directly at the unchanged CLI library,
`loop_reports.rs` and E2E `meilisearch_task_waits.rs`, using their existing pure
dependencies without the unused concrete HTTP driver. The desktop harness loads
the unchanged request-source and execution model/results modules and a copy of
the document-model source with only its test-module path made absolute. It uses
the real `postman-http::HttpMethod` reexport. These checks do not claim a complete
CLI binary, live-service E2E or GPUI build. The two concrete-client socket tests
remain in `postman-flow/tests/transport.rs`; OpenSSL-dependent tests and full GUI
execution need the normal build environment.

No registry package/version was added to `Cargo.lock`: comparing package
identities with `e692ea7` finds only the new local `http-flow 0.1.4` package.
Eight moved modules (catalog, document and fields, document_wire, HTTP inspection
and inspection tests, JSONPath, validation) are byte-identical to the base.

## Baseline fidelity

`tests/parity.rs` runs the same case runner against the new adapter and recorded
outputs from `e692ea7`'s original engine. The baseline recorder lives in ignored
`target/f2/oracle`, uses the original source and dependencies without the
concrete-client dev dependency, and was executed with:

```sh
cargo run --offline --manifest-path target/f2/oracle/Cargo.toml --target-dir target/f2/oracle-build
```

Its stdout is `tests/fixtures/v1-golden.json`; expectations were never generated
from the migrated engine. Comparisons include canonical YAML, plan Debug, full
event ordering/fields, diagnostic Debug/Display, safe inspections and local
originals, request bytes, final raw JSON and explicit sensitivity. Cases cover
both committed fixtures, f64 rounding/serialization, CORS, coalesce, condition
type failures, unavailable outputs, loop limits, Continue, nested cancellation,
polling/carry failures, lazy checks, expected transport errors and escaped-secret
redaction. Deterministic mocks avoid live services and wall-clock-dependent snapshots.

The desktop dependency tree enables `serde_json/preserve_order`, which changes
the original engine's YAML and inspection strings. The ordered reference uses
the same runner against `postman-flow` at `0d857c8` with that feature enabled.
To reproduce `tests/fixtures/v1-ordered-sha256.json`, call `sort_all_objects()`
on the snapshot array and hash each case's `serde_json::to_vec` bytes with SHA-256.
JSON and YAML strings inside each snapshot are compared byte for byte.

## Downstream caller audit

The entire requested trees were searched for `postman_flow`, then direct and
imported usages were inspected. No downstream production changes are required.

| Area | Audited contract and result |
| --- | --- |
| `postman-cli` | `.http` source construction and conversions; `.http.yml` parse/compile; `FlowPlan` accessors; inputs and request options; generic Send execution stream; exhaustive report events and loop reason mapping; tracing filter. Pure library and report tests execute unchanged through the facade (37 passing). |
| `postman-flow-mcp` | Parse/write/schema APIs, source mutations, bounded `CompileEnvironment`, diagnostics and README embedding. All 6 tests pass with its real manifest. No MCP files changed. |
| `postman-flow-e2e` | Direct `LoopFinishReason` use and CLI task-wait results compile/run (4 tests). Remaining scenarios consume CLI reports and launch external services/processes; full target build stops at missing OpenSSL. |
| `postman-flow/tests` | All ten existing mock/codec/schema suites run unchanged assertions against `http-flow` (82 passing). Two real-client tests moved intact into `transport.rs`; schema test resolves the same examples from either crate manifest. Shared support and public mock transports remain unchanged. |
| Desktop `src/` | Source editing preserves every field/variant, constructors and conversions; YAML/storage/input field codecs; validation code/location mapping; catalog/loop read-only traversal; FlowPlan traits; generic Send stream and drop-based cancellation; exhaustive events/reasons and bounded inspection accessors. Twelve pure desktop tests pass and execution model/results compile. Full GPUI build/UI tests are not claimed. |

Complete direct-reference file inventory follows. Indirect consumers of the
imported types and module helpers were reviewed in the same containing modules.

```text
crates/postman-cli/src/flow_runner.rs
crates/postman-cli/src/http_file.rs
crates/postman-cli/src/lib.rs
crates/postman-cli/src/main.rs
crates/postman-cli/src/report.rs
crates/postman-cli/src/runner.rs
crates/postman-cli/tests/loop_reports.rs
crates/postman-flow-e2e/tests/meilisearch_task_waits.rs
crates/postman-flow-mcp/README.md
crates/postman-flow-mcp/src/lib.rs
crates/postman-flow/tests/advanced_features.rs
crates/postman-flow/tests/branching.rs
crates/postman-flow/tests/compiler_runtime.rs
crates/postman-flow/tests/field_expressions.rs
crates/postman-flow/tests/http_inspection.rs
crates/postman-flow/tests/inspection.rs
crates/postman-flow/tests/json_schema.rs
crates/postman-flow/tests/loops.rs
crates/postman-flow/tests/step_wire_validation.rs
crates/postman-flow/tests/support/mod.rs
crates/postman-flow/tests/transport.rs
crates/postman-flow/tests/yaml_document.rs
src/app/postman_app/flows/console/http_tests.rs
src/app/postman_app/flows/execution.rs
src/app/postman_app/flows/execution/model.rs
src/app/postman_app/flows/execution/results.rs
src/app/postman_app/flows/execution/tests.rs
src/app/postman_app/flows/execution/tests/results.rs
src/app/postman_app/flows/files.rs
src/app/postman_app/flows/files/storage.rs
src/app/postman_app/flows/files/storage/tests.rs
src/app/postman_app/flows/files/tests/acceptance.rs
src/app/postman_app/flows/inputs.rs
src/app/postman_app/flows/inputs/tests.rs
src/app/postman_app/flows/inputs/value.rs
src/app/postman_app/flows/model.rs
src/app/postman_app/flows/model/tests.rs
src/app/postman_app/flows/request_inspector.rs
src/app/postman_app/flows/request_inspector/checks.rs
src/app/postman_app/flows/request_inspector/exports.rs
src/app/postman_app/flows/request_inspector/tests.rs
src/app/postman_app/flows/request_inspector/tests/definitions.rs
src/app/postman_app/flows/request_inspector/tests/step_management.rs
src/app/postman_app/flows/request_inspector/validation.rs
src/app/postman_app/flows/request_source.rs
src/app/postman_app/flows/step_actions.rs
src/app/postman_app/flows/tests.rs
src/app/postman_app/flows/transfer.rs
src/app/postman_app/flows/transfer/tests.rs
src/app/postman_app/flows/validation.rs
src/app/postman_app/flows/validation/tests.rs
src/app/postman_app/flows/yaml.rs
src/models/flow_request.rs
src/models/flow_request/tests.rs
```

## Exact changed/added/deleted file inventory

Statuses are relative to `e692ea7`: M = modified, A = added, D = removed.
Removed facade modules now live in `http-flow`; its new runtime/lowering replace
the former execution engine. No source under CLI, MCP, E2E or desktop was edited.

```text
M Cargo.lock
M Cargo.toml
M crates/common-flow/README.md
M crates/common-flow/src/compiler.rs
M crates/common-flow/src/expression.rs
M crates/common-flow/src/inspection.rs
A crates/common-flow/src/legacy_json.rs
M crates/common-flow/src/lib.rs
M crates/common-flow/src/model.rs
M crates/common-flow/src/plan.rs
M crates/common-flow/src/runtime.rs
M crates/common-flow/src/tests.rs
A crates/common-flow/src/tests/compatibility.rs
M crates/common-flow/src/value.rs
A crates/http-flow/Cargo.toml
A crates/http-flow/F2-MIGRATION.md
A crates/http-flow/README.md
A crates/http-flow/flow-v1.schema.json
A crates/http-flow/src/calc.rs
A crates/http-flow/src/catalog.rs
A crates/http-flow/src/compiler.rs
A crates/http-flow/src/document.rs
A crates/http-flow/src/document/fields.rs
A crates/http-flow/src/document_wire.rs
A crates/http-flow/src/inspection.rs
A crates/http-flow/src/inspection/http.rs
A crates/http-flow/src/inspection/tests.rs
A crates/http-flow/src/json_path.rs
A crates/http-flow/src/lib.rs
A crates/http-flow/src/lower.rs
A crates/http-flow/src/model.rs
A crates/http-flow/src/plan.rs
A crates/http-flow/src/runtime.rs
A crates/http-flow/src/validation.rs
A crates/http-flow/tests/fixtures/v1-cases.json
A crates/http-flow/tests/fixtures/v1-golden.json
A crates/http-flow/tests/parity.rs
A crates/http-flow/tests/session.rs
A crates/http-flow/tests/v1_compat.rs
M crates/postman-flow/Cargo.toml
M crates/postman-flow/README.md
D crates/postman-flow/src/calc.rs
D crates/postman-flow/src/catalog.rs
D crates/postman-flow/src/compiler.rs
D crates/postman-flow/src/document.rs
D crates/postman-flow/src/document/fields.rs
D crates/postman-flow/src/document_wire.rs
D crates/postman-flow/src/inspection.rs
D crates/postman-flow/src/inspection/http.rs
D crates/postman-flow/src/inspection/tests.rs
D crates/postman-flow/src/json_path.rs
M crates/postman-flow/src/lib.rs
D crates/postman-flow/src/model.rs
D crates/postman-flow/src/plan.rs
D crates/postman-flow/src/runtime.rs
D crates/postman-flow/src/validation.rs
M crates/postman-flow/tests/advanced_features.rs
M crates/postman-flow/tests/json_schema.rs
M crates/postman-flow/tests/loops.rs
A crates/postman-flow/tests/transport.rs
```
