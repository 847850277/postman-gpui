mod outcomes;
use crate::{
    expression::{Analysis, Reference},
    inspection::sensitive_name,
    plan::{ActionPlan, CleanupPlan, StepPlan},
    *,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::Arc,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiagnosticCode {
    InvalidName,
    DuplicateName,
    EmptyFlow,
    StepLimitExceeded,
    UnknownInput,
    UnavailableOutput,
    InvalidExpression,
    ExpressionTooDeep,
    InvalidLoop,
    Domain(String),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticLocation {
    pub field: String,
    pub step_id: Option<String>,
}
impl DiagnosticLocation {
    pub fn root(field: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            step_id: None,
        }
    }
    pub fn child(&self, field: impl fmt::Display) -> Self {
        Self {
            field: format!("{}.{field}", self.field),
            step_id: self.step_id.clone(),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: DiagnosticCode,
    pub location: DiagnosticLocation,
    pub message: String,
    pub hint: Option<String>,
}
impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.location.field, self.message)
    }
}
#[derive(Debug, Clone, Default)]
pub struct CompileEnvironment {
    pub max_steps: Option<usize>,
}
#[derive(Clone, Default)]
struct Scope {
    inputs: BTreeMap<String, bool>,
    types: BTreeMap<String, ValueType>,
    output_types: BTreeMap<(String, String), ValueType>,
    outputs: BTreeMap<(String, String), bool>,
}
#[derive(Default)]
struct Compiler {
    legacy: bool,
    classifications: bool,
    cleanup_depth: usize,
    errors: Vec<Diagnostic>,
    ids: BTreeSet<String>,
    count: usize,
    max_steps: Option<usize>,
    nesting: usize,
}

/// Pure structural and domain compilation. Plans own the expression/metadata
/// snapshot returned by each domain. No runtime registry can replace the executor.
pub fn compile_flow(
    source: &FlowDefinition,
    environment: &CompileEnvironment,
) -> Result<FlowPlan, Vec<Diagnostic>> {
    compile(source, environment, false)
}

