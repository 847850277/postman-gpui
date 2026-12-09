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
