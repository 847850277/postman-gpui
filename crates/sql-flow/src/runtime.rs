use crate::{
    compiler::validate_sql,
    drivers::{DriverPool, Lease, QueryRequest},
    model::*,
};
use common_flow::{
    DirtyResource, FlowInputs, FlowOutputs, ResourceBag, RunHooks, RunOutcome, RunResource,
    StepContext, StepError, StepExecutor,
};
use futures::future::BoxFuture;
use std::{collections::BTreeMap, fmt, path::PathBuf, sync::Arc};

/// Runtime credentials. Neither formatting implementation reveals any part of the
/// value, including URL userinfo, query parameters, database names or local paths.
#[derive(Clone)]
pub struct SensitiveString(String);
impl SensitiveString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub fn from_env(name: &str) -> Result<Self, StepError> {
        std::env::var(name).map(Self).map_err(|_| {
            error(
                "SqlConfiguration",
                "datasource environment variable is unavailable",
            )
        })
    }
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}
impl fmt::Debug for SensitiveString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}
impl fmt::Display for SensitiveString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[derive(Clone)]
pub struct DatasourceProfile {
    pub(crate) spec: DatasourceProfileSpec,
    pub(crate) pool: DriverPool,
}
impl DatasourceProfile {
    /// Uses a small idle pool of file-backed connections. A temporary file is
    /// preferable to :memory: when a datasource must survive connection discard.
    pub fn sqlite(path: impl Into<PathBuf>, policy: WritePolicy) -> Self {
        Self {
            spec: DatasourceProfileSpec {
                dialect: SqlDialect::Sqlite,
                write_policy: policy,
                sensitive: false,
            },
            pool: DriverPool::sqlite(path.into()),
        }
    }
    pub fn mysql(url: SensitiveString, policy: WritePolicy) -> Self {
        Self {
            spec: DatasourceProfileSpec {
                dialect: SqlDialect::MySql,
                write_policy: policy,
                sensitive: false,
            },
            pool: DriverPool::mysql(url),
        }
    }
    pub fn sensitive(mut self) -> Self {
        self.spec.sensitive = true;
        self
    }
    pub fn spec(&self) -> &DatasourceProfileSpec {
        &self.spec
    }
    pub fn pool_snapshot(&self) -> PoolSnapshot {
        self.pool.snapshot()
    }
}
impl fmt::Debug for DatasourceProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DatasourceProfile([connection configuration redacted])")
    }
}
impl fmt::Display for DatasourceProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolSnapshot {
    pub acquired: usize,
    pub active: usize,
    pub clean_returns: usize,
    pub discarded: usize,
    pub idle: usize,
}

