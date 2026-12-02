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