/// Compile through the same kernel with JSON v1 compatibility: explicit taint,
/// shadowable built-ins, and Continue advancing to the next iteration.
/// Typed/Decimal behavior remains the default `compile_flow` contract.
pub fn compile_legacy_flow(
    source: &FlowDefinition,
    environment: &CompileEnvironment,
) -> Result<FlowPlan, Vec<Diagnostic>> {
    compile(source, environment, true)
}
fn compile(
    source: &FlowDefinition,
    environment: &CompileEnvironment,
    legacy: bool,
) -> Result<FlowPlan, Vec<Diagnostic>> {
    let mut c = Compiler {
        legacy,
        max_steps: environment.max_steps,
        ..Default::default()
    };
    c.name(&source.name, &DiagnosticLocation::root("flow.name"));
    let mut scope = Scope::default();
    for (index, input) in source.inputs.iter().enumerate() {
        let at = DiagnosticLocation::root(format!("flow.inputs[{index}]"));
        c.name(&input.name, &at);
        if !legacy && is_builtin_variable(&input.name) {
            c.error(
                DiagnosticCode::InvalidName,
                &at,
                "built-in variables cannot be shadowed",
                "rename the input",
            );
        }
        let sensitive = input.sensitive
            || sensitive_name(&input.name)
            || input.default.as_ref().is_some_and(FlowValue::is_sensitive);
        if scope.inputs.insert(input.name.clone(), sensitive).is_some() {
            c.duplicate(&at);
        }
    }
    let mut steps = c.steps(
        &source.steps,
        &mut scope,
        &DiagnosticLocation::root("flow.steps"),
        0,
        false,
    );
    // Solve carry cycles over compiled metadata, without invoking domain compilation again.
    if !legacy && c.errors.is_empty() {
        scope.outputs.clear();
        refresh_steps(&mut steps, &mut scope, false);
    }
    let finally = c.cleanup(
        source.finally.as_ref(),
        &scope,
        &DiagnosticLocation::root("flow.finally"),
        0,
        false,
    );
    let mut names = BTreeSet::new();
    let mut outputs = Vec::new();
    for (index, output) in source.outputs.iter().enumerate() {
        let at = DiagnosticLocation::root(format!("flow.outputs[{index}]"));
        c.unique(&output.name, &mut names, &at);
        let taint = c.value(&output.value, &scope, &at) || sensitive_name(&output.name);
        outputs.push((output.clone(), taint));
    }
    if c.errors.is_empty() {
        Ok(FlowPlan {
            legacy,
            classifications: c.classifications,
            name: source.name.clone(),
            inputs: source.inputs.clone(),
            steps,
            outputs,
            finally,
        })
    } else {
        Err(c.errors)
    }
}
impl Compiler {
    fn cleanup(
        &mut self,
        source: Option<&CleanupDefinition>,
        scope: &Scope,
        at: &DiagnosticLocation,
        depth: usize,
        taint: bool,
    ) -> Option<CleanupPlan> {
        source.map(|source| {
            if self.legacy
                || !(1..=60_000).contains(&source.timeout_ms)
                || !(1..=10_000).contains(&source.max_steps)
            {
                self.error(
                    DiagnosticCode::InvalidExpression,
                    at,
                    "cleanup requires timeout_ms 1..=60000 and max_steps 1..=10000 in a typed flow",
                    "provide bounded cleanup budgets",
                );
            }
            let mut scope = scope.clone();
            self.cleanup_depth += 1;
            let mut steps = self.steps(&source.steps, &mut scope, &at.child("steps"), depth, taint);
            self.cleanup_depth -= 1;
            if self.errors.is_empty() {
                refresh_steps(&mut steps, &mut scope, taint);
            }
            CleanupPlan {
                steps,
                timeout_ms: source.timeout_ms,
                max_steps: source.max_steps,
            }
        })
    }
    fn value_type(
        &mut self,
        value: &ValueReference,
        kind: ValueType,
        at: &DiagnosticLocation,
        scope: &Scope,
    ) {
        if static_type(value, scope).is_some_and(|t| t != kind) {
            self.error(
                DiagnosticCode::Domain("SubflowType".into()),
                at,
                "value does not match the declared type",
                "use an explicit conversion or correct the binding",
            );
        }
    }
    fn error(
        &mut self,
        code: DiagnosticCode,
        at: &DiagnosticLocation,
        message: impl Into<String>,
        hint: impl Into<String>,
    ) {
        self.errors.push(Diagnostic {
            code,
            location: at.clone(),
            message: message.into(),
            hint: Some(hint.into()),
        });
    }
    fn name(&mut self, name: &str, at: &DiagnosticLocation) {
        if name.trim().is_empty() {
            self.error(
                DiagnosticCode::InvalidName,
                at,
                "name cannot be empty",
                "provide a nonempty name",
            );
        }
    }
    fn duplicate(&mut self, at: &DiagnosticLocation) {
        self.error(
            DiagnosticCode::DuplicateName,
            at,
            "duplicate name",
            "use distinct names in this scope",
        );
    }
    fn unique(&mut self, name: &str, names: &mut BTreeSet<String>, at: &DiagnosticLocation) {
        self.name(name, at);
        if !names.insert(name.into()) {
            self.duplicate(at);
        }
    }
    fn analysis(
        &mut self,
        analysis: Analysis,
        result: Result<(), String>,
        scope: &Scope,
        at: &DiagnosticLocation,
    ) -> bool {
        if let Err(message) = result {
            self.error(
                DiagnosticCode::InvalidExpression,
                at,
                message,
                "use a nonempty expression with at most 64 nested levels",
            );
        }
        let mut sensitive = analysis.sensitive;
        for reference in analysis.references {
            match reference {
                Reference::Symbol(name) => {
                    if let Some(taint) = scope.inputs.get(&name) {
                        sensitive |= taint;
                    } else if is_builtin_variable(&name) {
                    } else if let Some((step, output)) = name.split_once('.') {
                        sensitive |= self.output(step, output, scope, at);
                    } else {
                        self.error(
                            DiagnosticCode::UnknownInput,
                            at,
                            format!("undeclared input '{name}'"),
                            "declare the calc input",
                        );
                    }
                }
                Reference::Input(name) => {
                    if let Some(taint) = scope.inputs.get(&name) {
                        sensitive |= taint;
                    } else if !is_builtin_variable(&name) {
                        self.error(
                            DiagnosticCode::UnknownInput,
                            at,
                            format!("undeclared input '{name}'"),
                            "declare the input or use an in-scope loop binding",
                        );
                    }
                }
                Reference::Output(step, name) => {
                    sensitive |= self.output(&step, &name, scope, at);
                }
            }
        }
        sensitive
    }
    fn value(&mut self, value: &ValueReference, scope: &Scope, at: &DiagnosticLocation) -> bool {
        let mut a = Analysis {
            legacy: self.legacy,
            ..Default::default()
        };
        let result = a.value(value, 0);
        self.analysis(a, result, scope, at)
    }
    fn condition(&mut self, value: &ConditionExpr, scope: &Scope, at: &DiagnosticLocation) -> bool {
        let mut a = Analysis {
            legacy: self.legacy,
            ..Default::default()
        };
        let result = a.condition(value, 0);
        self.analysis(a, result, scope, at)
    }
    fn output(&mut self, step: &str, name: &str, scope: &Scope, at: &DiagnosticLocation) -> bool {
        if let Some(value) = scope.outputs.get(&(step.into(), name.into())) {
            *value
        } else {
            self.error(
                DiagnosticCode::UnavailableOutput,
                at,
                format!("output '{step}.{name}' must refer to an export of an earlier step"),
                "declare the output and reference it only after its step in the same scope",
            );
            false
        }
    }
    fn loop_limit(&mut self, limit: usize, depth: usize, at: &DiagnosticLocation) {
        if !(1..=10_000).contains(&limit) {
            self.error(
                DiagnosticCode::InvalidLoop,
                at,
                "max_iterations must be between 1 and 10000",
                "provide an explicit bounded limit",
            );
        }
        if depth >= 3 {
            self.error(
                DiagnosticCode::InvalidLoop,
                at,
                "loops may nest at most 3 levels",
                "reduce loop nesting",
            );
        }
    }
    fn binding(&mut self, name: &str, scope: &Scope, at: &DiagnosticLocation) {
        self.name(name, at);
        if (!self.legacy && is_builtin_variable(name)) || scope.inputs.contains_key(name) {
            self.error(
                DiagnosticCode::DuplicateName,
                at,
                "loop binding must not shadow an input or built-in",
                "use a distinct loop binding",
            );
        }
    }
    fn steps(
        &mut self,
        source: &[StepDefinition],
        scope: &mut Scope,
        at: &DiagnosticLocation,
        depth: usize,
        parent_taint: bool,
    ) -> Vec<Arc<StepPlan>> {
        // Stop recursion on invalid definitions rather than merely reporting depth.
        if depth > 3 {
            return vec![];
        }
        if self.nesting >= 64 {
            self.error(
                DiagnosticCode::ExpressionTooDeep,
                at,
                "step scopes may nest at most 64 levels",
                "reduce group, loop, or cleanup nesting",
            );
            return vec![];
        }
        self.nesting += 1;
        if source.is_empty() {
            self.error(
                DiagnosticCode::EmptyFlow,
                at,
                "step group must not be empty",
                "add at least one domain step",
            );
        }
        let mut plans = Vec::new();
        for (index, step) in source.iter().enumerate() {
            let at = DiagnosticLocation {
                field: format!("{}[{index}]", at.field),
                step_id: Some(step.id.clone()),
            };
            self.count += 1;
            if self.max_steps.is_some_and(|n| self.count > n) {
                self.error(
                    DiagnosticCode::StepLimitExceeded,
                    &at,
                    "flow exceeds the configured step limit",
                    "reduce the number of steps",
                );
            }
            self.name(&step.id, &at.child("id"));
            self.name(&step.name, &at.child("name"));
            if !self.ids.insert(step.id.clone()) {
                self.duplicate(&at.child("id"));
            }
            let mut taint = parent_taint;
            if let Some(precondition) = &step.precondition {
                taint |= self.condition(
                    &precondition.condition,
                    scope,
                    &at.child("precondition.condition"),
                );
            }
            if let Some(when) = &step.when {
                taint |= self.condition(when, scope, &at.child("when"));
            }
            let mut cleanup_scope = None;
            let action = match &step.action {
                StepAction::Assert(condition) => {
                    taint |= self.condition(condition, scope, &at.child("condition"));
                    ActionPlan::Assert(condition.clone())
                }
                StepAction::Group(group)
                | StepAction::Subflow(SubflowDefinition { body: group, .. }) => {
                    let (inputs, output_types, mut child) =
                        if let StepAction::Subflow(call) = &step.action {
                            let mut child = Scope::default();
                            for (i, input) in call.inputs.iter().enumerate() {
                                let location = at.child(format!("bindings[{i}]"));
                                self.name(&input.name, &location);
                                if is_builtin_variable(&input.name) {
                                    self.error(
                                        DiagnosticCode::InvalidName,
                                        &location,
                                        "reserved call input",
                                        "rename the input",
                                    );
                                }
                                let t = self.value(&input.value, scope, &location)
                                    || input.sensitive
                                    || sensitive_name(&input.name);
                                taint |= t;
                                if child.inputs.insert(input.name.clone(), t).is_some() {
                                    self.duplicate(&location);
                                }
                                self.value_type(&input.value, input.value_type, &location, scope);
                                child.types.insert(input.name.clone(), input.value_type);
                            }
                            if call.output_types.len() != group.outputs.len()
                                || group
                                    .outputs
                                    .iter()
                                    .any(|o| !call.output_types.contains_key(&o.name))
                            {
                                self.error(
                                    DiagnosticCode::InvalidExpression,
                                    &at.child("outputs"),
                                    "call outputs require exact type declarations",
                                    "declare a type for every output",
                                );
                            }
                            (Some(call.inputs.clone()), call.output_types.clone(), child)
                        } else {
                            (None, BTreeMap::new(), scope.clone())
                        };
                    let steps =
                        self.steps(&group.steps, &mut child, &at.child("steps"), depth, taint);
                    let mut names = BTreeSet::new();
                    let mut outputs = Vec::new();
                    for (i, output) in group.outputs.iter().enumerate() {
                        let location = at.child(format!("outputs[{i}]"));
                        self.unique(&output.name, &mut names, &location);
                        let value_taint = self.value(&output.value, &child, &location);
                        if let Some(kind) = output_types.get(&output.name) {
                            self.value_type(&output.value, *kind, &location, &child);
                            scope
                                .output_types
                                .insert((step.id.clone(), output.name.clone()), *kind);
                        }
                        let sensitive = taint || value_taint || sensitive_name(&output.name);
                        scope
                            .outputs
                            .insert((step.id.clone(), output.name.clone()), sensitive);
                        outputs.push((output.clone(), sensitive));
                    }
                    let inner_finally = if let StepAction::Subflow(call) = &step.action {
                        self.cleanup(
                            call.finally.as_ref(),
                            &child,
                            &at.child("module.finally"),
                            depth,
                            taint,
                        )
                    } else {
                        cleanup_scope = Some(child);
                        None
                    };
                    ActionPlan::Group {
                        steps,
                        outputs,
                        inputs,
                        output_types,
                        inner_finally,
                    }
                }
                StepAction::Domain(domain) => {
                    let contract = match domain.compile(&at) {
                        Ok(contract) => contract,
                        Err(errors) => {
                            if errors.is_empty() {
                                self.error(
                                    DiagnosticCode::Domain("InvalidContract".into()),
                                    &at,
                                    "domain rejected a step without diagnostics",
                                    "return at least one diagnostic",
                                );
                            }
                            self.errors.extend(errors);
                            continue;
                        }
                    };
                    for (name, read) in &contract.reads {
                        self.name(name, &at.child(format!("reads.{name}")));
                        taint |= self.value(read, scope, &at.child(format!("reads.{name}")));
                    }
                    let mut writes = contract.writes;
                    for (name, output) in &mut writes {
                        self.name(name, &at.child(format!("writes.{name}")));
                        output.sensitive |= !self.legacy && (taint || sensitive_name(name));
                        scope
                            .outputs
                            .insert((step.id.clone(), name.clone()), output.sensitive);
                    }
                    ActionPlan::Domain {
                        reads: contract.reads,
                        writes,
                        executor: contract.executor,
                    }
                }
                StepAction::ForEach(l) => {
                    self.loop_limit(l.max_iterations, depth, &at);
                    taint |= self.value(&l.items, scope, &at.child("items"));
                    let mut child = scope.clone();
                    self.name(&l.item_name, &at.child("as"));
                    if !self.legacy && is_builtin_variable(&l.item_name) {
                        self.error(
                            DiagnosticCode::InvalidName,
                            &at,
                            "loop binding cannot shadow a built-in",
                            "rename the loop binding",
                        );
                    }
                    child.inputs.insert(l.item_name.clone(), taint);
                    if let Some(name) = &l.index_name {
                        self.name(name, &at.child("index_as"));
                        if name == &l.item_name || (!self.legacy && is_builtin_variable(name)) {
                            self.duplicate(&at.child("index_as"));
                        }
                        child.inputs.insert(name.clone(), taint);
                    }
                    let steps =
                        self.steps(&l.steps, &mut child, &at.child("steps"), depth + 1, taint);
                    let mut names = BTreeSet::new();
                    let mut sensitivity = BTreeMap::new();
                    for collect in &l.collect {
                        self.unique(&collect.name, &mut names, &at.child("collect"));
                        if scope
                            .outputs
                            .contains_key(&(collect.step_id.clone(), collect.output.clone()))
                        {
                            self.error(
                                DiagnosticCode::UnavailableOutput,
                                &at,
                                "collection must reference a loop-body output",
                                "collect an output declared inside this loop",
                            );
                        }
                        let sensitive = self.output(
                            &collect.step_id,
                            &collect.output,
                            &child,
                            &at.child("collect"),
                        ) || taint
                            || sensitive_name(&collect.name);
                        sensitivity.insert(collect.name.clone(), sensitive);
                        scope
                            .outputs
                            .insert((step.id.clone(), collect.name.clone()), sensitive);
                    }
                    ActionPlan::ForEach {
                        items: l.items.clone(),
                        item_name: l.item_name.clone(),
                        index_name: l.index_name.clone(),
                        max_iterations: l.max_iterations,
                        on_error: l.on_error,
                        steps,
                        collect: l.collect.clone(),
                        sensitivity,
                    }
                }
                StepAction::RepeatUntil(l) => {
                    self.loop_limit(l.max_iterations, depth, &at);
                    if !(1..=60_000).contains(&l.interval_ms)
                        || !(1..=86_400_000).contains(&l.timeout_ms)
                    {
                        self.error(
                            DiagnosticCode::InvalidLoop,
                            &at,
                            "interval_ms must be 1..=60000 and timeout_ms 1..=86400000",
                            "provide bounded interval and timeout values",
                        );
                    }
                    let mut child = scope.clone();
                    for carry in &l.carry {
                        self.binding(&carry.name, &child, &at.child("carry"));
                        let initial = self.value(&carry.initial, scope, &at.child("carry.initial"));
                        taint |= initial;
                        child.inputs.insert(carry.name.clone(), initial);
                    }
                    let steps =
                        self.steps(&l.steps, &mut child, &at.child("steps"), depth + 1, taint);
                    for carry in &l.carry {
                        self.output(
                            &carry.step_id,
                            &carry.output,
                            &child,
                            &at.child("carry.from"),
                        );
                        if scope
                            .outputs
                            .contains_key(&(carry.step_id.clone(), carry.output.clone()))
                        {
                            self.error(
                                DiagnosticCode::UnavailableOutput,
                                &at,
                                "carry must reference a loop-body output",
                                "use an output declared in the repeat body",
                            );
                        }
                    }
                    self.condition(&l.until, &child, &at.child("until"));
                    if let Some(condition) = &l.fail_when {
                        self.condition(condition, &child, &at.child("fail_when"));
                    }
                    ActionPlan::RepeatUntil {
                        max_iterations: l.max_iterations,
                        interval_ms: l.interval_ms,
                        timeout_ms: l.timeout_ms,
                        until: l.until.clone(),
                        fail_when: l.fail_when.clone(),
                        carry: l.carry.clone(),
                        steps,
                    }
                }
            };
            self.classifications(step, &action, &at);
            let finally = self.cleanup(
                step.finally.as_ref(),
                cleanup_scope.as_ref().unwrap_or(scope),
                &at.child("finally"),
                depth,
                taint,
            );
            plans.push(Arc::new(StepPlan {
                precondition: step.precondition.clone(),
                known_issue: step.known_issue.clone(),
                id: step.id.clone(),
                when: step.when.clone(),
                sensitive: taint,
                action,
                finally,
            }));
        }
        self.nesting -= 1;
        plans
    }
}

