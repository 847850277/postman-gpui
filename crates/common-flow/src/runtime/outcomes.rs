use super::*;
use crate::expression::Analysis;

impl Runner {
    pub(super) fn remember_value(&mut self, value: &ValueReference) {
        let mut analysis = Analysis::default();
        let _ = analysis.value(value, 0);
        for literal in analysis.sensitive_literals {
            self.redactor.remember(&literal);
        }
    }
    fn remember_condition(&mut self, condition: &ConditionExpr) {
        let mut analysis = Analysis::default();
        let _ = analysis.condition(condition, 0);
        for literal in analysis.sensitive_literals {
            self.redactor.remember(&literal);
        }
    }
    /// Seed annotation redaction before emitting events, including literals in
    /// branches that may never execute. This never evaluates expressions or I/O.
    pub(super) fn remember_steps(&mut self, steps: &[Arc<StepPlan>]) {
        for step in steps {
            if let Some(c) = &step.when {
                self.remember_condition(c);
            }
            if let Some(p) = &step.precondition {
                self.remember_condition(&p.condition);
            }
            if let Some(c) = &step.finally {
                self.remember_steps(&c.steps);
            }
            match &step.action {
                ActionPlan::Assert(c) => self.remember_condition(c),
                ActionPlan::Domain { reads, .. } => {
                    for v in reads.values() {
                        self.remember_value(v);
                    }
                }
                ActionPlan::Group {
                    steps,
                    outputs,
                    inputs,
                    inner_finally,
                    ..
                } => {
                    if let Some(inputs) = inputs {
                        for i in inputs {
                            self.remember_value(&i.value);
                        }
                    }
                    for (o, _) in outputs {
                        self.remember_value(&o.value);
                    }
                    if let Some(c) = inner_finally {
                        self.remember_steps(&c.steps);
                    }
                    self.remember_steps(steps);
                }
                ActionPlan::ForEach { items, steps, .. } => {
                    self.remember_value(items);
                    self.remember_steps(steps);
                }
                ActionPlan::RepeatUntil {
                    until,
                    fail_when,
                    carry,
                    steps,
                    ..
                } => {
                    self.remember_condition(until);
                    if let Some(c) = fail_when {
                        self.remember_condition(c);
                    }
                    for c in carry {
                        self.remember_value(&c.initial);
                    }
                    self.remember_steps(steps);
                }
            }
        }
    }