/// Install as FlowSessionEnvironment::hooks, or delegate both hook methods from
/// an aggregator's composite hook. The catalog contains no credentials.
#[derive(Clone)]
pub struct SqlRuntime {
    profiles: Arc<BTreeMap<String, DatasourceProfile>>,
}
impl SqlRuntime {
    pub fn new(profiles: BTreeMap<String, DatasourceProfile>) -> Self {
        Self {
            profiles: Arc::new(profiles),
        }
    }
    pub fn catalog(&self) -> Arc<SqlCompileCatalog> {
        Arc::new(SqlCompileCatalog {
            profiles: self
                .profiles
                .iter()
                .map(|(name, p)| (name.clone(), p.spec.clone()))
                .collect(),
        })
    }
}
impl fmt::Debug for SqlRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SqlRuntime([profiles redacted])")
    }
}
struct Transaction {
    datasource: String,
    mode: ExecutionMode,
    dry_run: bool,
    failures_at_begin: usize,
    failed: bool,
    lease: DirtyResource<Lease>,
}
struct RunState {
    profiles: Arc<BTreeMap<String, DatasourceProfile>>,
    transactions: BTreeMap<TransactionKey, Transaction>,
}
impl RunState {
    fn arm_query(
        &mut self,
        d: &SqlStepDefinition,
        transaction: Option<&TransactionKey>,
        run_failure_count: usize,
    ) -> Result<(), StepError> {
        if let Some(id) = transaction {
            let tx = self
                .transactions
                .get_mut(id)
                .ok_or_else(|| guard_error("SqlTransaction"))?;
            let was_failed = std::mem::replace(&mut tx.failed, true);
            if was_failed
                || run_failure_count != tx.failures_at_begin
                || tx.datasource != d.datasource
                || tx.mode != d.mode
            {
                return Err(guard_error("SqlTransaction"));
            }
        } else if let Some(tx) = self
            .transactions
            .values_mut()
            .find(|tx| tx.datasource == d.datasource)
        {
            tx.failed = true;
            return Err(error(
                "SqlTransaction",
                "datasource has an active transaction; explicitly enlist this step",
            ));
        }
        Ok(())
    }
}
impl RunResource for RunState {
    fn on_run_drop(&mut self) {
        self.transactions.clear();
    }
}
impl RunHooks for SqlRuntime {
    fn on_run_start<'a>(
        &'a self,
        bag: &'a mut ResourceBag,
    ) -> BoxFuture<'a, Result<(), StepError>> {
        Box::pin(async move {
            if bag.get_mut::<RunState>().is_some() {
                return Err(error(
                    "SqlLifecycle",
                    "SQL runtime already installed in this run",
                ));
            }
            bag.insert(RunState {
                profiles: self.profiles.clone(),
                transactions: BTreeMap::new(),
            });
            Ok(())
        })
    }
    fn on_run_finish<'a>(
        &'a self,
        outcome: RunOutcome,
        bag: &'a mut ResourceBag,
    ) -> BoxFuture<'a, Result<(), StepError>> {
        Box::pin(async move {
            let Some(state) = bag.get_mut::<RunState>() else {
                return Ok(());
            };
            let unclosed = !state.transactions.is_empty();
            let mut failure = None;
            // Moving the guard out of the bag retains Drop safety across awaits.
            while let Some((_, mut transaction)) = state.transactions.pop_first() {
                match finish(&mut transaction.lease, false).await {
                    Ok(()) => {}
                    Err(e) => {
                        failure = Some(e);
                    }
                }
            }
            if let Some(e) = failure {
                return Err(e);
            }
            if unclosed && outcome == RunOutcome::Succeeded {
                return Err(error("SqlUnclosedTransaction", "unclosed SQL transactions were rolled back; add explicit commit or rollback steps"));
            }
            Ok(())
        })
    }
}
fn state(bag: &mut ResourceBag) -> Result<&mut RunState, StepError> {
    bag.get_mut::<RunState>().ok_or_else(|| {
        error(
            "SqlLifecycle",
            "install SqlRuntime run hooks before executing SQL steps",
        )
    })
}
pub(crate) fn error(code: &'static str, message: &'static str) -> StepError {
    StepError::new(code, message)
}
pub(crate) fn driver_error() -> StepError {
    error(
        "SqlDriver",
        "database operation failed; check connectivity, permissions, constraints and bound types",
    )
}
pub(crate) fn type_error() -> StepError {
    error(
        "SqlType",
        "database value cannot be represented losslessly with the requested type",
    )
}
fn guard_error(code: &'static str) -> StepError {
    error(
        code,
        "SQL runtime guardrail rejected the statement or policy",
    )
}

