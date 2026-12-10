use crate::*;
use std::{collections::BTreeMap, sync::Arc};

/// Owned compiled snapshot. No public fields, constructor, Default or Deserialize.
/// The only entry point is `compile_flow`; execution accepts this type exclusively.
/// ```compile_fail
/// use common_flow::FlowPlan;
/// let plan = FlowPlan { name: "bypass".into(), inputs: vec![], steps: vec![], outputs: vec![] };
/// ```
#[derive(Clone)]
pub struct FlowPlan {
    pub(crate) legacy: bool,
    pub(crate) classifications: bool,
    pub(crate) name: String,
    pub(crate) inputs: Vec<FlowInputSpec>,
    pub(crate) steps: Vec<Arc<StepPlan>>,
    pub(crate) outputs: Vec<(FlowOutputSpec, bool)>,
    pub(crate) finally: Option<CleanupPlan>,
}
impl FlowPlan {
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn inputs(&self) -> &[FlowInputSpec] {
        &self.inputs
    }
    pub fn step_count(&self) -> usize {
        self.steps.len()
    }
    pub fn outputs(&self) -> impl Iterator<Item = &FlowOutputSpec> {
        self.outputs.iter().map(|(o, _)| o)
    }
    pub fn output_is_sensitive(&self, name: &str) -> Option<bool> {
        self.outputs
            .iter()
            .find(|(o, _)| o.name == name)
            .map(|(_, s)| *s)
    }
}
#[derive(Clone)]
pub(crate) struct StepPlan {
    pub precondition: Option<Precondition>,
    pub known_issue: Option<KnownIssue>,
    pub id: String,
    pub when: Option<ConditionExpr>,
    pub sensitive: bool,
    pub action: ActionPlan,
    pub finally: Option<CleanupPlan>,
}
#[derive(Clone)]
pub(crate) struct CleanupPlan {
    pub steps: Vec<Arc<StepPlan>>,
    pub timeout_ms: u64,
    pub max_steps: usize,
}
#[derive(Clone)]
pub(crate) enum ActionPlan {
    Assert(ConditionExpr),
    Group {
        inputs: Option<Vec<TypedBinding>>,
        inner_finally: Option<CleanupPlan>,
        output_types: BTreeMap<String, ValueType>,
        steps: Vec<Arc<StepPlan>>,
        outputs: Vec<(FlowOutputSpec, bool)>,
    },
    Domain {
        reads: Reads,
        writes: Writes,
        executor: Arc<dyn StepExecutor>,
    },
    ForEach {
        items: JsonTemplate,
        item_name: String,
        index_name: Option<String>,
        max_iterations: usize,
        on_error: LoopErrorPolicy,
        steps: Vec<Arc<StepPlan>>,
        collect: Vec<LoopCollection>,
        sensitivity: BTreeMap<String, bool>,
    },
    RepeatUntil {
        max_iterations: usize,
        interval_ms: u64,
        timeout_ms: u64,
        until: ConditionExpr,
        fail_when: Option<ConditionExpr>,
        carry: Vec<LoopCarry>,
        steps: Vec<Arc<StepPlan>>,
    },
}
