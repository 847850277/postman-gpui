# common-flow

This kernel owns compilation, expressions, typed values, ordered execution,
bounded loops and run resources. It has no HTTP or SQL drivers. Author HTTP
workflows in [Flow DSL v2](../postman-flow/README.md#http-workflows-in-v2) with
`schema_version: 2` and step-level `kind: http`. The `postman_flow::multi` facade
compiles the document to a typed kernel plan. Use `postman-g check` for offline
validation and MCP `schema {}` for the enabled v2 domains.

## Compile and domain contract

`FlowDefinition → compile_flow → FlowPlan → execute_flow` is mandatory. Plans
have private fields and no public constructor, mutation API, or deserializer.
A plan retains compiled executor snapshots; execution cannot substitute a runtime
registry with different reads or writes.

`DomainStep::compile` is synchronous and must be pure. It validates domain syntax
and returns either `Diagnostic { code, location, message, hint }` values or a
`StepContract` containing:

- `Reads`: local parameter names mapped to the kernel's shared expression AST.
- `Writes`: exported names and sensitivity flags.
- An immutable, owned `StepExecutor` snapshot, with async execution.

The host validates every AST branch, including overwritten merge fields, unused get defaults and coalesce/boolean branches,
against declared inputs and earlier, in-scope exports. The executor receives only
declared bindings, iteration failures, its run's typed resource bag, and
a buffered logging API. Returned keys must exactly match `Writes`. Domain
adapters must include *all* external dependencies in `Reads`; executor snapshots
must not retain mutable editor configuration. Domain diagnostics, error codes,
step IDs, and names are metadata and must never contain credentials.

Bindings are eager by default. `StepExecutor::lazy_reads()` opts into resolving
only the declared expressions requested through `StepContext::resolve(name)`;
compilation still validates every branch. This supports conditional checks and
lazy catalog-like parameters without adding another expression evaluator.
`ValueReference::Scope` supplies bounded lexical parameter bindings, evaluated
in the caller scope, while its inner expression sees only those parameters and
built-ins. `StepContext::remaining_ms` exposes the enclosing deadline and
`redact` sanitizes diagnostics with the current scope.

`ValueReference::get(value, path, default)` reads any typed expression through
static `ValuePathSegment::Key(String)` / `Index(u64)` segments. Empty paths return
the original value. Missing keys and out-of-bounds indices alone use the optional
lazy default; type mismatches fail and present nulls remain null. Selection never
serializes the value, preserving exact native types and monotonic sensitivity,
including source siblings and unused default branches. Both expressions share
the existing depth and scope checks. The v2 document facade exposes this as `get`;
the v1 wire language is unchanged.

`ValueReference::merge(items)` evaluates object operands from left to right into
a new object. Later fields replace earlier fields, including entire nested
objects, arrays and nulls; sources remain unchanged. Empty input returns `{}`.
Non-object operands fail with `merge[index]` and the actual type, without values
in diagnostics. Native types and sensitivity survive replacement, including
when every sensitive field is overwritten. Every operand participates in
compile-time reference, scope and depth checks.

`ValueReference::map(items, item_name, index_name, max_items, value)` and
`ValueReference::filter(items, item_name, max_items, condition)` transform arrays
and objects without domain steps or I/O. Filtering preserves matching elements,
order and duplicates; mapping preserves length and null positions. Both return
arrays, including empty arrays, and fail on sources that are neither arrays nor
objects, or on any element error. An object source binds each member to `as` as
`{key, value}`, in `BTreeMap` key order, keeping the key as a literal string and
the value's native type. `map` returns the evaluated values and `filter` returns
the matching `{key, value}` pairs. Only `map` supports the zero-based `index_as`.
The positive `max_items` limit applies to the number of array elements or
object members before any entry is built or any body runs.
The [offline object example](../postman-flow/examples/multi_domain/object_transform.flow.yaml)
iterates an object keyed by selector ID.

Item/index names follow `for_each`: nonempty, distinct, never built-ins, and
allowed to shadow enclosing inputs. The source sees the enclosing scope; only
the body sees the current item and optional zero-based Int index. Nested bodies
can reference outer locals; bindings never escape. All bodies are checked even
when sources are empty or conditions/defaults are unused. Source and body
dependencies conservatively taint results, including empty or null-only results.

A v2 expression or condition containing `merge`, `map` or `filter` has one cumulative evaluation
budget: 100,000 operations, 1,000,000 result value nodes, and 16 MiB of result
payload. Operations include structural analysis of all branches (even unused
coalesce candidates and get defaults), dependency aggregation and sensitivity
lookups, as well as evaluated expression/condition nodes, arithmetic instructions, text parts, get path
segments, merged fields and iterations over arrays and objects. Result accounting
includes intermediate values such as each `{key, value}` pair, overwritten
values and repeated parameter evaluation. Payload accounting uses
UTF-8 key/string lengths, byte lengths, 1 byte per Bool, 16 per Int, decimal
coefficient digits plus 16, and 32 plus timezone bytes per Timestamp. Null and
container overhead count as nodes. The budget is forwarded through scopes and
get defaults, and exhaustion cannot be swallowed by coalesce. Exceeding any
limit fails instead of truncating or returning a partial result. Structural facts
are cached once per AST node for that evaluation; sensitivity is resolved against
the current lexical bindings, never cached across elements. Analysis itself is
bounded even before a transform is found: 100,000 operations, 1,000,000 analysis
nodes/reference entries and 16 MiB of accounted analysis storage (node records
and UTF-8 names/keys). Analysis and evaluation share the operation counter;
analysis storage and result payload have separate counters. The 64-level depth
limit still applies. Expressions without transforms retain their evaluation
limits and also receive the bounded structural analysis.

`RunHooks::on_inspection_context` receives borrowed, raw lexical bindings before
domain execution and value events. An authorized host can build its existing
inspection projection from them, including temporary loop bindings. This is a
projection hook, not an execution dependency mechanism: domain reads must still
be declared. The default hook does nothing and retains no data.

```rust
use common_flow::*;
use futures::{future::BoxFuture, StreamExt};
use std::{collections::BTreeMap, sync::Arc};

struct Echo;
impl DomainStep for Echo {
    fn compile(&self, _: &DiagnosticLocation) -> Result<StepContract, Vec<Diagnostic>> {
        Ok(StepContract {
            reads: BTreeMap::from([("argument".into(), ValueReference::input("message"))]),
            writes: BTreeMap::from([("value".into(), OutputSpec::default())]),
            executor: Arc::new(Echo),
        })
    }
}
impl StepExecutor for Echo {
    fn execute<'a>(&'a self, cx: StepContext<'a>)
        -> BoxFuture<'a, Result<FlowOutputs, StepError>>
    {
        Box::pin(async move {
            Ok(BTreeMap::from([("value".into(), cx.inputs["argument"].clone())]))
        })
    }
}
let mut definition = FlowDefinition::new("example");
definition.inputs.push(FlowInputSpec::with_default("message", "hello"));
definition.steps.push(StepDefinition::new("echo", StepAction::Domain(Arc::new(Echo))));
definition.outputs.push(FlowOutputSpec {
    name: "result".into(), value: ValueReference::step_output("echo", "value"),
});
let plan = compile_flow(&definition, &CompileEnvironment::default()).unwrap();
let events = futures::executor::block_on(
    execute_flow(plan, FlowSessionEnvironment::default()).unwrap().collect::<Vec<_>>()
);
assert!(matches!(events.last(), Some(FlowEvent::FlowFinished { report })
    if report.outcome == RunOutcome::Succeeded));
```

## Values, projection, and sensitivity

`FlowValue` wraps `FlowValueKind` and monotonic `sensitive` metadata. Its variants
are Null, Bool, Int (`i128`), Decimal (`BigDecimal`), String, Bytes, Array, Object,
and Timestamp. All maps use `BTreeMap` ordering.

| Operation | Contract |
| --- | --- |
| `value()` | Explicit raw typed access for execution. |
| `inspection()`, `Debug`, `Serialize` | Redacted JSON projection; a sensitive value becomes `"[REDACTED]"`. |
| `to_json()` | Explicit **unredacted** projection described below. |
| `to_typed_json()` / `from_typed_json()` | Explicit **unredacted**, tagged, lossless round-trip, including sensitivity and Decimal coefficient/scale. Store only where raw data is authorized. |
| `from_json()` | Ordinary JSON import; never interprets strings or tagged-looking objects as other types. JSON floating-point numbers have already incurred the JSON parser's precision limits. |

JSON projection uses natural null/bool/string/array/object values. Int values in
±(2^53−1) are JSON numbers; larger integers are
`{"$flow":"int","value":"9007199254740992"}`. Every Decimal uses
`{"$flow":"decimal","value":"1.2300"}`, never a binary float. Bytes use
`{"$flow":"bytes","encoding":"hex","value":"00ff"}`. Timestamps use a
`$flow: "timestamp"` tag with an RFC3339 `value` preserving nanoseconds and the
fixed UTC offset, plus optional `timezone` metadata. Named zones are preserved
verbatim, not inferred or checked against an IANA database. Timestamp-like strings
remain strings. Projection is for display/interchange, not round-trip decoding:
user object keys can resemble projection tags; the separate typed wire format
encodes every object explicitly and avoids that ambiguity.

Sensitivity propagates from declared/default/runtime input values, credential
names (the same policy as `postman-flow`), nested objects/arrays, guards, all read
expressions, domain writes, loop collections, and flow exports. Compilation solves
repeat carry taint to a fixed point without rerunning domain compilation. Runtime
also preserves sensitivity acquired from actual values. There is no declassification
API. This intentionally errs toward redaction when a step has mixed public and
private dependencies.

Output availability and sensitivity are tracked separately within each iteration.
Skipped or failed sensitive steps still taint coalesce fallbacks and collections,
including collections that omit every unavailable value and therefore remain empty.

The host sanitizes buffered logs and errors and remembers sensitive output
siblings before emitting any of them. Reports and events serialize safely; their
FlowValue objects still support explicit raw access. Adapters must use `cx.log`
and mark independently obtained secrets in `Writes`/FlowValue, rather than writing
raw driver errors to a separate logger. Already-emitted data cannot be retroactively
redacted when an adapter later discovers a new secret.
An error marked sensitive protects all buffered logs from that step before emission;
its value also becomes a redaction pattern for subsequent echoes in the same run.

## Arithmetic and v1 compatibility

Flow DSL v2 uses Decimal arithmetic. For HTTP, the structured JSON encoder
sends Decimal as a string, while the kernel uses the tagged report projection
above. Numeric strings must be converted before use in `calc`. See the
[manual upgrade table](../postman-flow/README.md#upgrading-http-flows-from-v1-to-v2)
for changes to arithmetic, sensitivity, built-ins and loop recovery.

`calc::Expression` is a bounded, flat arithmetic AST shared by reference analysis
and evaluation: at most 64 nested levels, 4096 tokens, and 64 KiB source.

- `Expression::parse_decimal(source, DecimalContext)` selects Decimal semantics.
  Operands must be Int or Decimal; domains must explicitly convert numeric strings.
  Addition, subtraction, and multiplication are exact. `precision` is a maximum
  significant-digit budget (default 38); exceeding it is an error. Division rounds
  the exact integer quotient/remainder directly to `division_scale` (default 18),
  using the explicit rounding mode (default HalfEven), without intermediate f64
  conversion or BigDecimal's environment-dependent default precision.
- Decimal `round(value, scale)` supports scale −1000..=1000; `round(value)` uses
  scale zero. Precision is bounded to 1..=1000 and division scale to 0..=1000.
  Intermediate coefficient digits and absolute scale are bounded to 4096.
  `round(max / current, 4)` is supported; the division scale still applies first.
  Floor/ceil/abs are available in both modes. Modes cannot be mixed implicitly.
- `Expression::parse`, `evaluate`, and `evaluate_calc` preserve v1 **f64** behavior,
  including finite checks, division by zero errors, quoted names, subtraction,
  input-before-output lookup, and single-argument `round(x)` (ties away from zero).
  Text templates preserve v1 f64 formatting. `evaluate_legacy_json` explicitly
  reproduces v1 JSON number projection for adapters. A typed legacy calc result stores the finite
  f64 result's shortest decimal representation, so subsequent legacy evaluation
  round-trips back to that same f64. This does not imply exact decimal arithmetic.

`compile_legacy_flow` is an explicit compatibility policy on the same compiler
and runtime. It permits v1 built-in shadowing, preserves
explicit sensitivity flags and JSON comparison/error semantics, and makes
`Continue` skip the rest of a failed iteration before advancing to the next.
Successful completion of such a loop remains successful even with captured
failures. Default `compile_flow` uses the v2 behavior described below.

`FlowValue::from_legacy_json` retains JSON numeric provenance (including `1.0`,
`-0.0` and full `u64` integers). `to_legacy_json` and `legacy_text` are explicit,
unredacted compatibility projections; normal `to_json` remains typed/tagged.
`is_legacy_sensitive` reports v1 explicit execution taint separately from inferred
credential taint. Safe `Serialize`, `Debug` and `inspection` continue honoring
all inferred taint. Tagged round-trips preserve optional legacy provenance and
reject a number that disagrees with its typed value. The public `sensitive_name`
helper includes the CORS `Access-Control-Allow-*` exception.

## Ordered control flow and failure capture

`when`, typed conditions, short-circuit And/Or, and first-*available* coalesce
(including null) follow v1 semantics. Numeric/string comparisons retain v1 numeric
coercion without losing large integer bits. A skipped step has no outputs.

Both loop kinds require 1..=10000 iterations and permit at most three nesting
levels. Loop bodies get fresh output scope each iteration. For-each item/index
bindings are restored afterward; only explicit collections escape the body.
Unavailable/skipped outputs are omitted from collections as in v1. Repeat uses
explicit carries, tests `fail_when` before `until`, and fails on exhaustion or
timeout. Intervals are 1..=60000 ms and timeouts 1..=86400000 ms. Parent deadlines
also bound nested bodies and pending domain futures.

In v2, `on_error: continue` allows later steps in the **same** iteration to run.
They can read `StepContext::failures` or `ValueReference::IterationFailures`.
Failures contain the failed step, code, sanitized message, and full nested
iteration path. Successful recovery outputs can be collected. All failures stay
in `RunReport::failures`, and a completed batch with failures reports
`CompletedWithErrors`. Failed/skipped outputs remain unavailable; use coalesce
for an explicit fallback. FailFast stops the body and run. Domain-requested
`StepError::cancelled()` and kernel loop deadlines unwind Continue bodies;
ordinary domain errors (even one coded `Timeout`) follow the error policy.

Step failures and loop start/wait boundaries have structured `StepFailed`,
`LoopStarted`, and `LoopWaiting` events. Hosts can project these onto an existing
event API without reproducing scheduling or inferring failures from log strings.

## Run lifecycle and drop safety

Execution is a lazy, bounded `Stream`; no background task is spawned. All polling,
work, hooks, and cleanup occur in the caller's task. `on_run_start` and
`on_run_finish(outcome)` share a fresh `ResourceBag` for each execution. Finish
runs after success, failure, failed start, or explicit cancellation; its errors
are reported. Resources are destroyed before the final FlowFinished event.

`stream.cancel().await` signals cancellation, drops pending execution, and drains
the stream until finish completes. A cloned `CancellationToken` can signal from
elsewhere, but the caller must keep polling to await finish. Finish itself is not
aborted by repeated cancellation. Dropping an unpolled stream starts nothing.
Cancellation is checked before resuming execution and before invoking another step,
including when a lifecycle hook signals cancellation during the current poll.

**Direct stream drop cannot await anything.** It drops the in-flight future and
its resource bag immediately, including while start/finish are suspended. Every
bag entry implements `RunResource::on_run_drop`, a synchronous, non-panicking,
runtime-independent safety hook. Resource destruction order is unspecified.
Handles held locally across an await need the same protection before insertion.

For pooled transactions, use `DirtyResource<T: Discard>`:

1. Construct it dirty immediately when acquiring/beginning stateful work.
2. Perform changes through `dirty_mut`, which marks dirty before asynchronous I/O.
3. Await successful commit/rollback before calling `mark_clean`.
4. Implement `Discard::discard(self)` to detach/poison the connection synchronously
   before destruction, so its ordinary Drop cannot return it as a clean pooled
   handle. Scheduling async rollback alone is insufficient.

Dropping dirty guards consumes the handle through Discard. Clean handles use
normal Drop. A finish-hook failure or dropping cancellation/finish mid-await still
falls back to synchronous discard. The kernel never opens a transaction: ordinary
single-step writes retain domain autocommit behavior. An explicit multi-step
transaction is domain policy using the bag, not a flow-wide implicit transaction.

## Optional execution observations

Before the first poll, call `stream.observer_handle().attach(observer)` with
an `Arc<dyn observation::RunObserver>`. The handle accepts one observer per
run and returns false after execution has started. Leaving it unattached
skips observation timing and provenance tracking. The public event stream,
domain access checks and resource lifecycle are identical in either mode.

The observer receives only closed categories, numeric positions, monotonic
measurements and opaque run-local invocation IDs. It runs synchronously in
the polling task and should return promptly. Inspection hooks have a separate
trust boundary. Their borrowed lexical bindings never enter observations.

- Starts name the parent invocation. Step positions follow definition order
  in depth-first traversal. Each iteration gets its own invocation. Decisions
  for repeat predicates, carry updates and waits keep the completed iteration's
  ID and index even after its body has finished.
- Reads occur at resolution, including lazy domain reads, scoped parameters,
  calculations and attempted reads of missing outputs. An input position is
  its declaration index. Built-ins use the order `$timestamp`, `$timestamp_ms`,
  `$uuid`, `$guid`, `$randomInt`. Neither needs a producer. A carry first comes
  from its loop and subsequently from the previous body's producing step.
- Conservative analysis still covers all branches. A protected expression
  suppresses branch-specific reads and fallback choices. Its outer control
  decision can report `Redacted`. No operands or error strings are recorded.
- Per run, the kernel admits up to 16,384 invocations, 65,536 reads and
  65,536 decisions. One expression can contribute up to 128 nested choices
  and reads combined. Lexical tracking covers up to 4,096 inputs and 4,096
  producers with keys up to 256 bytes. Lost detail is reported on completion.
  These limits are independent of expression evaluation budgets.

Timing starts on the first poll. Steps include guard evaluation and domain
execution up to the return of the executor. Loops include body processing,
polling and collection. Iteration timing stops at body completion, before
collection or repeat predicates. The configured interval stays separate from
the measured sleep, which starts on resumption after `LoopWaiting` and can be
shortened by an enclosing deadline. All offsets are relative to run start.
A caller that delays the next poll adds elapsed time to operations still
in progress. A completed measurement is fixed before delivery. Normalizing
durations zeros offsets and elapsed times while keeping real deadlines and
configured intervals.

## Deterministic execution

`Clock` injects wall time, monotonic time, and asynchronous sleep. `RandomProvider`
injects UUID and random values for `$timestamp`, `$timestamp_ms`, `$uuid`, `$guid`,
and `$randomInt` (0..999). Defaults retain production SystemTime, UUID v4, and
RandomState behavior. Built-in names cannot be shadowed; inject providers instead.
For bit-identical offline reports, use fresh controlled providers per run and a
virtual clock, or `normalize_durations` to zero report durations without disabling
deadlines. Domain executors/hooks must also be deterministic. Tests compare the
serialized full event stream and report bytes, not just final output values.

There are no schedulers, queues, concurrency throttles, or dynamic plugins here.
