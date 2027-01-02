use super::*;

impl FailureCategory {
    pub(super) fn from_code(matches: impl Fn(&'static str) -> bool) -> Self {
        use FailureCategory::*;
        [
            ("HttpCheck", HttpCheck),
            ("HttpRequest", HttpRequest),
            ("HttpSigning", HttpRequest),
            ("HttpTransport", HttpTransport),
            ("HttpExport", HttpExport),
            ("SqlAssertion", SqlAssertion),
            ("SqlProjection", SqlProjection),
            ("SqlDriver", SqlDriver),
            ("SqlResultLimit", SqlResultLimit),
            ("SqlParameters", SqlParameters),
            ("SqlType", SqlType),
            ("SqlTransaction", SqlTransaction),
            ("SqlTransactionFailed", SqlTransaction),
            ("SqlUnclosedTransaction", SqlTransaction),
            ("SqlLifecycle", SqlLifecycle),
            ("SqlDatasource", SqlLifecycle),
            ("SqlConfiguration", SqlLifecycle),
            ("ConditionFailed", Expression),
            ("InvalidExpression", Expression),
            ("UnavailableInput", UnavailableInput),
            ("UnavailableOutput", UnavailableOutput),
            ("UnavailableCarry", UnavailableCarry),
            ("InvalidItems", InvalidItems),
            ("FailureCondition", FailureCondition),
            ("MaxIterations", MaxIterations),
            ("Timeout", Timeout),
            ("Cancelled", Cancelled),
            ("RunTimeout", RunTimeout),
        ]
        .into_iter()
        .find_map(|(code, category)| matches(code).then_some(category))
        .unwrap_or(Other)
    }

    pub(super) fn guidance(self) -> (&'static str, &'static str) {
        use FailureCategory::*;
        match self {
            HostPolicy => (
                "Host policy denied the HTTP request.",
                "Check the target, redirects, headers and body against host policy.",
            ),
            HttpCheck => (
                "HTTP response check failed.",
                "Compare the response with the indicated check.",
            ),
            HttpRequest => (
                "HTTP request preparation failed.",
                "Check the rendered URL, body and signing inputs.",
            ),
            HttpTransport => (
                "HTTP request failed.",
                "Check the request, network connectivity and redirect settings.",
            ),
            HttpTimeout => (
                "HTTP request timed out.",
                "Check service latency and the request timeout.",
            ),
            HttpExport => (
                "HTTP export is unavailable.",
                "Check the export path against the response structure.",
            ),
            SqlAssertion => (
                "SQL assertion failed.",
                "Check the projection, predicate and expected value.",
            ),
            SqlProjection => (
                "SQL projection failed.",
                "Check row positions and column names against the result.",
            ),
            SqlDriver => (
                "Database operation failed.",
                "Check the datasource connection and statement against the database schema.",
            ),
            SqlResultLimit => (
                "SQL result exceeded the configured limit.",
                "Reduce the result size with LIMIT, filtering or aggregation.",
            ),
            SqlParameters => (
                "SQL parameter binding failed.",
                "Match the declared parameter bindings to the statement placeholders.",
            ),
            SqlType => (
                "SQL value conversion failed.",
                "Check parameter and result column types.",
            ),
            SqlTransaction => (
                "SQL transaction failed.",
                "Check begin, commit and rollback order and earlier statement failures.",
            ),
            SqlLifecycle => (
                "SQL session failed.",
                "Check datasource configuration and session cleanup.",
            ),
            Expression => (
                "Expression evaluation failed.",
                "Check operand types and referenced values.",
            ),
            UnavailableInput => (
                "Step input is unavailable.",
                "Check the input expression and whether its producer ran.",
            ),
            UnavailableOutput => (
                "Output evaluation failed.",
                "Check the output expression and whether its producer ran.",
            ),
            UnavailableCarry => (
                "Loop carry is unavailable.",
                "Check the carry source and its step condition.",
            ),
            InvalidItems => (
                "Loop items are unavailable or invalid.",
                "Provide an array for the items expression.",
            ),
            FailureCondition => (
                "Loop failure condition matched.",
                "Check fail_when and the last iteration results.",
            ),
            MaxIterations => (
                "Loop reached its iteration limit.",
                "Check the item count or termination condition against max_iterations.",
            ),
            Timeout => (
                "Loop deadline expired.",
                "Check timeout_ms, wait intervals and step durations.",
            ),
            Cancelled => (
                "Execution was cancelled.",
                "Check cancellation and any completed side effects before retrying.",
            ),
            RunTimeout => (
                "Run exceeded the host wall-clock budget.",
                "Reduce the work performed by this flow.",
            ),
            Other | Redacted => (
                "Flow execution failed.",
                "Check declared inputs and step results.",
            ),
        }
    }
}

impl ExecutionDiagnostic {
    pub(super) fn assertion(&mut self, attributes: &Value) -> bool {
        use FailureCategory::*;
        if !matches!(
            self.category,
            SqlAssertion | SqlProjection | SqlType | UnavailableInput
        ) {
            return false;
        }
        let Some(attributes) = attributes.as_array() else {
            return false;
        };
        let get = |key: &str| attributes.iter().find_map(|a| a.get(key));
        if get("flow.assertion.outcome").and_then(Value::as_str) != Some("failed") {
            return false;
        }
        let Some(index) = get("flow.assertion.index")
            .and_then(Value::as_u64)
            .and_then(|i| usize::try_from(i).ok())
        else {
            return false;
        };
        self.assertion_index = Some(index);
        self.category = match get("flow.error.category").and_then(Value::as_str) {
            Some("sql_assertion") => FailureCategory::SqlAssertion,
            Some("sql_projection") => FailureCategory::SqlProjection,
            Some("sql_type") => FailureCategory::SqlType,
            Some("unavailable_input") => FailureCategory::UnavailableInput,
            _ => self.category,
        };
        const TYPE_NAMES: &[&str] = &[
            "null",
            "bool",
            "boolean",
            "int",
            "integer",
            "decimal",
            "string",
            "bytes",
            "timestamp",
            "array",
            "object",
        ];
        for (key, allowed) in [
            (
                "projection",
                &[
                    "rows",
                    "first_row",
                    "scalar",
                    "row_count",
                    "affected_rows",
                    "row",
                    "column",
                    "cell",
                    "exists",
                ][..],
            ),
            ("predicate", &["eq", "ne", "lt", "lte", "gt", "gte"][..]),
            ("expected_type", TYPE_NAMES),
            ("actual_type", TYPE_NAMES),
        ] {
            if let Some(text) = get(&format!("flow.assertion.{key}"))
                .and_then(Value::as_str)
                .filter(|s| allowed.contains(s))
            {
                self.context.insert(key, Value::from(text));
            }
        }
        true
    }
}

impl RunDiagnostic {
    pub(super) fn resolve(&mut self, merged: &MergedDocument) {
        if let Some((file, field)) = merged.field_origin(&self.location.field) {
            if file != "<draft>" {
                self.location.file = Some(file.into());
            }
            self.location.field = field.into();
        }
    }

