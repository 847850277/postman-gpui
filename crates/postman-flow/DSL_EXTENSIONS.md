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
enclosing cleanup budget. An attempted action is charged only after all active
cleanup deadlines and step budgets accept it; an inner rejection does not spend
an outer slot. Ordinary cancellation stops body work but is shielded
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
precision, and lexical string ordering. v2 checks select original JSON fragments
and parse number tokens directly into bounded Decimal values, including nested
objects and wildcard results; binary floating-point rounding is never an
intermediate step. Selected operands have at most 64 nesting levels and 100000
nodes, and numbers use the explicit decimal conversion budgets below. `in` requires an array of at most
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
protected in every report and inspection view. Structured parameters register
both their evaluated raw values and their encoded spellings before preparing a
preview. If a declared sensitive response export cannot be selected, the run's
HTTP inspector suppresses ordinary previews and classifies subsequent outputs
conservatively; an unavailable path is never permission to display an echo.


## Static modules and typed calls

Imports are explicit workspace-root-relative files, with aliases unique within
one document. API catalogs use `schema_version: 2`, an `apis` map in the existing
inline API format, and optional API-only imports. Store them under `apis/` with an
`.apis.yml` or `.apis.yaml` suffix. An import `{kind: apis, path: apis/shared.apis.yml}`
aliased as `shared` exposes `api: shared::fetch`; collisions with inline names are
errors. Nested catalog imports retain each alias segment. There is no directory
scan, implicit import, remote import, or runtime filesystem access.

```yaml
schema_version: 2
imports:
  reusable: {kind: subflow, path: modules/reusable.flow.yml}
flow:
  name: Caller
  steps:
    - id: first
      kind: subflow
      module: reusable
      bindings: {value: {literal: 7}}
  outputs:
    - name: result
      value: {step: first, output: result}
```

A subflow file is a regular v2 document. When called as a module, every input and
output must declare `type` (`null`, `bool`, `int`, `decimal`, `string`, `bytes`,
`timestamp`, `array`, or `object`). Missing defaults mean required arguments;
unknown bindings, missing types, duplicate names and invalid defaults are errors.
Types are exact, without implicit coercion. Constant bindings/exports are checked
at compilation; dynamic argument/export types are checked at execution. A boundary
failure uses `SubflowType`, omits values, runs cleanup, and publishes no call outputs.

```yaml
schema_version: 2
flow:
  name: Reusable
  inputs: [{name: value, type: int}]
  steps:
    - id: check
      kind: assert
      condition: {gte: [{input: value}, {literal: 0}]}
  outputs: [{name: result, type: int, value: {input: value}}]
```

Only declared inputs, built-ins and local step exports exist inside a call.
Caller inputs, step outputs and API catalogs are not ambient. Expanded IDs use
`call::child`, recursively; module-local IDs use ASCII letters/digits/underscore/
hyphen (up to 128 bytes). References and calc output variables are qualified,
literal strings are not. Only declared exports escape. Argument/control taint and
sensitive unavailable exports propagate monotonically, including coalesce fallbacks.
Callee flow cleanup runs in its lexical scope; call-site `finally` runs in the
caller scope. After a successful body, callee cleanup and output type checks,
call-site cleanup can read the declared outputs through a temporary call-local
projection. Both cleanup phases precede public output publication. Failed or
blocked calls never expose outputs to call-site cleanup.

A SQL module declares credential-free datasource requirements and the call supplies
`resources: {local_profile: caller_profile}`. Bindings are exact and aliases may
not collapse two module profiles onto one host profile. Dialect, write permissions,
table allowlists and sensitivity must be covered by the caller and host. SQL
transactions use a structured key containing the lexical call path and the local
transaction name as separate fields, with no delimiter-based concatenation. A child cannot enlist in, commit or roll
back a caller transaction; nested transactions on the same datasource remain
forbidden. Unclosed child transactions remain subject to the SQL run-finish
rollback/error guard. No implicit commit or distributed transaction is introduced.

`Document::assemble` / `compile_with_resolver` snapshot dependencies before pure
compilation. `ModuleWorkspace` performs bounded regular-file reads; on Unix every
component is opened relative to a pinned directory descriptor with `NOFOLLOW`.
Absolute paths, dot components, empty components, backslashes, NULs and platform
prefixes are rejected. Imports and CLI entries under an explicit `--root` are never followed through
symlinks, including entries without imports and legacy `.http` inputs. Default limits
are 16 import/call levels, 128 files including the entry, 8 MiB total source and
expanded source, 2 MiB per file, 10,000 expanded steps including repeated calls
and cleanup, and 4,096 graph visits. Hosts may lower these budgets. Cycles in all
declared imports are checked, including unused imports. Every imported definition is also statically compiled,
including unused subflows, under a separate aggregate expansion budget with the
same limits. Parsed definitions, checked interfaces and dependency declarations
are cached per file; aliases never reparse or recheck interfaces. Each interface
constructs its input type table once. Parsing and deep snapshot copies share an
additional non-resetting work budget of twice the source-byte limit, charged
before the work begins (`ModuleValidationBudget`). Definition validation checks declared capabilities; call compilation
additionally checks the caller and host resource policies. Assembly diagnostics carry
relative definition file/field and import/call chain; runtime step metadata carries
the same identity without absolute host paths.

