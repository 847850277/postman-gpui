use crate::{
    compiler::validate_sql,
    drivers::{DriverPool, FinishStatus, Lease, QueryRequest},
    model::*,
    observation::*,
    values::{protect_result, resolve_bindings, QueryData},
};
use common_flow::{
    DirtyResource, FlowOutputs, FlowValue, ResourceBag, RunHooks, RunOutcome, RunResource,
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
    /// Validate the host URL now. Network access is deferred until checkout.
    pub fn postgres(url: SensitiveString, policy: WritePolicy) -> Result<Self, StepError> {
        Ok(Self {
            spec: DatasourceProfileSpec {
                dialect: SqlDialect::Postgres,
                write_policy: policy,
                sensitive: false,
            },
            pool: DriverPool::postgres(url)?,
        })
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

type SecretMatcher = dyn Fn(&FlowValue) -> bool + Send + Sync;

/// Install as FlowSessionEnvironment::hooks, or delegate all hook methods from
/// an aggregator's composite hook. The catalog contains no credentials.
#[derive(Clone)]
pub struct SqlRuntime {
    observers: Observers,
    host_secret: Option<Arc<SecretMatcher>>,
    control: Option<Arc<SqlControl>>,
    profiles: Arc<BTreeMap<String, DatasourceProfile>>,
}
impl SqlRuntime {
    pub fn new(profiles: BTreeMap<String, DatasourceProfile>) -> Self {
        Self {
            profiles: Arc::new(profiles),
            observers: Observers::default(),
            host_secret: None,
            control: None,
        }
    }
    /// Add a value-free observer to runs using this runtime. Other clones
    /// continue to share the same pools without inheriting this attachment.
    /// Use [Self::execute_flow] or [Self::with_control] for counts and types.
    pub fn with_observer(mut self, observer: Arc<dyn SqlObserver>) -> Self {
        self.observers.add(observer);
        self
    }

    /// Execute a standalone plan with this runtime as the session hooks.
    /// When SQL observers are present, also install a fresh [SqlControl]
    /// on the kernel stream. Composite hosts can use [Self::with_control].
    pub fn execute_flow(
        &self,
        plan: common_flow::FlowPlan,
        mut session: common_flow::FlowSessionEnvironment,
    ) -> Result<common_flow::RunStream, common_flow::FlowError> {
        let mut runtime = self.clone();
        let control = self
            .has_observers()
            .then(|| Arc::new(SqlControl::default()));
        runtime.control = control.clone();
        session.hooks = Arc::new(runtime);
        let run = common_flow::execute_flow(plan, session)?;
        if let Some(control) = control {
            run.observer_handle().attach(control);
        }
        Ok(run)
    }

    /// Whether this runtime has observers even without an external trace.
    pub fn has_observers(&self) -> bool {
        !self.observers.is_empty()
    }

    /// Pair a run with its kernel observer. Use a fresh [SqlControl] per
    /// run and attach it before polling the kernel. Without that evidence
    /// observers still receive assertions, but counts and types are withheld.
    pub fn with_control(mut self, control: Arc<SqlControl>) -> Self {
        self.control = Some(control);
        self
    }

    /// Check final host outputs too. A credential can be echoed by another
    /// datasource or by an HTTP step without passing through the SQL adapter.
    pub fn contains_secret(&self, value: &FlowValue) -> bool {
        self.profiles
            .values()
            .any(|p| p.pool.contains_secret(value))
    }

    /// Check bounded observation candidates against credentials discovered
    /// by this run's host. The callback only affects observation privacy.
    pub fn with_observation_secret_matcher(
        mut self,
        matcher: impl Fn(&FlowValue) -> bool + Send + Sync + 'static,
    ) -> Self {
        let existing = self.host_secret;
        self.host_secret = Some(Arc::new(move |value| {
            matcher(value) || existing.as_ref().is_some_and(|check| check(value))
        }));
        self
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
    runtime: SqlRuntime,
    transactions: BTreeMap<String, Transaction>,
}
impl RunState {
    fn transaction(&mut self, id: &str) -> Result<&mut Transaction, StepError> {
        self.transactions
            .get_mut(id)
            .ok_or_else(|| guard_error("SqlTransaction"))
    }

    fn arm_query(
        &mut self,
        d: &SqlStepDefinition,
        run_failure_count: usize,
    ) -> Result<(), StepError> {
        if let Some(id) = &d.transaction {
            let tx = self.transaction(id)?;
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
                runtime: self.clone(),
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
        Box::pin(finish_run(outcome, None, bag))
    }

    fn on_run_finish_with_failures<'a>(
        &'a self,
        outcome: RunOutcome,
        run_failure_count: usize,
        bag: &'a mut ResourceBag,
    ) -> BoxFuture<'a, Result<(), StepError>> {
        Box::pin(finish_run(outcome, Some(run_failure_count), bag))
    }
}

async fn finish_run(
    outcome: RunOutcome,
    run_failure_count: Option<usize>,
    bag: &mut ResourceBag,
) -> Result<(), StepError> {
    let Some(state) = bag.get_mut::<RunState>() else {
        return Ok(());
    };
    let unclosed = !state.transactions.is_empty();
    let mut failure = None;
    // Moving the guard out of the bag retains Drop safety across awaits.
    while let Some((_, mut transaction)) = state.transactions.pop_first() {
        let result = finish(&mut transaction.lease, false).await;
        // arm_query also sets failed while a statement is in flight. Only
        // legacy hosts without a failure count need that conservative signal.
        let prior_failure = match run_failure_count {
            Some(count) => count > transaction.failures_at_begin,
            None => {
                transaction.failed
                    || (transaction.failures_at_begin == 0
                        && matches!(
                            outcome,
                            RunOutcome::Failed | RunOutcome::CompletedWithErrors
                        ))
            }
        };
        state.runtime.observers.emit(SqlObservation::Transaction {
            dialect: state.runtime.profiles[&transaction.datasource].spec.dialect,
            mode: transaction.mode,
            dry_run: transaction.dry_run,
            scope: TransactionScope::Cleanup,
            requested: TransactionAction::Rollback,
            outcome: confirmed(&result),
            prior_failure,
        });
        if let Err(e) = result {
            failure = Some(e);
        }
    }
    if let Some(e) = failure {
        return Err(e);
    }
    if unclosed && outcome == RunOutcome::Succeeded {
        return Err(error(
            "SqlUnclosedTransaction",
            "unclosed SQL transactions were rolled back; add explicit commit or rollback steps",
        ));
    }
    Ok(())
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
    pub sql: String,
    pub order: Vec<String>,
    pub operation: SqlOperation,
    pub read_names: BTreeMap<String, Option<usize>>,
    pub(crate) spec: DatasourceProfileSpec,
}
impl CompiledQuery {
    async fn query(
        &self,
        cx: &mut StepContext<'_>,
        profile: &DatasourceProfile,
        runtime: &SqlRuntime,
        sensitive: &mut bool,
    ) -> Result<FlowOutputs, StepError> {
        let d = &self.definition;
        let observers = &runtime.observers;
        let reads = resolve_bindings(
            self.read_names.keys(),
            sensitive,
            |name| {
                cx.resolve(name).inspect_err(|_| {
                    if let Some(index) = self.read_names[name] {
                        observers.assertion(
                            index,
                            &d.assertions[index],
                            None,
                            None,
                            Some(AssertionFailure::UnavailableInput),
                        );
                    }
                })
            },
            |value| profile.pool.contains_secret(value),
        )?;
        let request = QueryRequest {
            sql: self.sql.clone(),
            params: self.order.iter().map(|name| reads[name].clone()).collect(),
            column_types: d.column_types.clone(),
            is_query: self.operation.is_query(),
        };
        let outputs = |cx: &StepContext<'_>, data: QueryData| {
            let private = observers.is_empty()
                || *sensitive
                || !runtime
                    .control
                    .as_ref()
                    .is_some_and(|control| control.public_step())
                || cx.is_sensitive()
                || !data.public_result(
                    d,
                    &reads,
                    |value| {
                        runtime.contains_secret(value)
                            || runtime
                                .host_secret
                                .as_ref()
                                .is_some_and(|check| check(value))
                    },
                    |text| cx.contains_secret(text),
                );
            data.outputs(d, &reads, observers, private)
        };
        if let Some(id) = &d.transaction {
            let tx = state(cx.resources)?.transaction(id)?;
            let data = tx.lease.dirty_mut().query(request).await?;
            let outputs = outputs(cx, data)?;
            // Keep the scope armed until both execution and projection succeed.
            state(cx.resources)?.transaction(id)?.failed = false;
            Ok(outputs)
        } else {
            let mut lease = DirtyResource::new_dirty(profile.pool.acquire().await?);
            let scoped = d.dry_run || d.mode == ExecutionMode::ReadOnly;
            let observe = |requested, outcome, prior_failure| {
                observers.emit(SqlObservation::Transaction {
                    dialect: d.dialect,
                    mode: d.mode,
                    dry_run: d.dry_run,
                    scope: TransactionScope::Statement,
                    requested,
                    outcome,
                    prior_failure,
                });
            };
            if scoped {
                let result = lease
                    .dirty_mut()
                    .begin(d.mode, IsolationLevel::Serializable)
                    .await
                    .map(|()| TransactionOutcome::Began);
                observe(TransactionAction::Begin, confirmed(&result), false);
                result?;
            }
            let result = lease
                .dirty_mut()
                .query(request)
                .await
                .and_then(|data| outputs(cx, data));
            if scoped {
                let rollback = finish(&mut lease, false).await;
                observe(
                    TransactionAction::Rollback,
                    confirmed(&rollback),
                    result.is_err(),
                );
                rollback?;
            } else if result.is_ok() {
                lease.mark_clean();
            }
            result
        }
    }

    async fn execute_query(&self, mut cx: StepContext<'_>) -> Result<FlowOutputs, StepError> {
        let d = &self.definition;
        let state = state(cx.resources)?;
        let runtime = state.runtime.clone();
        let dry_run = d.dry_run
            || d.transaction
                .as_ref()
                .and_then(|id| state.transactions.get(id))
                .is_some_and(|tx| tx.datasource == d.datasource && tx.dry_run);
        runtime.observers.emit(SqlObservation::Statement {
            dialect: d.dialect,
            operation: self.operation,
            mode: d.mode,
            dry_run,
            parameter_count: self.order.len() as u64,
        });
        state.arm_query(d, cx.run_failure_count)?;
        let profile = runtime
            .profiles
            .get(&d.datasource)
            .filter(|p| p.spec.dialect == d.dialect)
            .ok_or_else(|| guard_error("SqlDatasource"))?;
        // Re-parse immediately before I/O and intersect compile, runtime and step policies.
        validate_sql(&self.sql, d.mode, d.dialect, &self.spec.write_policy).map_err(guard_error)?;
        validate_sql(&self.sql, d.mode, d.dialect, &profile.spec.write_policy)
            .map_err(guard_error)?;
        if let Some(policy) = &d.write_policy {
            validate_sql(&self.sql, d.mode, d.dialect, policy).map_err(guard_error)?;
        }
        let mut sensitive = self.spec.sensitive || profile.spec.sensitive;
        let result = self.query(&mut cx, profile, &runtime, &mut sensitive).await;
        protect_result(result, sensitive, |_, value| {
            profile.pool.contains_secret(value)
        })
    }
}
impl StepExecutor for CompiledQuery {
    fn lazy_reads(&self) -> bool {
        true
    }

    fn execute<'a>(&'a self, cx: StepContext<'a>) -> BoxFuture<'a, Result<FlowOutputs, StepError>> {
        Box::pin(self.execute_query(cx))
    }
}

pub(crate) struct CompiledTransaction(pub TransactionStepDefinition);
impl StepExecutor for CompiledTransaction {
    fn execute<'a>(&'a self, cx: StepContext<'a>) -> BoxFuture<'a, Result<FlowOutputs, StepError>> {
        Box::pin(async move {
            let d = &self.0;
            let state = state(cx.resources)?;
            let tx = state
                .transactions
                .get(&d.transaction)
                .filter(|tx| tx.datasource == d.datasource);
            let (mode, dry_run, failed) = match (d.action, tx) {
                (TransactionAction::Begin, _) | (_, None) => (d.mode, d.dry_run, false),
                (_, Some(tx)) => (
                    tx.mode,
                    tx.dry_run,
                    tx.failed || cx.run_failure_count != tx.failures_at_begin,
                ),
            };
            let result = self.apply(state, cx.run_failure_count, failed).await;
            state.runtime.observers.emit(SqlObservation::Transaction {
                dialect: d.dialect,
                mode,
                dry_run,
                scope: TransactionScope::Explicit,
                requested: d.action,
                outcome: confirmed(&result),
                prior_failure: failed,
            });
            let outcome = result?;
            if failed && d.action == TransactionAction::Commit {
                return Err(rejected_commit(outcome));
            }
            Ok(BTreeMap::new())
        })
    }
}

impl CompiledTransaction {
    async fn apply(
        &self,
        state: &mut RunState,
        failures: usize,
        failed: bool,
    ) -> Result<TransactionOutcome, StepError> {
        let d = &self.0;
        let profile = state
            .runtime
            .profiles
            .get(&d.datasource)
            .filter(|p| p.spec.dialect == d.dialect)
            .ok_or_else(|| guard_error("SqlDatasource"))?;
        match d.action {
            TransactionAction::Begin => {
                if state.transactions.contains_key(&d.transaction)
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
                    d.transaction.clone(),
                    Transaction {
                        datasource: d.datasource.clone(),
                        mode: d.mode,
                        dry_run: d.dry_run,
                        failures_at_begin: failures,
                        failed: false,
                        lease,
                    },
                );
                Ok(TransactionOutcome::Began)
            }
            TransactionAction::Commit | TransactionAction::Rollback => {
                if !state
                    .transactions
                    .get(&d.transaction)
                    .is_some_and(|tx| tx.datasource == d.datasource)
                {
                    return Err(guard_error("SqlTransaction"));
                }
                let mut tx = state
                    .transactions
                    .remove(&d.transaction)
                    .expect("checked transaction");
                let commit = d.action == TransactionAction::Commit && !tx.dry_run && !failed;
                finish(&mut tx.lease, commit).await
            }
        }
    }
}