pub(crate) struct CompiledQuery {
    pub definition: SqlStepDefinition,
    pub transaction: Option<TransactionKey>,
    pub sql: String,
    pub order: Vec<String>,
    pub read_names: Vec<String>,
    pub(crate) spec: DatasourceProfileSpec,
}
impl CompiledQuery {
    async fn query(
        &self,
        cx: StepContext<'_>,
        profile: &DatasourceProfile,
        is_query: bool,
        sensitive: &mut bool,
    ) -> Result<FlowOutputs, StepError> {
        let d = &self.definition;
        let mut reads = FlowInputs::new();
        for name in &self.read_names {
            let value = cx
                .resolve(name)
                .map_err(|message| StepError::new("UnavailableInput", message))?;
            *sensitive = *sensitive || value.is_sensitive() || profile.pool.contains_secret(&value);
            reads.insert(name.clone(), value);
        }
        let request = QueryRequest {
            sql: self.sql.clone(),
            params: self.order.iter().map(|name| reads[name].clone()).collect(),
            column_types: d.column_types.clone(),
            is_query,
        };
        if let Some(id) = &self.transaction {
            // Reborrow the scope after resolving reads through the step context.
            let tx = state(cx.resources)?
                .transactions
                .get_mut(id)
                .ok_or_else(|| guard_error("SqlTransaction"))?;
            let data = tx.lease.dirty_mut().query(request).await?;
            let outputs = data.outputs(d, &reads)?;
            tx.failed = false;
            Ok(outputs)
        } else {
            let mut lease = DirtyResource::new_dirty(profile.pool.acquire().await?);
            let scoped = d.dry_run || d.mode == ExecutionMode::ReadOnly;
            if scoped {
                lease
                    .dirty_mut()
                    .begin(d.mode, IsolationLevel::Serializable)
                    .await?;
            }
            let result = lease
                .dirty_mut()
                .query(request)
                .await
                .and_then(|data| data.outputs(d, &reads));
            if scoped {
                finish(&mut lease, false).await?;
            } else if result.is_ok() {
                lease.mark_clean();
            }
            result
        }
    }
}
impl StepExecutor for CompiledQuery {
    fn assertion_contracts(&self) -> BTreeMap<String, String> {
        self.definition
            .assertions
            .iter()
            .enumerate()
            .map(|(index, _)| (format!("assertions[{index}]"), "SqlAssertion".into()))
            .collect()
    }

    fn lazy_reads(&self) -> bool {
        true
    }

