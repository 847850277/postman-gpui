# Issue #270 acceptance coverage

The integration tests compile and execute real `common-flow` plans. SQLite tests
use isolated temporary database files. Pool assertions distinguish clean returns
from irreversible discards, including cleanup outside a Tokio runtime.

| Acceptance criterion | Coverage |
| --- | --- |
| Named datasources; named and positional parameters; SQL text remains data | `multi_datasource_parameterized_flow_and_structured_exports`, `named_markers_execute_in_occurrence_order_and_decimal_affinity_loss_is_rejected`; compiler lexical binding unit test |
| INSERT conflicts preserve existing values; affected counts | `idempotent_conflicts_affected_rows_and_scoped_update_delete`; duplicate inserts use a different payload to prove no overwrite |
| COUNT/MAX/SUM; rows, first_row, scalar, named cell/column exports; assertions | Multi-datasource test, `empty_rows_and_scalar_follow_sql_column_order`, explicit assertion failure test |
| Read-only compile and runtime guards | `compile_guardrails_return_structured_safe_diagnostics`; runtime unit test deliberately bypasses domain compilation and verifies zero connections are acquired |
| DB-level read-only independent of the AST | SQLite driver unit test executes INSERT/UPDATE/DELETE/CREATE/DROP/ALTER directly against the guarded connection; MySQL driver test executes a direct write against a permanent InnoDB table in READ ONLY |
| Single-step and transaction dry runs; assertions fail safely; unrelated datasource persists | `dry_run_rolls_back_only_its_target_and_on_assertion_failure`, `explicit_commit_rollback_dry_run_and_unclosed_transaction`, `transaction_dry_run_does_not_undo_a_second_datasource` |
| WHERE, interpolation and dialect-aware write permissions | Compiler tests cover exact MySQL case, SQLite ASCII case folding, reserved schemas and quoted dots. The runtime guard test checks read-only, missing WHERE and interpolation before acquisition. |
| Intersection of compiled and runtime policies | `runtime_policy_cannot_expand_compiled_permissions`, `mysql_runtime_allowlist_checks_the_case_of_the_compiled_target` |
| Credential and sensitivity propagation | Driver and event redaction tests cover credentials. `lazy_parameters_and_expectations_protect_results_and_partial_read_errors` checks raw executor results before kernel redaction. |
| Transaction failures across Continue iterations | SQLite integration tests fail a constraint, projection, assertion, input expression, enlistment or runtime policy check. They verify the next iteration rejects an otherwise valid insert, the outer commit rolls back, and the database stays empty. |
| Failure and explicit stream cancellation roll back cleanly | `step_failure_and_cancel_roll_back_and_return_clean_leases`, `explicit_assertion_failure_rolls_back_all_steps_and_sensitive_profiles_taint_outputs` |
| Direct stream drop never returns a dirty connection clean | `direct_stream_drop_synchronously_discards_and_rolls_back`; SQLite driver tests cover queued/in-flight worker cancellation and the interrupt-before-statement race |
| Cancellation during a SQL operation | SQLite tests cancel inside an enlisted statement and before a queued insert can use an autocommit connection. MySQL guard tests check cancellation, early errors and discard counts offline. The live suite also exercises a result with unread rows. |
| Null/Bool/Int/Decimal/Timestamp/String/Bytes normalization; large i64/i128 and exact scale | `lossless_sqlite_values_and_explicit_type_hints`; NUMERIC affinity loss rejection; MySQL wire-type unit test covers u64::MAX, decimals, timestamps, text/JSON, binary, boolean and NaN/Infinity |
| Embeddable serde model, schema fragment, complete common-flow reads/writes | `yaml_model_schema_and_common_flow_expression_contract`; crate doc test |

`mysql_integration.rs` always compiles. With `SQL_FLOW_TEST_MYSQL_URL` set, it
requires MySQL 8.4 and tests real DECIMAL(20,8)/DECIMAL(60,30), u64::MAX,
DATETIME(6), binary/boolean values, no-overwrite conflicts, explicit commit,
rollback on error, dry run, explicit rollback/cancellation, and stream-drop
connection discard followed by a fresh insert proving row locks were released.
The DB-level READ ONLY test lives in `src/drivers/mysql.rs`. Both live test
bodies return early with an informative note when the variable is unset.
An unset variable does not constitute live MySQL verification.

Run all verification commands listed in the crate README. Dependency-tree gates
also verify that common-flow remains protocol independent and sql-flow has no
GPUI, native-tls, or openssl-sys dependency.

## PostgreSQL

The offline compiler, policy, codec and URL tests require no database. The driver
test, [integration suite](postgres_integration.rs) and [CLI/MCP loopback test](../../postman-cli/tests/multi_domain_cli.rs)
always compile with default features. They print a skip message under `--nocapture`
when `SQL_FLOW_TEST_POSTGRES_URL` is unset. A configured but unusable database fails the tests.

Use a disposable database and a test-only role with permission to create and drop
tables in a dedicated, trusted schema. Set `SQL_FLOW_TEST_POSTGRES_URL` privately
to the role's PostgreSQL URL. Use `sslmode=require` for remote hosts. For an
isolated loopback server without TLS use `sslmode=disable`. Tested with PostgreSQL 17.12.

```sh
cargo test --locked -p sql-flow -p postman-cli -p postman-flow-mcp postgres -- --nocapture
```

Trusted fixture connections create permanent tables named `sql_flow_read_only_<pid>`,
`sql_flow_test_<pid>` and `sql_flow_accounts_<pid>`. The driver test bypasses the
compiler to check database read-only enforcement at each isolation level. The
integration test checks exact values, conflicts, transaction cleanup and lock
release from a second backend. The loopback service inserts an account before
returning its ID. CLI and MCP must both verify that row and mask the token.
The suites drop their own tables on success. Drop the disposable database after
testing to clean up any leftovers from interrupted runs. Production flow roles
do not need fixture DDL privileges.
