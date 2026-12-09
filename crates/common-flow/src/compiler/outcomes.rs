use super::*;

impl Compiler {
    pub(super) fn classifications(
        &mut self,
        step: &StepDefinition,
        action: &ActionPlan,
        at: &DiagnosticLocation,
    ) {
        if step.precondition.is_none() && step.known_issue.is_none() {
            return;
        }
        self.classifications = true;
        if self.legacy {
            self.classification_error(at, "Outcome annotations require a typed flow");
        }
        if let Some(precondition) = &step.precondition {
            if !text(&precondition.reason, 1024) {
                self.classification_error(
                    &at.child("precondition.reason"),
                    "Preconditions require a bounded, nonempty reason",
                );
            }
        }
        if let Some(issue) = &step.known_issue {
            let at = at.child("known_issue");
            if self.cleanup_depth != 0 {
                self.classification_error(&at, "Cleanup failures cannot be expected failures");
            }
            if !text(&issue.reference, 512) || !text(&issue.reason, 1024) {
                self.classification_error(
                    &at,
                    "Known issues require a bounded reference and reason",
                );
            }
            let contracts = match action {
                ActionPlan::Assert(_) => {
                    BTreeMap::from([("condition".into(), "AssertionFailed".into())])
                }
                ActionPlan::Domain { executor, .. } => executor.assertion_contracts(),
                _ => BTreeMap::new(),
            };
            let expected = &issue.expected;
            let ids: BTreeSet<_> = expected.assertions.iter().collect();
            if expected.code.is_empty()
                || expected.code.len() > 64
                || !expected
                    .code
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                || expected.assertions.is_empty()
                || expected.assertions.len() > 32
                || ids.len() != expected.assertions.len()
                || expected
                    .assertions
                    .iter()
                    .any(|id| contracts.get(id) != Some(&expected.code))
            {
                self.classification_error(&at.child("expected"), "Expected failures must name exact assertion IDs and their declared failure code on this leaf step");
            }
        }
    }
    fn classification_error(&mut self, at: &DiagnosticLocation, message: &str) {
        self.error(DiagnosticCode::Domain("InvalidClassification".into()), at, message,
            "Use a precondition with a reason, or annotate a leaf assertion with a reference, reason and exact expected signature; cleanup annotations cannot suppress failures.");
    }
}
fn text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}