    fn execute<'a>(&'a self, cx: StepContext<'a>) -> BoxFuture<'a, Result<FlowOutputs, StepError>> {
        Box::pin(async move {
            let d = &self.definition;
            let state = state(cx.resources)?;
            state.arm_query(d, self.transaction.as_ref(), cx.run_failure_count)?;
            let profile = state
                .profiles
                .get(&d.datasource)
                .filter(|p| p.spec.dialect == d.dialect)
                .ok_or_else(|| guard_error("SqlDatasource"))?
                .clone();
            // Re-parse immediately before I/O and intersect compile, runtime and step policies.
            let is_query = validate_sql(&self.sql, d.mode, d.dialect, &self.spec.write_policy)
                .map_err(guard_error)?;
            validate_sql(&self.sql, d.mode, d.dialect, &profile.spec.write_policy)
                .map_err(guard_error)?;
            if let Some(policy) = &d.write_policy {
                validate_sql(&self.sql, d.mode, d.dialect, policy).map_err(guard_error)?;
            }
            let mut sensitive = self.spec.sensitive || profile.spec.sensitive;
            let outputs = self
                .query(cx, &profile, is_query, &mut sensitive)
                .await
                .map_err(|mut e| {
                    if sensitive {
                        e.message = e.message.sensitive();
                    }
                    e
                })?;
            Ok(outputs
                .into_iter()
                .map(|(name, value)| {
                    (
                        name,
                        if sensitive || profile.pool.contains_secret(&value) {
                            value.sensitive()
                        } else {
                            value
                        },
                    )
                })
                .collect())
        })
    }
}
pub(crate) struct CompiledTransaction {
    pub definition: TransactionStepDefinition,
    pub transaction: TransactionKey,
}
impl StepExecutor for CompiledTransaction {
    fn execute<'a>(&'a self, cx: StepContext<'a>) -> BoxFuture<'a, Result<FlowOutputs, StepError>> {
        Box::pin(async move {
            let d = &self.definition;
            let state = state(cx.resources)?;
            let profile = state
                .profiles
                .get(&d.datasource)
                .filter(|p| p.spec.dialect == d.dialect)
                .ok_or_else(|| guard_error("SqlDatasource"))?
                .clone();
            match d.action {
                TransactionAction::Begin => {
                    if state.transactions.contains_key(&self.transaction)
                        || state
                            .transactions
                            .values()
                            .any(|tx| tx.datasource == d.datasource)
                    {
                        return Err(error(
                            "SqlTransaction",
                            "nested transactions or duplicate transaction scopes are forbidden",
                        ));
                    }
                    let mut lease = DirtyResource::new_dirty(profile.pool.acquire().await?);
                    lease.dirty_mut().begin(d.mode, d.isolation).await?;
                    state.transactions.insert(
                        self.transaction.clone(),
                        Transaction {
                            datasource: d.datasource.clone(),
                            mode: d.mode,
                            dry_run: d.dry_run,
                            failures_at_begin: cx.run_failure_count,
                            failed: false,
                            lease,
                        },
                    );
                }
                TransactionAction::Commit | TransactionAction::Rollback => {
                    if !state
                        .transactions
                        .get(&self.transaction)
                        .is_some_and(|tx| tx.datasource == d.datasource)
                    {
                        return Err(guard_error("SqlTransaction"));
                    }
                    let mut tx = state
                        .transactions
                        .remove(&self.transaction)
                        .expect("checked transaction");
                    let failed = tx.failed || cx.run_failure_count != tx.failures_at_begin;
                    let commit = d.action == TransactionAction::Commit && !tx.dry_run && !failed;
                    finish(&mut tx.lease, commit).await?;
                    if failed && d.action == TransactionAction::Commit {
                        return Err(error(
                            "SqlTransactionFailed",
                            "failed transaction was rolled back instead of committed",
                        ));
                    }
                }
            }
            Ok(BTreeMap::new())
        })
    }
}
async fn finish(lease: &mut DirtyResource<Lease>, commit: bool) -> Result<(), StepError> {
    lease.dirty_mut().finish(commit).await?;
    lease.mark_clean();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use common_flow::{
        compile_flow, execute_flow, CompileEnvironment, Diagnostic, DiagnosticLocation, DomainStep,
        FlowDefinition, FlowInputSpec, FlowSessionEnvironment, FlowValue, StepAction, StepContract,
        StepDefinition, ValueReference,
    };
    use futures::StreamExt;
    struct BypassCompile(Arc<CompiledQuery>);
    impl DomainStep for BypassCompile {
        fn compile(&self, _: &DiagnosticLocation) -> Result<StepContract, Vec<Diagnostic>> {
            Ok(StepContract {
                reads: BTreeMap::new(),
                writes: BTreeMap::new(),
                executor: self.0.clone(),
            })
        }
    }

    // Inspect the SQL executor's return value before common-flow adds its own taint.
    #[derive(Clone)]
    struct InspectSensitiveResult(Arc<StepContract>);
    impl DomainStep for InspectSensitiveResult {
        fn compile(&self, _: &DiagnosticLocation) -> Result<StepContract, Vec<Diagnostic>> {
            Ok(StepContract {
                reads: self.0.reads.clone(),
                writes: self.0.writes.clone(),
                executor: Arc::new(self.clone()),
            })
        }
    }
    impl StepExecutor for InspectSensitiveResult {
        fn lazy_reads(&self) -> bool {
            self.0.executor.lazy_reads()
        }
        fn execute<'a>(
            &'a self,
            cx: StepContext<'a>,
        ) -> BoxFuture<'a, Result<FlowOutputs, StepError>> {
            Box::pin(async move {
                assert!(cx.inputs.is_empty());
                let result = self.0.executor.execute(cx).await;
                match &result {
                    Ok(values) => assert!(values.values().all(FlowValue::is_sensitive)),
                    Err(e) => assert!(e.message.is_sensitive()),
                }
                result
            })
        }
    }

    #[tokio::test]
    async fn lazy_parameters_and_expectations_protect_results_and_partial_read_errors() {
        let directory = tempfile::tempdir().unwrap();
        let profile =
            DatasourceProfile::sqlite(directory.path().join("reads.db"), WritePolicy::default());
        let runtime = Arc::new(SqlRuntime::new([("main".into(), profile)].into()));
        let query = |sql| SqlStepDefinition::new("main", SqlDialect::Sqlite, sql);
        let input = SqlValueRef::from(ValueReference::input("amount"));
        let mut param = query("SELECT ? + 1 AS total");
        param.params = SqlParams::Positional(vec![input.clone()]);
        let mut expectation = query("SELECT 7");
        expectation.assertions.push(SqlAssertion {
            actual: Projection::Scalar,
            predicate: Predicate::Eq,
            expected: input.clone(),
        });
        let mut bad_assertion = expectation.clone();
        bad_assertion.sql = "SELECT 9".into();
        let mut partial = query("SELECT ?, ?");
        partial.params = SqlParams::Positional(vec![
            input,
            SqlValueRef::Calc(CalcRef {
                calc: "1 / 0".into(),
            }),
        ]);

        for (definition, expected) in [
            (param, None),
            (expectation, None),
            (bad_assertion, Some("SqlAssertion")),
            (partial, Some("UnavailableInput")),
        ] {
            let contract = SqlStep::new(definition, runtime.catalog())
                .compile(&DiagnosticLocation::root("sql"))
                .unwrap();
            let mut flow = FlowDefinition::new("dynamic_sensitivity");
            flow.inputs.push(FlowInputSpec::required("amount"));
            flow.steps.push(StepDefinition::new(
                "sql",
                StepAction::Domain(Arc::new(InspectSensitiveResult(Arc::new(contract)))),
            ));
            let plan = compile_flow(&flow, &CompileEnvironment::default()).unwrap();
            let mut stream = execute_flow(
                plan,
                FlowSessionEnvironment {
                    inputs: [("amount".into(), FlowValue::from(7_i64).sensitive())].into(),
                    hooks: runtime.clone(),
                    ..Default::default()
                },
            )
            .unwrap();
            while stream.next().await.is_some() {}
            let report = stream.report().unwrap();
            if let Some(code) = expected {
                assert_eq!(report.outcome, RunOutcome::Failed);
                assert_eq!(report.failures[0].code, code);
                assert_eq!(report.failures[0].message, "[REDACTED]");
            } else {
                assert_eq!(report.outcome, RunOutcome::Succeeded);
            }
        }
    }
    #[tokio::test]
    async fn runtime_rechecks_read_only_where_and_interpolation_before_acquiring_a_lease() {
        let directory = tempfile::tempdir().unwrap();
        let profile = DatasourceProfile::sqlite(
            directory.path().join("never_opened.db"),
            WritePolicy {
                update: true,
                delete: true,
                ..WritePolicy::insert_only(["items"])
            },
        );
        let runtime = Arc::new(SqlRuntime::new(BTreeMap::from([(
            "main".into(),
            profile.clone(),
        )])));
        for (sql, mode, expected) in [
            (
                "INSERT INTO items VALUES (1)",
                ExecutionMode::ReadOnly,
                "SqlReadOnly",
            ),
            (
                "UPDATE items SET id = 1",
                ExecutionMode::Write,
                "SqlWhereRequired",
            ),
            (
                "DELETE FROM items",
                ExecutionMode::Write,
                "SqlWhereRequired",
            ),
            (
                "SELECT '{{input}}'",
                ExecutionMode::ReadOnly,
                "SqlInterpolation",
            ),
        ] {
            let mut definition = SqlStepDefinition::new("main", SqlDialect::Sqlite, sql);
            definition.mode = mode;
            let executor = CompiledQuery {
                transaction: None,
                sql: definition.sql.clone(),
                definition,
                order: vec![],
                read_names: vec![],
                spec: profile.spec.clone(),
            };
            let mut flow = FlowDefinition::new("guard");
            flow.steps.push(StepDefinition::new(
                "forged",
                StepAction::Domain(Arc::new(BypassCompile(Arc::new(executor)))),
            ));
            let plan = compile_flow(&flow, &CompileEnvironment::default()).unwrap();
            let mut stream = execute_flow(
                plan,
                FlowSessionEnvironment {
                    hooks: runtime.clone(),
                    ..Default::default()
                },
            )
            .unwrap();
            while stream.next().await.is_some() {}
            let report = stream.report().unwrap();
            assert_eq!(report.outcome, RunOutcome::Failed);
            assert_eq!(report.failures[0].code, expected);
        }
        assert_eq!(profile.pool_snapshot().acquired, 0);
        assert!(!directory.path().join("never_opened.db").exists());
    }
}