fn rejected_commit(outcome: TransactionOutcome) -> StepError {
    let message = match outcome {
        TransactionOutcome::Discarded => {
            "failed transaction connection was discarded instead of committed"
        }
        TransactionOutcome::RolledBack => "failed transaction was rolled back instead of committed",
        _ => "failed transaction could not be committed",
    };
    error("SqlTransactionFailed", message)
}

fn confirmed(result: &Result<TransactionOutcome, StepError>) -> TransactionOutcome {
    result
        .as_ref()
        .copied()
        .unwrap_or(TransactionOutcome::Failed)
}

async fn finish(
    lease: &mut DirtyResource<Lease>,
    commit: bool,
) -> Result<TransactionOutcome, StepError> {
    if lease.dirty_mut().finish(commit).await? == FinishStatus::Discarded {
        // Leave the guard dirty. The driver detached the session, and cleanup
        // must neither claim an acknowledgement nor replace a query error.
        return Ok(TransactionOutcome::Discarded);
    }
    lease.mark_clean();
    Ok(if commit {
        TransactionOutcome::Committed
    } else {
        TransactionOutcome::RolledBack
    })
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
    #[test]
    fn rejected_commit_only_claims_an_acknowledged_rollback() {
        for (outcome, message) in [
            (
                TransactionOutcome::Discarded,
                "failed transaction connection was discarded instead of committed",
            ),
            (
                TransactionOutcome::RolledBack,
                "failed transaction was rolled back instead of committed",
            ),
        ] {
            let failure = rejected_commit(outcome);
            assert_eq!(failure.code, "SqlTransactionFailed");
            assert_eq!(failure.message.as_text(), message);
        }
    }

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
                sql: definition.sql.clone(),
                definition,
                order: vec![],
                operation: SqlOperation::Select,
                read_names: BTreeMap::new(),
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
