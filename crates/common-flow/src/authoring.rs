//! Opt-in, value-free facts from the compiler. Even a failed compilation can
//! provide names for repair, but never an executable plan.
use crate::expression::{Analysis, Reference};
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
    /// Final sensitivity of repeat bindings, including feedback from the body.
    pub carry: BTreeMap<String, bool>,
}

impl AuthoringInfo {
    pub fn clear(&mut self) {
        self.visible = None;
        self.inputs.clear();
        self.steps.clear();
    }

    pub(crate) fn record(&mut self, steps: &[Arc<StepPlan>], legacy: bool) {
        // Inspection also protects credential-like names in legacy flows. Keep
        // those facts out of the executable plan and solve even during repair.
        let mut graph = Propagation {
            legacy,
            ..Default::default()
        };
        let mut scope = Scope::default();
        for (name, sensitive) in &self.inputs {
            scope.inputs.insert(name, graph.node(*sensitive));
        }
        graph.walk(steps, &mut scope, None);
        graph.solve();
        for pending in graph.steps {
            let resolve = |(name, node): (&str, usize)| (name.to_owned(), graph.marked[node]);
            let step = pending.step;
            let mut facts = StepFacts {
                guarded: step.when.is_some(),
                sensitive: graph.marked[pending.node],
                writes: pending.writes.into_iter().map(resolve).collect(),
                carry: pending.carry.into_iter().map(resolve).collect(),
                ..StepFacts::default()
            };
            match &step.action {
                ActionPlan::Domain { reads, .. } => facts.reads.extend(reads.keys().cloned()),
                ActionPlan::ForEach { max_iterations, .. }
                | ActionPlan::RepeatUntil { max_iterations, .. } => {
                    facts.max_iterations = Some(*max_iterations);
                }
            }
            self.steps.insert(step.id.clone(), facts);
        }
    }
}

#[derive(Clone, Default)]
struct Scope<'a> {
    inputs: BTreeMap<&'a str, usize>,
    outputs: BTreeMap<(&'a str, &'a str), usize>,
}

struct Pending<'a> {
    step: &'a StepPlan,
    node: usize,
    writes: BTreeMap<&'a str, usize>,
    carry: BTreeMap<&'a str, usize>,
}

#[derive(Default)]
struct Propagation<'a> {
    legacy: bool,
    steps: Vec<Pending<'a>>,
    marked: Vec<bool>,
    edges: Vec<Vec<usize>>,
}

impl<'a> Propagation<'a> {
    fn node(&mut self, sensitive: bool) -> usize {
        let index = self.marked.len();
        self.marked.push(sensitive);
        self.edges.push(Vec::new());
        index
    }

    fn link(&mut self, source: Option<&usize>, target: usize) {
        if let Some(&source) = source {
            self.edges[source].push(target);
        } else {
            // A missing declaration during error recovery is not known safe.
            self.marked[target] = true;
        }
    }

    fn read(
        &mut self,
        scope: &Scope<'_>,
        target: usize,
        visit: impl FnOnce(&mut Analysis) -> Result<(), String>,
    ) {
        let mut analysis = Analysis {
            legacy: self.legacy,
            ..Default::default()
        };
        self.marked[target] |= visit(&mut analysis).is_err() || analysis.sensitive;
        for reference in &analysis.references {
            let source = match reference {
                Reference::Output(step, name) => scope.outputs.get(&(step, name)),
                Reference::Input(name) | Reference::Symbol(name) => {
                    if let Some(input) = scope.inputs.get(name.as_str()) {
                        Some(input)
                    } else if crate::is_builtin_variable(name) {
                        continue;
                    } else if matches!(reference, Reference::Symbol(_)) {
                        name.split_once('.').and_then(|key| scope.outputs.get(&key))
                    } else {
                        None
                    }
                }
            };
            self.link(source, target);
        }
    }

    fn walk(&mut self, steps: &'a [Arc<StepPlan>], scope: &mut Scope<'a>, parent: Option<usize>) {
        for step in steps {
            let node = self.node(step.sensitive);
            if let Some(parent) = parent {
                self.edges[parent].push(node);
            }
            if let Some(when) = &step.when {
                self.read(scope, node, |a| a.condition(when, 0));
            }
            let mut pending = Pending {
                step,
                node,
                writes: BTreeMap::new(),
                carry: BTreeMap::new(),
            };
            match &step.action {
                ActionPlan::Domain { reads, writes, .. } => {
                    for read in reads.values() {
                        self.read(scope, node, |a| a.value(read, 0));
                    }
                    for (name, write) in writes {
                        pending.writes.insert(
                            name,
                            self.node(write.sensitive || crate::sensitive_name(name)),
                        );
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
                    self.read(scope, node, |a| a.value(items, 0));
                    let mut child = scope.clone();
                    for name in std::iter::once(item_name).chain(index_name) {
                        let binding = self.node(crate::sensitive_name(name));
                        self.edges[node].push(binding);
                        child.inputs.insert(name, binding);
                    }
                    self.walk(steps, &mut child, Some(node));
                    for c in collect {
                        let output = self.node(
                            sensitivity.get(&c.name).copied().unwrap_or(true)
                                || crate::sensitive_name(&c.name),
                        );
                        self.link(child.outputs.get(&(&c.step_id, &c.output)), output);
                        pending.writes.insert(&c.name, output);
                    }
                }
                ActionPlan::RepeatUntil { steps, carry, .. } => {
                    let mut child = scope.clone();
                    for c in carry {
                        self.read(scope, node, |a| a.value(&c.initial, 0));
                        let binding = self.node(crate::sensitive_name(&c.name));
                        self.edges[node].push(binding);
                        child.inputs.insert(&c.name, binding);
                        pending.carry.insert(&c.name, binding);
                    }
                    self.walk(steps, &mut child, Some(node));
                    for c in carry {
                        self.link(
                            child.outputs.get(&(&c.step_id, &c.output)),
                            pending.carry[c.name.as_str()],
                        );
                    }
                }
            }
            for (&name, &output) in &pending.writes {
                self.edges[node].push(output);
                scope.outputs.insert((&step.id, name), output);
            }
            self.steps.push(pending);
        }
    }

    // Each node enters the worklist at most once, including nested carry cycles.
    fn solve(&mut self) {
        let mut work: Vec<_> = (0..self.marked.len()).filter(|&i| self.marked[i]).collect();
        while let Some(source) = work.pop() {
            for &target in &self.edges[source] {
                if !self.marked[target] {
                    self.marked[target] = true;
                    work.push(target);
                }
            }
        }
    }
}