// Sensitivity is monotonic. A repeat carry feeds the preceding iteration's output
// back into a local input; iterate until no carry can acquire additional taint.
fn analyzed_sensitive(analysis: Analysis, scope: &Scope) -> bool {
    analysis.sensitive
        || analysis.references.iter().any(|r| match r {
            Reference::Input(n) => scope.inputs.get(n).copied().unwrap_or(false),
            Reference::Output(s, n) => scope
                .outputs
                .get(&(s.clone(), n.clone()))
                .copied()
                .unwrap_or(false),
            Reference::Symbol(n) => scope.inputs.get(n).copied().unwrap_or_else(|| {
                n.split_once('.').is_some_and(|(s, n)| {
                    scope
                        .outputs
                        .get(&(s.into(), n.into()))
                        .copied()
                        .unwrap_or(false)
                })
            }),
        })
}
fn value_sensitive(value: &ValueReference, scope: &Scope) -> bool {
    let mut analysis = Analysis::default();
    let _ = analysis.value(value, 0);
    analyzed_sensitive(analysis, scope)
}
fn refresh_steps(steps: &mut [Arc<StepPlan>], scope: &mut Scope, parent: bool) {
    for step in steps {
        let step = Arc::make_mut(step);
        let mut taint = parent || step.sensitive;
        if let Some(precondition) = &step.precondition {
            let mut analysis = Analysis::default();
            let _ = analysis.condition(&precondition.condition, 0);
            taint |= analyzed_sensitive(analysis, scope);
        }
        if let Some(condition) = &step.when {
            let mut analysis = Analysis::default();
            let _ = analysis.condition(condition, 0);
            taint |= analyzed_sensitive(analysis, scope);
        }
        let mut cleanup_scope = None;
        match &mut step.action {
            ActionPlan::Assert(condition) => {
                let mut analysis = Analysis::default();
                let _ = analysis.condition(condition, 0);
                taint |= analyzed_sensitive(analysis, scope);
            }
            ActionPlan::Group {
                steps,
                outputs,
                inputs,
                inner_finally,
                ..
            } => {
                let isolated = inputs.is_some();
                let mut child = if let Some(inputs) = inputs {
                    let mut child = Scope::default();
                    for input in inputs {
                        input.sensitive |=
                            value_sensitive(&input.value, scope) || sensitive_name(&input.name);
                        taint |= input.sensitive;
                        child.inputs.insert(input.name.clone(), input.sensitive);
                    }
                    child
                } else {
                    scope.clone()
                };
                refresh_steps(steps, &mut child, taint);
                for (output, sensitive) in outputs {
                    *sensitive |= taint || value_sensitive(&output.value, &child);
                    scope
                        .outputs
                        .insert((step.id.clone(), output.name.clone()), *sensitive);
                }
                if let Some(cleanup) = inner_finally {
                    refresh_steps(&mut cleanup.steps, &mut child, taint);
                }
                if !isolated {
                    cleanup_scope = Some(child);
                }
            }
            ActionPlan::Domain { reads, writes, .. } => {
                taint |= reads.values().any(|v| value_sensitive(v, scope));
                for (name, write) in writes {
                    write.sensitive |= taint;
                    scope
                        .outputs
                        .insert((step.id.clone(), name.clone()), write.sensitive);
                }
            }
            ActionPlan::ForEach {
                items,
                item_name,
                index_name,
                steps,
                collect,
                sensitivity,
                ..
            } => {
                taint |= value_sensitive(items, scope);
                let mut child = scope.clone();
                child.inputs.insert(item_name.clone(), taint);
                if let Some(name) = index_name {
                    child.inputs.insert(name.clone(), taint);
                }
                refresh_steps(steps, &mut child, taint);
                for c in collect {
                    let sensitive = taint
                        || sensitivity[&c.name]
                        || child.outputs[&(c.step_id.clone(), c.output.clone())];
                    sensitivity.insert(c.name.clone(), sensitive);
                    scope
                        .outputs
                        .insert((step.id.clone(), c.name.clone()), sensitive);
                }
            }
            ActionPlan::RepeatUntil { carry, steps, .. } => {
                let mut child = scope.clone();
                for c in carry.iter() {
                    child
                        .inputs
                        .insert(c.name.clone(), value_sensitive(&c.initial, scope));
                }
                loop {
                    refresh_steps(steps, &mut child, taint);
                    let mut changed = false;
                    for c in carry.iter() {
                        if child.outputs[&(c.step_id.clone(), c.output.clone())]
                            && !child.inputs[&c.name]
                        {
                            child.inputs.insert(c.name.clone(), true);
                            changed = true;
                        }
                    }
                    if !changed {
                        break;
                    }
                }
            }
        }
        if let Some(cleanup) = &mut step.finally {
            refresh_steps(
                &mut cleanup.steps,
                &mut cleanup_scope.unwrap_or_else(|| scope.clone()),
                taint,
            );
        }
        step.sensitive = taint;
    }
}

fn static_type(value: &ValueReference, scope: &Scope) -> Option<ValueType> {
    value.inferred_type(&scope.types).or_else(|| match value {
        ValueReference::StepOutput { step_id, name } => scope
            .output_types
            .get(&(step_id.clone(), name.clone()))
            .copied(),
        _ => None,
    })
}