CLI `check` and `run` share this resolver. `--root DIRECTORY` controls the workspace;
by default it is the entry file's parent. MCP uses its configured `--root` for both
inline drafts and saved paths. Flow Studio uses the saved entry's parent, retains
module YAML losslessly, and projects calls/expanded children as read-only results.
A dependency edit or removal cannot alter an already compiled plan. Single-file
v1 and v2 documents retain their existing semantics.

## Preconditions and known assertion failures (v2)

Use `when` for optional branching, `precondition` for a required scenario that
cannot run, a plain `assert` for an invariant, and `known_issue` for a narrowly
identified assertion defect. The original assertion remains unchanged.

```yaml
precondition:
  condition: {eq: [{input: ready}, {literal: true}]}
  reason: Required sample is available
known_issue:
  reference: '#123'
  reason: Tracked contract mismatch
  expected: {code: AssertionFailed, assertions: [condition]}
```

Preconditions are supported on every v2 step, including loops, groups and subflow
calls. Wrap the scenario in an outer group for a flow-wide prerequisite. `when`
is evaluated before the precondition. A false precondition produces
`skipped_precondition`, counted as `blocked`. It performs no protected action,
publishes no outputs, and does not enter that step's cleanup scope. Cleanup of
already entered enclosing scopes still runs. An invalid expression is a
`PreconditionEvaluation` failure, not a skip. Reasons are nonempty, at most 1,024
bytes and contain no control characters.

Any reference to a blocked output blocks a dependent step, including references
inside `coalesce` fallbacks. Independent steps can continue. A group/subflow with
blocked descendants suppresses all its exports; a for-each loop continues its
bounded iterations but suppresses its collections. A repeat-until loop stops
without evaluating conditions/carry that may depend on blocked work. Containers
are classified `blocked`; a run with blocked work and no real failures has outcome
`blocked` and no final outputs. Real errors and cancellation take precedence over
blocking. A blocked cleanup step additionally records `CleanupBlocked`, so cleanup
cannot be reported as successful when required cleanup work did not run.

`known_issue` is the sole canonical annotation (`xfail` is an outcome, not a DSL
alias). It is supported on leaf `assert`, HTTP response-check and SQL assertion
steps, not containers, transaction steps or cleanup. A nonempty reference (up to
512 bytes) and reason are required. The expected signature is one exact failure
code and 1–32 unique assertion IDs on that leaf:

| Step | Code | Assertion IDs |
| --- | --- | --- |
| Pure assert | `AssertionFailed` | `condition` |
| HTTP response checks | `HttpCheck` | `checks[0]`, `checks[1]`, … |
| SQL result assertions | `SqlAssertion` | `assertions[0]`, `assertions[1]`, … |

All failing assertion IDs must match the declared set; extra/different failures
remain real failures. IDs are zero-based definition positions. Expected transport
error checks are not eligible assertion signatures and retain their old behavior.
There is no message/regex/catch-all matching. Unknown IDs, wrong codes, duplicate
IDs and ambiguous aliases fail before execution with safe diagnostics.

A matching assertion failure becomes `xfail`, retaining its redacted original
failure identity. A passing annotated assertion becomes `xpass`: remove the
annotation once the upstream defect is fixed. Expression, export, transport,
configuration, timeout and cancellation errors cannot match an assertion
signature. Blocked or cancelled steps have neither XFAIL nor XPASS. Cleanup always
runs; an independent cleanup failure keeps the step failed even if its nested
`known_issue.outcome` records a matched body failure. No outputs escape a failed
or XFAIL leaf. Required references to unavailable XFAIL outputs follow ordinary
unavailable-output error rules. SQL transaction guards count original failures,
including XFAIL, and will not commit a failed transaction.

Kernel `StepClassified` events and the optional `outcomes` report carry the primary
classification, iteration path, reason, defect metadata and original failure.
Counts cover every classified step occurrence, including containers and cleanup;
they are not counts of scenarios. The categories are pass, fail, blocked, ordinary
skip, xfail, xpass and cancelled. A mixed `on_error: continue` loop retains real
failures and finishes `completed_with_errors`; its container classification is
`failed` when any unexpected descendant failure remains. Matched failures are removed from
ordinary unhandled/iteration failures and retained in structured classifications.
Unexecuted fail-fast tail steps are not counted. Unannotated documents omit these
new fields/events and retain their existing report and exit behavior.

CLI text and JSON expose classifications and counts. The default policy returns
nonzero for blocked, cancelled or unexpected failures, accepts XFAIL, and reports
XPASS without failing. `postman-g run … --strict` also returns nonzero for XPASS.
Strictness affects the suite/exit policy, not the underlying execution outcome.
MCP authoring uses the same schema/compiler and its run projection retains the
same structured results. Flow Studio retains annotated YAML losslessly and shows
read-only statuses, counts and bounded classification details. Sensitive predicate
operands, reasons, defect references, matching details and original messages are
masked; no raw comparison operands are attached to reports. There is no defect
tracker synchronization or automatic annotation removal.
