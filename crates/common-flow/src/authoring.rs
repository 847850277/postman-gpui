//! Opt-in, value-free facts from the compiler. Even a failed compilation can
//! provide names for repair, but never an executable plan.
use crate::plan::{ActionPlan, StepPlan};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Default)]
pub struct AuthoringInfo {
    /// Limit retained compiler diagnostics for bounded editor responses.
    pub diagnostic_limit: Option<std::num::NonZeroUsize>,
    /// Optional insertion point, e.g. flow.steps[2] (before that step),
    /// flow.steps[0].steps[1] or flow.outputs.
    pub position: Option<String>,
    pub visible: Option<VisibleNames>,
    /// Input name and static sensitivity in declaration order.
    pub inputs: Vec<(String, bool)>,
    pub steps: BTreeMap<String, StepFacts>,
}

#[derive(Default)]
pub struct VisibleNames {
    pub inputs: BTreeSet<String>,
    pub outputs: BTreeSet<(String, String)>,
}

#[derive(Default)]
pub struct StepFacts {
    pub guarded: bool,
    pub max_iterations: Option<usize>,
    pub sensitive: bool,
    pub reads: BTreeSet<String>,
    /// Includes implicit writes and loop collections, with final sensitivity.
    pub writes: BTreeMap<String, bool>,
}

impl AuthoringInfo {
    pub fn clear(&mut self) {
        self.visible = None;
        self.inputs.clear();
        self.steps.clear();
    }

    pub(crate) fn record(&mut self, steps: &[Arc<StepPlan>], legacy: bool) {
        for step in steps {
            let mut facts = StepFacts {
                guarded: step.when.is_some(),
                sensitive: step.sensitive,
                ..StepFacts::default()
            };
            match &step.action {
                ActionPlan::Domain { reads, writes, .. } => {
                    facts.reads.extend(reads.keys().cloned());
                    // Legacy execution keeps explicit taint separate from inspection.
                    facts.writes.extend(writes.iter().map(|(k, v)| {
                        let inspection = legacy && (step.sensitive || crate::sensitive_name(k));
                        (k.clone(), v.sensitive || inspection)
                    }));
                }
                ActionPlan::ForEach {
                    steps,
                    sensitivity,
                    max_iterations,
                    ..
                } => {
                    facts.max_iterations = Some(*max_iterations);
                    facts.writes.clone_from(sensitivity);
                    self.record(steps, legacy);
                }
                ActionPlan::RepeatUntil {
                    steps,
                    max_iterations,
                    ..
                } => {
                    facts.max_iterations = Some(*max_iterations);
                    self.record(steps, legacy);
                }
            }
            self.steps.insert(step.id.clone(), facts);
        }
    }
}
