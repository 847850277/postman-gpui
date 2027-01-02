# sql-flow

SQL domain adapter for `common-flow` (Issue #270 / Epic #267). SQLite, MySQL 8.4
and PostgreSQL are built in. There are no HTTP, UI, OpenSSL, or native TLS dependencies.
The crate forbids unsafe code. Compilation is synchronous, pure, and performs no
connection or credential lookup.

## Host integration

1. Construct a `SqlRuntime` from named `DatasourceProfile`s at runtime. Get
   credentials from environment variables, a secret store, or sensitive host
   inputs. Never put DSNs/passwords in a SQL step definition.
2. Pass its credential-free `SqlCompileCatalog` (or independently assembled
   `DatasourceProfileSpec` metadata) to `SqlStep::new` / `TransactionStep::new`.
3. Embed those domain steps in `common_flow::StepDefinition`, then `compile_flow`.
4. Install `Arc::new(runtime)` as `FlowSessionEnvironment::hooks`, then execute.
   A multi-domain host should delegate `on_run_start` and
   `on_run_finish_with_failures` from its composite `RunHooks` implementation
   so cleanup receives the exact failure count. The kernel's timestamp
   variant is `FlowValueKind::Timestamp { value, timezone }`.

```rust
use common_flow::{DomainStep, DiagnosticLocation};
use sql_flow::*;
use std::{collections::BTreeMap, sync::Arc};

// Metadata only: no file is opened by this example or by compilation.
let catalog = Arc::new(SqlCompileCatalog { profiles: BTreeMap::from([
    ("analytics".into(), DatasourceProfileSpec {
        dialect: SqlDialect::Sqlite,
        write_policy: WritePolicy::default(),
        sensitive: false,
    })
]) });
let mut definition = SqlStepDefinition::new("analytics", SqlDialect::Sqlite,
    "SELECT :customer AS customer");
definition.params = SqlParams::Named(BTreeMap::from([
    ("customer".into(), common_flow::ValueReference::input("customer_id").into())
]));
let contract = SqlStep::new(definition, catalog)
    .compile(&DiagnosticLocation::root("step")).unwrap();
assert_eq!(contract.reads.len(), 1);
assert!(contract.writes.contains_key("rows"));
```

`SqlStep::project_result` previews assertions and exports with already decoded
in-memory rows. Supply the resolved values keyed by `StepContract::reads`,
unique column names, matching row widths and the affected row count. It
compiles the definition, checks the 10,000-row limit and applies sensitivity
from the catalog, bindings and exports. The preview uses the same credential
name rules as the flow compiler, so an export named `access_token` is sensitive
even when its flag is unset. A sensitive export masks step failure messages.
On success, the preview masks that export and its echoes in inspection, debug
output and serialized JSON. Unrelated projections remain visible. Explicit raw
accessors retain the original values. The preview performs no SQL or driver I/O.
Only the live runtime can also check values against its credentials.

`SqlValueRef::Native` accepts every common-flow `ValueReference`, including array,
object, text, coalesce and calc expressions. The SQL executor asks the kernel to
resolve each declared parameter and assertion expectation once per step, after
checking enlistment. Assertions accept compound values. Driver parameters accept
scalar values.

## Execution observations

For standalone runs, use `runtime.with_observer(Arc::new(observer))` and call
`runtime.execute_flow(plan, session)`. This installs the runtime as the session
hooks and attaches a fresh `SqlControl` to the kernel stream. No trace is needed.
Each callback receives a `SqlObservation` in the polling task. Return promptly
and bound any retained records.

Composite hosts can pass a fresh `Arc<SqlControl>` to `runtime.with_control`
and forward kernel observations to it before polling resumes. Without this
control evidence, observers still receive statement, assertion and transaction
records, with result counts and assertion types withheld.

Statement metadata comes from validation. Parameter counts include repeated
bind positions. Public result counts precede assertion evaluation, so a
failed assertion still has result metadata. A binding failure identifies its
expectation without reporting any predicates as passed. Assertion indices
start at zero. Sensitive bindings, profiles and exports suppress result
counts and both assertion types for the whole statement. The same applies
to sensitive control flow, compiled dependencies, credential echoes
and results exceeding the bounded inspection budget.

Transaction observations distinguish the requested action from the confirmed
outcome. A dry run or a prior failure can turn a commit into a rollback.
Run-finish cleanup includes explicit cancellation. Direct stream drop discards
dirty resources synchronously without claiming a confirmed rollback.
A poisoned session discarded without an acknowledgement reports `Discarded`.

## YAML model

Deserialize `SqlStepDefinition` with serde/YAML. Hosts own the surrounding flow
schema. Unknown fields (including credential fields) are rejected.

```yaml
datasource: analytics
dialect: sqlite                 # sqlite | mysql | postgres
sql: SELECT id, amount FROM invoices WHERE customer_id = :customer
params:
  customer: {input: customer_id}
mode: read_only                 # default; write must be explicit
dry_run: false                  # default
exports:
  invoice_ids:
    projection: {kind: column, column: id}
  amount:
    projection: {kind: cell, row: 0, column: amount}
    sensitive: true
assertions:
  - actual: {kind: row_count}
    predicate: gte
    expected: {literal: 1}
```

SQLite and MySQL named parameters use `:name`, `@name` or `$name`, with ASCII letters/underscore
followed by letters/digits/underscore. All three prefixes refer to the same name.
Repeated names bind repeatedly in SQL occurrence order. A mapping supplies each
unique name once. Positional `?` uses a params array in occurrence order. Mixing
styles, numbered `?1`, missing/extra bindings, and MySQL session variables are
rejected. Rewriting preserves quoted literals/identifiers and removes comments;
quoted parameter-like text is never rewritten. Executable/nested comments and
ambiguous backslash quoting are rejected. Use bound values for escaped strings.
Raw `{{...}}` markers are rejected even in literals/comments.

PostgreSQL accepts a map of `:name` bindings. For example, `id = :id::bigint OR
parent_id = :id` becomes `id = $1::bigint OR parent_id = $2`. Both positions receive
the same bound value. Raw `$1`, `?`, `@name` and positional arrays are rejected.
Single quotes, double quotes, dollar-quoted strings and comments protect their
contents. Use an explicit cast when the server cannot infer a parameter type.

Value objects are `{input: name}`, `{step: earlier_id, output: name}`,
`{literal: <ordinary JSON>}`, `{typed: <common-flow typed JSON>}`,
`{coalesce: [<value objects>]}`, or `{calc: "balance * 2"}`. Calc uses the kernel's
Decimal mode. Sensitive runtime inputs are preferable to typed secret literals.
`sql_step_schema_json()` supplies a zero-extra-dependency JSON Schema fragment;
when embedding it, hoist its `$defs` or rebase its local `$ref` pointers.

Every query step exports `rows` (array of objects), `first_row`, `scalar` (first
column in SQL result order), `row_count` (returned rows), and `affected_rows`
(driver DML count, zero for SELECT). Empty first-row/scalar results are Null.
Named projections additionally support `row {index}`, `column {column}`, and
`cell {row, column}`. Missing rows produce Null; unknown columns fail. Duplicate
column names fail: use SQL aliases. Results are bounded to 10,000 rows; use LIMIT
or aggregates. `COUNT`, `MAX`, `MIN`, `SUM`, and `AVG` are supported.
Assertions use those projections with `eq/ne/gt/gte/lt/lte` and a bound expected
expression. Numeric Int/Decimal comparison is exact. Timestamp assertions compare
instants at nanosecond precision across offsets and optional timezone labels.
Failure returns the stable `SqlAssertion` error code without embedding actual/expected values.

## Guardrails and write policy

Read-only is checked against a dialect-specific sqlparser AST at compilation and
again before execution. Only a single SELECT/query or explicitly permitted DML
statement is accepted. Nested DML, SELECT INTO, locking reads, administrative
statements, DDL, PRAGMA, ATTACH/DETACH, transaction SQL, and unapproved functions
are rejected. Scalar/aggregate functions have a conservative built-in allowlist
in `compiler.rs`; arbitrary UDFs and table functions are not accepted.

DB enforcement is independent: SQLite uses `PRAGMA query_only = ON` in a scoped
transaction. MySQL uses `START TRANSACTION READ ONLY`. PostgreSQL starts a
`READ ONLY` transaction even for an individual read. Tests bypass AST validation
to verify the engine rejects writes. Read-only SQL steps cannot enlist in a write
transaction: their mode must match the begin step, preserving both enforcement
layers. SELECT in a write transaction therefore also declares `mode: write`.

`WritePolicy` denies everything by default:

```yaml
insert: true
update: false
delete: false
upsert: false
table_allowlist: [invoices, billing.payments]
```

The catalog, runtime profile, and optional step policy must all permit the write.
Each allowlist entry matches the complete target name, including any schema.
SQLite ignores ASCII case. MySQL requires exact case for both schema and table,
so an entry of `App.Items` permits only that spelling, including when quoted.
System schema names and the `sqlite_` prefix are blocked in every ASCII case
for writes. A dot inside a quoted identifier is also blocked.
PostgreSQL folds unquoted identifiers to lowercase. The policy lists the resulting
names without SQL quoting. For example, `app.items` matches `App.Items` and
`"app"."items"` but excludes `app."Items"`, `"app.items"` and bare `items`.
PostgreSQL reads and writes reject `pg_catalog`, `information_schema`, `pg_toast`
and `pg_temp*`, including nested and quoted references. The guard also rejects
unqualified `pg_*` names and identifiers over 63 bytes. `COPY`, `DO`, writable
CTEs and session changes are outside the supported subset.
UPDATE/DELETE must target a single table and include WHERE. Joins, multi-target
writes, and wildcard permissions are unsupported.
A WHERE clause is a supplementary check and can still match every row.

Plain INSERT fails on a conflict. SQLite `INSERT OR IGNORE` / `ON CONFLICT DO
NOTHING`, PostgreSQL `ON CONFLICT DO NOTHING` (insert permission) and MySQL `INSERT IGNORE` provide no-overwrite behavior. MySQL IGNORE
also has its server-defined warning/coercion semantics; use a suitable SQL mode.
`ON DUPLICATE KEY UPDATE` / `ON CONFLICT DO UPDATE` can overwrite data and require
all of `insert`, `update`, and `upsert`. Even a self-assignment upsert requires
these permissions. REPLACE/INSERT OR REPLACE is forbidden.

**Least-privilege database roles are the primary write boundary.** Static checks
cannot constrain triggers, views, stored database behavior, WHERE selectivity,
or compromised schema objects. MySQL rollback guarantees require transactional
InnoDB tables; do not grant flow roles access to nontransactional write targets.

## Explicit transactions, cleanup, and dry runs

Ordinary write steps use driver autocommit. The runtime never wraps the flow or
HTTP calls in a transaction. An explicit transaction uses separate
`TransactionStepDefinition`s (also serde-deserializable):

```yaml
# begin step
 datasource: billing
 dialect: mysql
 transaction: invoice_batch
 action: begin
 mode: write
 isolation: repeatable_read      # serializable (default), read_committed, repeatable_read
 dry_run: false
```

Every participating SQL step declares `transaction: invoice_batch`, the same
`datasource`, and the same `mode`. End with another transaction step specifying
`action: commit` or `action: rollback`, the datasource/dialect/scope, and no begin
options. SQLite supports only serializable isolation. Scope IDs are unique per
run; each datasource can have at most one active transaction. Other datasources
can have independent scopes. Nested/duplicate begins, unknown scopes, wrong
profiles/modes, and implicit enlistment are rejected at runtime. A single domain
compiler cannot prove transaction ordering across arbitrary kernel loops/guards;
these state-machine checks are intentionally enforced by the run resource.

An enlisted step arms its transaction before runtime validation or expression
resolution. A failed guard, binding, query, projection or assertion leaves the
transaction failed. Later enlisted steps reject it, even in a new
`on_error: continue` iteration. Commit rolls it back with `SqlTransactionFailed`.
An attempt at implicit enlistment also fails the active transaction. A scope
records the run's failure count at begin. Any kernel failure during its lifetime
prevents commit, even across loop iterations. A scope opened after a handled
failure can commit. Graceful finish, failure and `stream.cancel().await`
clean up every unclosed transaction. Successful
runs with unclosed scopes become `SqlUnclosedTransaction` failures after rollback.
An explicit commit is immediate and cannot be undone by a later failure elsewhere
in the flow. Do not place unrelated waits/HTTP work between begin and commit.
An ordinary autocommit write is already durable when its assertions run; use an
explicit transaction if assertion failure must prevent persistence.

`dry_run: true` on a SQL step creates a scoped transaction and always rolls it back
before returning outputs or errors. A SQL step with `dry_run` cannot enlist in
another transaction. For multiple steps, set `dry_run` on **begin**: even an
explicit commit then rolls the scope back. Results and affected counts describe
the attempted statement, not persisted changes.

**Dry run rolls back only the targeted database transaction(s).** It does not
undo HTTP side effects, writes on other datasources, already committed scopes,
or non-rollbackable database effects such as auto-increment sequence allocation.
Transactions on different datasources are not a distributed atomic transaction.

Each acquired lease is immediately wrapped in `DirtyResource<Lease>`. It is marked
clean only after successful execution in autocommit or awaited commit/rollback.
`RunResource::on_run_drop` synchronously destroys active guards. Guards also cover
handles temporarily outside the bag during begin, query, or finish awaits.

* SQLite operation futures guard their `spawn_blocking` workers. Dropping a
  pending operation poisons the shared slot and interrupts SQLite immediately.
  Each worker checks the flag after acquiring the connection, and a progress
  callback checks it during execution. Cleanup takes the connection, rolls back
  any open transaction, closes it, and records one discard. Direct stream drop
  performs this cleanup synchronously. SQLite busy waits are capped at one second.
* MySQL uses a crate-owned idle pool of standalone `Conn::new` connections.
  Checkout pings idle sessions and replaces closed connections before executing a step.
  Each operation guards its connection through the final response packet. A
  cancelled command or an early exit while reading rows poisons the lease.
  Rollback cleanup discards that connection immediately. The driver may finish
  closing the transport asynchronously, and the server rolls back its open
  transaction on disconnect. A COMMIT already accepted by the server is durable.

* PostgreSQL checks idle clients before reuse. The guarded lease owns both
  the client and the task polling its socket. Cancellation during a command,
  unread rows or direct stream drop discard the lease and abort that task.
  The server rolls back open transactions on disconnect. Give the database role
  a statement timeout and a lock timeout to bound work until disconnect is detected.

When cancellation arrives between steps, graceful cleanup rolls back the open
transaction and returns its healthy connection to the pool. Pool snapshots count
clean returns and discards separately.

Use file-backed SQLite profiles for persistent data. A private `:memory:` database
belongs to one connection and disappears on discard; it is unsuitable for flows
that need cross-connection persistence.

## Normalization and sensitivity

| Database value | Flow value / binding behavior |
| --- | --- |
| NULL | Null |
| BOOL | SQLite BOOLEAN declaration or explicit bool hint; MySQL BIT(1) is Bool; TINYINT remains Int unless hinted |
| Integer | Int(i128); MySQL unsigned BIGINT remains exact through u64::MAX |
| DECIMAL | MySQL decimal bytes parsed directly to BigDecimal, retaining precision and trailing zeros; never through f64 |
| FLOAT/DOUBLE/REAL | Finite shortest round-trip decimal string converted to Decimal; NaN/Infinity rejected (SQLite may itself map NaN to NULL) |
| Timestamp | SQLite RFC3339 retains offset/nanoseconds; MySQL DATE/DATETIME/TIMESTAMP use UTC, DATE at midnight; MySQL TIME is a duration string |
| Text / JSON | String (JSON is not implicitly decoded) |
| Binary | Bytes; MySQL binary charset metadata distinguishes binary from text |

Bind Decimal as exact text; bind signed/unsigned integer types directly within
driver limits. SQLite i128 beyond i64 and MySQL i128 beyond u64 bind as exact text.
SQLite requires a TEXT column and an `int`/`decimal` result hint to retain large
integer bits or Decimal scale. SQLite NUMERIC affinity can irreversibly coerce
text to REAL: Decimal decoding rejects REAL rather than claiming lost precision
was preserved. NUMERIC stored as INTEGER cannot recover the original scale.
For lossless SQLite Decimal storage use TEXT, never NUMERIC/REAL.

`column_types: {amount: decimal, large_id: int, created_at: timestamp}` converts
ambiguous text/expression columns explicitly. Supported hints: bool, int, decimal,
timestamp, string, bytes. Failed conversion returns `SqlType`. Timestamp text
must represent an instant exactly at nanosecond precision. MySQL binding converts
the instant to UTC and rejects leap seconds and sub-microsecond precision. Use
separate text columns to retain the original offset or named timezone.
Zero/invalid MySQL dates fail conversion.
SQLite RFC3339 preserves the fixed offset but not an optional IANA zone label.

Connection configuration is wrapped in redacting types. Debug/Display never show
URLs, userinfo, paths, or passwords. Driver/parser errors are replaced with fixed
codes/messages; raw errors are never logged or exported. MySQL and PostgreSQL check parameters,
assertion expectations, and outputs for runtime credentials, including numeric
echoes. A sensitive or credential-matching binding taints all outputs, including
counts, and redacts subsequent step errors. Profile and per-export sensitivity
can also protect database-derived data. Keep credentials out of SQL literals.
Raw `FlowValue::value()` / `to_json()`
remain explicit authorized access; Debug/Serialize/events use redacted inspection.

## Dependencies and tests

### PostgreSQL connections and values

Build `DatasourceProfile::postgres(SensitiveString::from_env("ACCOUNTS_DATABASE_URL")?, policy)?`.
The profile validates a single TCP endpoint in a `postgres://` or `postgresql://` URL
offline. `tokio-postgres` uses rustls with ring and WebPKI roots. Use
`sslmode=require` for remote databases to require TLS with certificate and host
verification. The driver's default `prefer` allows plaintext when the server
declines TLS. Reserve `disable` for isolated local fixtures. No libpq is required.
For direct TLS on PostgreSQL 17 or newer, use
`sslmode=require&sslnegotiation=direct`. The client advertises `postgresql`
via ALPN and rejects direct negotiation without required TLS at profile load.

Grant only the necessary privileges. Configure a trusted `search_path` for the
role and revoke untrusted schema creation privileges. Use qualified table names
for writes. PostgreSQL supports `serializable` (default), `repeatable_read` and
`read_committed`. A dry run rolls back its local transaction, including an
explicit commit inside a dry-run scope. Rollback cannot undo sequence increments,
HTTP effects, independent autocommits or a commit already accepted by the server.

| PostgreSQL type | Flow representation |
| --- | --- |
| NULL, BOOL, INT2/4/8 | Null, Bool, Int with checked integer binds |
| NUMERIC / DECIMAL | BigDecimal with exact precision and scale from PostgreSQL's base-10000 digits |
| FLOAT4/8 | Decimal from the shortest round-trip string for that width. Non-finite numbers fail with `SqlType` |
| TEXT / VARCHAR, BYTEA | String, Bytes |
| JSON / JSONB | JSON text as returned by PostgreSQL, preserving numeric digits |
| UUID, TIME | Canonical UUID string, time-of-day string with six fractional digits |
| DATE, TIMESTAMP, TIMESTAMPTZ | Timestamp at midnight UTC, naive timestamp interpreted as UTC, or UTC instant |

Timestamp and time binds reject sub-microsecond truncation. Use scalar columns
or explicit SQL conversions for unsupported types. PostgreSQL still applies the
declared precision and scale of destination columns and explicit casts.

### MySQL connections

`mysql_async = 0.36.1` uses `default-features = false` with `minimal-rust`,
`rustls-tls`, `ring`, and `tls12`. Compression uses the Rust backend; Decimal
conversion uses this crate's BigDecimal 0.4, with no driver BigDecimal feature.
TLS is configured in the runtime URL (`require_ssl=true`, with CA/hostname checks
on by default). Use TLS for remote deployments. Local test URLs may omit TLS.
No pkg-config or OpenSSL development package is needed by this crate.
`sqlparser = 0.53.0` is pinned with its AST visitor feature.

See the [PostgreSQL fixture instructions](tests/README.md#postgresql) for
`SQL_FLOW_TEST_POSTGRES_URL`, including the CLI and MCP loopback test.

SQLite tests are offline and create isolated temporary files. The MySQL tests
always compile and print a skip note when `SQL_FLOW_TEST_MYSQL_URL` is unset.
When set, they require MySQL **8.4** and an isolated database with test fixture DDL
permissions. Production flow roles should not have those fixture permissions.
The suite covers real DECIMAL(20,8)/DECIMAL(60,30), unsigned BIGINT, timestamps,
binary/boolean values, conflicts, engine read-only enforcement, explicit commit,
rollback on error, cancellation, and direct stream-drop discard/lock release.

```text
cargo tree --locked --offline -p common-flow
cargo tree --locked --offline -p sql-flow
cargo test --locked --offline -p sql-flow --all-targets --all-features
cargo test --locked --offline -p sql-flow --doc
cargo test --locked --offline -p common-flow
cargo test --locked --offline -p http-flow
cargo clippy --locked --offline -p sql-flow --all-targets --all-features -- -D warnings
cargo --locked --offline fmt -- --check
```
