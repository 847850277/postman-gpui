# Flow DSL v2 scope and cleanup contracts

`kind: group` contains ordered `steps` and optional `exports` (a list of
`{name, value}` pairs). Child outputs are lexical: only declared group exports
are available after the group. IDs remain unique throughout a compiled plan.
Groups do not consume the three-level loop nesting allowance. All groups,
ordinary actions, and cleanup actions count towards the compile-time step
limit; structural nesting is limited to 64 levels.

Every step, group, and the flow can declare `finally: {steps: [...]}`. `finally`
is the only spelling; `teardown` is rejected. Cleanup runs once after a scope
has started, on success, failure, or cooperative cancellation. Nested scopes
unwind from the inside out. A false `when` or a scope never entered does not
start its cleanup. A loop's cleanup runs once at its boundary; cleanup on its
child steps runs once per started iteration, including `on_error: continue`.

Cleanup sees its scope's inputs and available outputs, including group children.
Failed or skipped outputs remain unavailable. Use explicit `coalesce` fallbacks
when a cleanup input may be absent. Cleanup-local outputs never escape. Group
exports are published only when the body and cleanup succeed. Sensitivity and
redaction apply equally to cleanup reads, exports, logs, and failure diagnostics.

Cleanup defaults to `timeout_ms: 5000` and `max_steps: 1000`; allowed values are
1–60000 ms and 1–10000 attempted actions. Nested cleanup also consumes the
enclosing cleanup budget. Ordinary cancellation stops body work but is shielded
during cleanup. Cleanup continues through ordinary action failures within its
budget. `CleanupTimeout` and `CleanupStepLimit` are secondary failures with
`phase: cleanup`. A prior failure or cancellation is preserved; cleanup failure
after a successful body fails the scope. Successful cleanup never clears failure.

Hosts must drain the event stream after cancellation to observe cleanup. GPUI
does so. MCP has a separate host `budgets.cleanup_timeout_ms` (default 5000,
maximum 60000) after its run timeout, and reports `HostCleanupTimeout` if it
must drop a still-pending stream. HTTP allowlists, per-request limits, and SQL
write policies remain active. Kernel events delimit groups and cleanup; CLI
and MCP reports include cleanup results and group paths. GPUI preserves source
YAML and exposes generic read-only cleanup results.

Direct stream drop or process termination cannot await DSL cleanup. Synchronous
resource guards remain the fallback. SQL `DirtyResource` only protects
uncommitted explicit transactions: DSL cleanup does not imply a transaction or
automatically undo committed SQL writes or HTTP effects. Run finish hooks run
after DSL cleanup and retain their existing rollback/discard contract. v1 is
unchanged and rejects v2-only syntax.

## Pure assertions and collection expressions

`{kind: assert, id: invariant, condition: {eq: [{input: expected}, {literal: 7}]}}`
uses the shared `ConditionExpr`. True succeeds, false fails with
`AssertionFailed`, and evaluation/type/availability errors fail with
`AssertionEvaluation`. Short-circuiting and static reference checks are the same
as `when`; a false assertion is a real failure and participates in loop failure
capture. CLI and MCP use lazy HTTP clients, so pure flows initialize no client
and acquire no SQL connection. No scripting or external process is involved.

`{len: EXPR}` counts Unicode scalar values in a string (not grapheme clusters or
bytes), elements in an array, or keys in an object. Null, booleans, numbers,
bytes, and timestamps are type errors. A length operand is limited to 1 MiB of
UTF-8 text or 100000 collection members. `{get: {value: EXPR, path: [items, 0,
id]}}` traverses object string keys and non-negative array indices. Paths have
1–64 segments and keys at most 4096 bytes. Missing keys and out-of-range indices
are unavailable; wrong container types are errors; explicit null stays a value.
Existing `coalesce` still selects the first successfully resolved candidate,
including null, and conservatively retains taint from unavailable candidates.
Expressions are limited to 64 nested levels and 10000 AST nodes. These limits
do not change legacy calc behavior or its parsing/coercion rules.

## Typed HTTP JSON checks

The seven existing check kinds remain supported. v2 additionally accepts:

```yaml
checks:
  - {kind: json, path: '$.items[*].id', predicate: len, expected: {literal: 2}}
  - {kind: json, path: '$.count', predicate: gte, expected: {literal: 1}}
  - {kind: json, path: '$.optional', predicate: exists}
  - {kind: json, path: '$.name', predicate: matches, pattern: '^[a-z]+$'}
```

