//! Explicit prerequisites and narrowly matched assertion expectations.
use crate::{ConditionExpr, IterationFailure, IterationLocation};
use serde::{Deserialize, Serialize};

#[derive(Clone)]
pub struct Precondition {
    pub condition: ConditionExpr,
    pub reason: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KnownIssue {
    pub reference: String,
    pub reason: String,
    pub expected: ExpectedFailure,
}
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ExpectedFailure {
    pub code: String,
    pub assertions: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepClassificationKind {
    Passed,
    Failed,
    Skipped,
    SkippedPrecondition,
    Blocked,
    Xfail,
    Xpass,
    Cancelled,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpectationOutcome {
    Xfail,
    Xpass,
    Unmatched,
}

/// Sanitized observation. Source annotations and matching operands never enter reports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct KnownIssueResult {
    pub reference: String,
    pub reason: String,
    pub outcome: ExpectationOutcome,
    pub assertions: Vec<String>,
    pub expected_assertions: Vec<String>,
    pub expected_code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_failure: Option<IterationFailure>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StepClassification {
    pub step_id: String,
    pub iteration: Vec<IterationLocation>,
    pub outcome: StepClassificationKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_issue: Option<KnownIssueResult>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct OutcomeCounts {
    pub passed: usize,
    pub failed: usize,
    pub blocked: usize,
    pub skipped: usize,
    pub xfail: usize,
    pub xpass: usize,
    pub cancelled: usize,
}
impl OutcomeCounts {
    pub fn observe(&mut self, outcome: StepClassificationKind) {
        use StepClassificationKind as K;
        match outcome {
            K::Passed => self.passed += 1,
            K::Failed => self.failed += 1,
            K::Skipped => self.skipped += 1,
            K::Blocked | K::SkippedPrecondition => self.blocked += 1,
            K::Xfail => self.xfail += 1,
            K::Xpass => self.xpass += 1,
            K::Cancelled => self.cancelled += 1,
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct OutcomeReport {
    pub counts: OutcomeCounts,
    pub steps: Vec<StepClassification>,
}

impl StepClassification {
    /// Apply host secret-label filtering to every free-text classification field.
    pub fn redact_labels(&mut self, redact: impl Fn(&mut String)) {
        redact(&mut self.step_id);
        for location in &mut self.iteration {
            redact(&mut location.step_id);
        }
        if let Some(reason) = &mut self.reason {
            redact(reason);
        }
        if let Some(issue) = &mut self.known_issue {
            redact(&mut issue.reference);
            redact(&mut issue.reason);
            redact(&mut issue.expected_code);
            issue.assertions.iter_mut().for_each(&redact);
            issue.expected_assertions.iter_mut().for_each(&redact);
            if let Some(failure) = &mut issue.original_failure {
                redact(&mut failure.failed_step);
                redact(&mut failure.code);
                redact(&mut failure.message);
                for location in &mut failure.iteration {
                    redact(&mut location.step_id);
                }
            }
        }
    }
}
impl StepClassificationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::SkippedPrecondition => "skipped_precondition",
            Self::Blocked => "blocked",
            Self::Xfail => "xfail",
            Self::Xpass => "xpass",
            Self::Cancelled => "cancelled",
        }
    }
}