    pub(super) fn redact(&mut self, protected: &impl Fn(&Value) -> bool) {
        let mask = |text: &mut String| {
            // Keep even the first diagnostic (especially RunTimeout) within
            // budget for arbitrary user-defined IDs and escaped JSON strings.
            if text.len() > 1024
                || text.chars().any(char::is_control)
                || protected(&Value::from(text.as_str()))
            {
                *text = "[REDACTED]".into();
            }
        };
        let omit = |index: &mut Option<usize>| {
            if index.is_some_and(|i| protected(&Value::from(i))) {
                *index = None;
            }
        };
        mask(&mut self.code);
        mask(&mut self.message);
        mask(&mut self.hint);
        mask(&mut self.location.field);
        for label in [&mut self.location.step_id, &mut self.location.file]
            .into_iter()
            .flatten()
        {
            mask(label);
        }
        let execution = &mut self.execution;
        if protected(&serde_json::to_value(execution.category).unwrap()) {
            execution.category = FailureCategory::Redacted;
        }
        if protected(&serde_json::to_value(execution.origin).unwrap()) {
            execution.origin = FailureOrigin::Redacted;
        }
        omit(&mut execution.step_index);
        omit(&mut execution.check_index);
        omit(&mut execution.assertion_index);
        for at in &mut execution.iteration {
            mask(&mut at.step_id);
            omit(&mut at.index);
        }
        execution.context.retain(|_, value| !protected(value));
    }
}