`eq/ne/gt/gte/lt/lte/in/len` require `expected`, evaluated in the caller's usual
input/earlier-output scope. `exists/not_null` take neither operand field.
`matches` requires a literal `pattern`. No response fields become implicit
flow inputs. Comparisons preserve numeric/string distinctions, Int/Decimal
precision, and lexical string ordering. `in` requires an array of at most
100000 expected values; `len` compares the selected value's length to the
expected number. `exists` is true for explicit null; `not_null` is false for
null or a missing path. For wildcards, existence requires at least one match.
Other missing-path or type errors produce `HttpCheckEvaluation`. False checks
produce `HttpCheck`. Reports never include raw operands or regex patterns.

Regex uses Rust's bounded automata implementation, with no backreferences,
lookaround, or unbounded backtracking. Limits: 4096 pattern bytes, 64 pattern
nesting levels, 1 MiB compiled size, 2 MiB DFA cache, 1 MiB input. Patterns are
compiled before I/O; regex matches are unanchored unless explicitly anchored.

v2 JSONPath checks and exports accept `$`, dotted keys, non-negative indices,
bracket-quoted keys (`$['a.b']` or `$["a.b"]`) and `[*]`. Double-quoted keys use
JSON escapes; single-quoted keys support escaped quote and backslash. Filters,
recursive descent, slices, unions, and negative indices are rejected. Ordinary
paths select one value or are missing; any wildcard returns an array, including
zero/one matches. Missing branches are omitted; object wildcard keys are
visited lexically. Limits: 4096 path bytes, 64 segments, 100000 visited nodes,
10000 selected values, 2 MiB selected serialized values, and 8 MiB response text
for typed checks. Selected values and all derived results retain sensitivity.
v1 keeps its original JSONPath parser and seven check families unchanged.

## SQL JSON helper boundary

`json_extract`, `json_type`, `json_valid`, `length`, and `char_length` remain in
the conservative SQL function allowlist; runtime availability depends on the
selected database dialect. `json_length` (MySQL) and `json_array_length`
(SQLite) are intentionally deferred and remain rejected, along with arbitrary
or stateful functions and table functions. Pure JSON response validation belongs
in the DSL expressions/checks above and requires no database round trip.

## Encoding and explicit conversions

`{to_string: EXPR}`, `{to_int: EXPR}`, and `{to_decimal: EXPR}` preserve sensitive
flags and have no locale or floating-point intermediate. `to_string` accepts
String (spelling unchanged), Int, Decimal, and Bool (lowercase). Unlike the
existing general `{string: ...}` formatter it rejects null, collections, bytes,
and timestamps. `to_int` accepts Int, integral Decimal, or string matching
`[+-]?[0-9]+`; it checks the complete i128 range and never truncates fractions.
Text `1.0` or `1e2` must first go through `to_decimal` before `to_int`.
`to_decimal` accepts Int exactly, Decimal unchanged, or decimal text matching
`[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?`.
Whitespace, non-finite text and unsupported types are errors. Limits: 4096 input
bytes, 4096 coefficient digits, absolute exponent/scale 4096, 8194 rendered
result bytes. Invalid operands remain categorical evaluation failures and never
appear in diagnostics. No automatic JSON equality coercion is added. Existing
`string`, `concat`, legacy calc, and SQL `column_types` remain compatible.

`{url_encode: {value: EXPR, mode: component}}` requires String and defaults to
`component`. It encodes UTF-8 bytes with uppercase `%HH`, preserving RFC 3986
unreserved characters (`A-Z a-z 0-9 - . _ ~`) and using `%20` for space. Mode
`form` preserves alphanumeric characters and `* - . _`, uses `+` for space,
`%2B` for a literal plus, and `%7E` for tilde. A literal percent is data and
becomes `%25`; already encoded strings are not detected or decoded. Empty strings
are valid, null is rejected, and input is bounded to 1 MiB (result at most 3 MiB).

HTTP templates support ordered `query: [{name: EXPR, value: EXPR}]` and
`body: {kind: url_encoded, fields: [{name: EXPR, value: EXPR}]}`. Duplicates and
empty keys/values are retained in source order. Entries accept the bounded scalar
formatter used by `to_string`; null and collections fail before transport I/O.
Each list has at most 1000 entries and each joined encoded list at most 4 MiB.
Query uses component mode; fields use form mode. Query entries append to existing
encoded query text before the fragment, adding only the necessary `?` or `&`.
Existing text is never decoded, reordered, or encoded again. The fragment stays
in an unsigned request URL and is never sent by the transport; signing strips
it using the existing signing contract.

Structured form bodies generate `Content-Type: application/x-www-form-urlencoded`
only when no Content-Type is present. Explicit headers are respected without
adding a duplicate. Encoding finishes before HMAC signs the query and body.
The existing `body: {kind: url_encoded, value: EXPR}` remains pre-encoded text
with its existing header behavior. `value` and `fields` are mutually exclusive.
All new forms share compile/reference checks, Schema/YAML, CLI/MCP reports, and
GPUI lossless read-only projection. Raw and transformed sensitive values are
protected in every report and inspection view.