    /// Block dependent work conservatively. Even fallback expressions cannot
    /// silently turn an unexecuted required scenario into a successful action.
    pub(super) fn blocked_dependency(&self, step: &StepPlan) -> bool {
        let mut analysis = Analysis::default();
        if let Some(when) = &step.when {
            let _ = analysis.condition(when, 0);
        }
        if let Some(precondition) = &step.precondition {
            analysis.nodes = 0;
            let _ = analysis.condition(&precondition.condition, 0);
        }
        analysis.nodes = 0;
        match &step.action {
            ActionPlan::Assert(condition) => {
                let _ = analysis.condition(condition, 0);
            }
            ActionPlan::Domain { reads, .. } => {
                for value in reads.values() {
                    analysis.nodes = 0;
                    let _ = analysis.value(value, 0);
                }
            }
            ActionPlan::Group {
                inputs: Some(inputs),
                ..
            } => {
                for input in inputs {
                    analysis.nodes = 0;
                    let _ = analysis.value(&input.value, 0);
                }
            }
            ActionPlan::ForEach { items, .. } => {
                let _ = analysis.value(items, 0);
            }
            ActionPlan::RepeatUntil { carry, .. } => {
                for carry in carry {
                    analysis.nodes = 0;
                    let _ = analysis.value(&carry.initial, 0);
                }
            }
            ActionPlan::Group { outputs, .. } => {
                for (output, _) in outputs {
                    analysis.nodes = 0;
                    let _ = analysis.value(&output.value, 0);
                }
            }
        }
        analysis.references.iter().any(|reference| match reference {
            Reference::Output(id, _) => self.context.blocked_steps.contains(id),
            Reference::Symbol(name) => {
                !self.context.inputs.contains_key(name)
                    && name
                        .split_once('.')
                        .is_some_and(|(id, _)| self.context.blocked_steps.contains(id))
            }
            Reference::Input(_) => false,
        })
    }
    pub(super) fn safe_reason(&self, value: &str, sensitive: bool) -> String {
        if sensitive {
            "[REDACTED]".into()
        } else {
            self.redactor.text(value)
        }
    }
    pub(super) async fn classify(
        &mut self,
        step: &StepPlan,
        outcome: StepClassificationKind,
        reason: Option<String>,
        known_issue: Option<KnownIssueResult>,
    ) {
        let Some(outcomes) = &mut self.outcomes else {
            return;
        };
        let classification = StepClassification {
            step_id: step.id.clone(),
            iteration: self.path.clone(),
            outcome,
            reason,
            known_issue,
        };
        outcomes.counts.observe(outcome);
        outcomes.steps.push(classification.clone());
        self.emit(FlowEvent::StepClassified {
            classification: Box::new(classification),
        })
        .await;
    }
    pub(super) async fn block(&mut self, step: &StepPlan, reason: &str, sensitive: bool) {
        self.blocked += 1;
        self.context.blocked_steps.insert(step.id.clone());
        self.context.outputs.retain(|(id, _), _| id != &step.id);
        let reason = self.safe_reason(reason, sensitive);
        if !self.cleanup_budgets.is_empty() {
            self.failure(
                FailureOrigin::Cleanup,
                &step.id,
                StepError::new("CleanupBlocked", "cleanup prerequisite was not satisfied"),
                sensitive,
            );
        }
        self.emit(FlowEvent::StepSkipped {
            step_id: step.id.clone(),
        })
        .await;
        self.classify(
            step,
            StepClassificationKind::SkippedPrecondition,
            Some(reason),
            None,
        )
        .await;
    }
    pub(super) fn expectation(
        &mut self,
        step: &StepPlan,
        start: usize,
        end: usize,
        body_succeeded: bool,
        sensitive: bool,
    ) -> Option<KnownIssueResult> {
        let issue = step.known_issue.as_ref()?;
        if !self.cleanup_budgets.is_empty() || self.cancellation.is_cancelled() {
            return None;
        }
        let observed = self
            .failure_evidence
            .get(start)
            .and_then(Option::as_ref)
            .map(|e| e.assertions.clone())
            .unwrap_or_default();
        let mut original_failure = None;
        let outcome = if body_succeeded {
            ExpectationOutcome::Xpass
        } else if end == start + 1
            && self
                .failure_evidence
                .get(start)
                .and_then(Option::as_ref)
                .is_some_and(|evidence| {
                    evidence.code == issue.expected.code
                        && evidence.assertions.iter().collect::<BTreeSet<_>>()
                            == issue.expected.assertions.iter().collect::<BTreeSet<_>>()
                })
            && self.failures[start].origin == FailureOrigin::Step
        {
            let original = self.failures.remove(start);
            self.failure_evidence.remove(start);
            if let Some(index) = self.context.failures.iter().rposition(|f| f == &original) {
                self.context.failures.remove(index);
            }
            original_failure = Some(original);
            ExpectationOutcome::Xfail
        } else {
            if end > start {
                original_failure = Some(self.failures[start].clone());
            }
            ExpectationOutcome::Unmatched
        };
        Some(KnownIssueResult {
            reference: self.safe_reason(&issue.reference, sensitive),
            reason: self.safe_reason(&issue.reason, sensitive),
            outcome,
            assertions: observed
                .iter()
                .map(|id| self.safe_reason(id, sensitive))
                .collect(),
            expected_assertions: issue
                .expected
                .assertions
                .iter()
                .map(|id| self.safe_reason(id, sensitive))
                .collect(),
            expected_code: self.safe_reason(&issue.expected.code, sensitive),
            original_failure,
        })
    }
}
