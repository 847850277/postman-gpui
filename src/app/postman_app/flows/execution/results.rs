//! Session-only inspection. IDs are row indices within a run, never unscoped DSL IDs.
use super::model::{loop_reason, Status};
use super::{
    DiagnosticTarget, ExecutionTrace, InspectionValue, Invocation, Lifecycle, LoopFinishReason,
    RunEvent, SpanId, TraceSpan,
};
use postman_flow::{
    kernel::LoopKind,
    multi::trace::{Attribute, SpanEvent, SpanStatus},
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

pub(in super::super) const MAX_ROWS: usize = 2000;
const MAX_VALUES: usize = 128;
const MAX_CHECKS: usize = 128;
const MAX_VALUE_BYTES: usize = 2 * 1024 * 1024;
const MAX_HTTP_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum HttpPart {
    Request,
    Response,
}
impl HttpPart {
    pub fn label(self) -> &'static str {
        match self {
            Self::Request => "Request",
            Self::Response => "Response",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) struct HttpTarget {
    pub run: u64,
    pub node: usize,
    pub part: HttpPart,
}

#[derive(Clone)]
struct Template {
    generic: bool,
    loop_kind: Option<LoopKind>,
    id: String,
    name: String,
    children: Vec<Arc<Template>>,
    checks: usize,
    exports: usize,
}
impl Template {
    fn from_summary(step: &postman_flow::multi::StepSummary) -> Arc<Self> {
        Arc::new(Self {
            generic: !matches!(step.request_kind.as_str(), "http" | "api"),
            loop_kind: match step.request_kind.as_str() {
                "for_each" => Some(LoopKind::ForEach),
                "repeat_until" => Some(LoopKind::RepeatUntil),
                _ => None,
            },
            id: step.id.clone(),
            name: step.name.chars().take(256).collect(),
            children: step.steps.iter().map(Self::from_summary).collect(),
            checks: step.checks,
            exports: step.exports.len(),
        })
    }
}
#[derive(Clone)]
pub(in super::super) struct NamedValue {
    pub name: String,
    pub value: InspectionValue,
}
#[derive(Clone)]
pub(in super::super) struct Check {
    pub success: bool,
    pub detail: String,
}
/// The trace's serialized attribute names are the display vocabulary, including
/// domain extensions unknown to this build. No local inspection is involved.
pub(in super::super) struct EventDetail {
    pub name: &'static str,
    pub offset: String,
    pub detail: String,
}

fn event_details(events: &[SpanEvent]) -> Arc<[EventDetail]> {
    events
        .iter()
        .map(|event| EventDetail {
            name: event.name,
            offset: event
                .offset_ms
                .map_or_else(String::new, |ms| format!("+{ms} ms")),
            detail: attributes(&event.attributes),
        })
        .collect()
}

pub(super) fn attributes(values: &[impl serde::Serialize]) -> String {
    values
        .iter()
        .filter_map(|attr| {
            let value = serde_json::to_value(attr).ok()?;
            let (key, value) = value.as_object()?.iter().next()?;
            Some(format!(
                "{key}={}",
                value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string())
            ))
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

#[derive(Clone)]
pub(in super::super) struct Node {
    pub generic: bool,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub owner: String,
    pub step: String,
    pub path: String,
    pub name: String,
    pub status: Status,
    pub detail: String,
    pub response: Option<(u16, u128)>,
    pub http: [Option<NamedValue>; 2],
    pub http_omitted: bool,
    pub checks: Vec<Check>,
    pub check_count: usize,
    pub expected_checks: usize,
    pub values: Vec<NamedValue>,
    pub value_count: usize,
    pub expected_values: usize,
    pub elapsed: Option<Duration>,
    pub wait: Duration,
    pub interval: Option<u64>,
    loop_kind: Option<LoopKind>,
    executed_confirmed: bool,
    wait_count_uncertain: bool,
    waits_expected: usize,
    waits_measured: usize,
    observed_iterations: usize,
    sql: Vec<Attribute>,
    pub limit: Option<usize>,
    pub executed: Option<usize>,
    pub reason: Option<LoopFinishReason>,
    pub iteration: Option<usize>,
    pub events: Arc<[EventDetail]>,
}
impl Status {
    pub(super) fn from_span(span: &TraceSpan) -> Self {
        match span.status {
            _ if span.skipped => Status::Skipped,
            SpanStatus::Ok => Status::Succeeded,
            SpanStatus::Error => Status::Failed,
            SpanStatus::Unset => Status::Running,
        }
    }
}

impl Node {
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(index) = self.iteration {
            parts.push(format!("Iteration {}", index + 1));
        }
        if let Some((status, elapsed)) = self.response {
            parts.push(format!("HTTP {status} · {elapsed} ms"));
            if !(200..300).contains(&status) && self.expected_checks == 0 {
                parts.push(
                    "No response checks configured; HTTP status does not fail this step".into(),
                );
            }
        }
        if !self.sql.is_empty() {
            parts.push(attributes(&self.sql));
        }
        if let Some(limit) = self.limit {
            parts.push(format!(
                "{} executed · Limit {limit}",
                self.executed.map_or("—".into(), |v| v.to_string())
            ));
        }
        if let Some(elapsed) = self.elapsed {
            parts.push(format!("Engine {} ms", elapsed.as_millis()));
        }
        if self.interval.is_some() || self.waits_expected > 0 {
            let wait = match self.waits_measured {
                0 => "unavailable".to_owned(),
                n if self.wait_count_uncertain || n < self.waits_expected => {
                    format!("(partial) {} ms", self.wait.as_millis())
                }
                _ => format!("{} ms", self.wait.as_millis()),
            };
            if let Some(interval) = self.interval {
                parts.push(format!("Interval {interval} ms"));
            }
            parts.push(format!("Engine wait {wait}"));
        }
        if let Some(reason) = self.reason.map(loop_reason).filter(|r| *r != self.detail) {
            parts.push(reason.into());
        }
        if !self.detail.is_empty() {
            parts.push(self.detail.clone());
        }
        parts.join(" · ")
    }
    fn apply(&mut self, span: &TraceSpan) {
        self.status = Status::from_span(span);
        self.elapsed = span.duration_ms.map(Duration::from_millis);
        self.sql.clear();
        let mut code = None;
        let mut elapsed = None;
        for attr in &span.attributes {
            match attr {
                Attribute::LoopLimit(limit) => {
                    self.limit = Some(*limit);
                    self.executed.get_or_insert(0);
                }
                Attribute::Executed(n) => {
                    self.executed = Some(*n);
                    self.executed_confirmed = true;
                }
                Attribute::DbSystemName(_)
                | Attribute::DbOperationName(_)
                | Attribute::SqlMode(_)
                | Attribute::SqlDryRun(_)
                | Attribute::SqlParameterCount(_)
                | Attribute::SqlRowCount(_)
                | Attribute::SqlColumnCount(_)
                | Attribute::SqlAffectedRows(_) => self.sql.push(*attr),
                Attribute::HttpStatus(status) => code = Some(*status),
                Attribute::HttpElapsedMs(ms) => elapsed = Some(u128::from(*ms)),
                _ => {}
            }
        }
        if let Some(response) = code.zip(elapsed) {
            self.response = Some(response);
        }
        self.reason = span.loop_finish_reason.or(self.reason);
        self.infer_loop_failure();
        if span.skipped {
            self.detail = "Run condition was false; step not executed.".into();
        } else if let Some(reason) = self.reason {
            // Keep any local diagnostic code alongside the structured failure.
            if self.detail.is_empty() {
                self.detail = loop_reason(reason).into();
            }
        } else if self.status == Status::Failed && self.detail.is_empty() {
            self.detail = "Step failed. Inspect Error for details.".into();
        }

        // Updates replace an invocation snapshot. Recompute waits instead of
        // adding the same observation again when the final trace arrives.
        self.wait = Duration::ZERO;
        self.waits_measured = 0;
        for event in &span.events {
            match event.name {
                "flow.loop.wait" => {
                    for attr in &event.attributes {
                        match attr {
                            Attribute::IntervalMs(ms) => self.interval = Some(*ms),
                            Attribute::WaitMs(ms) => {
                                self.waits_measured += 1;
                                self.wait = self.wait.saturating_add(Duration::from_millis(*ms));
                            }
                            _ => {}
                        }
                    }
                }
                "flow.http.check" => {
                    if let [Attribute::CheckIndex(index), Attribute::CheckSuccess(success)] =
                        event.attributes.as_slice()
                    {
                        self.check_count = self.check_count.max(index.saturating_add(1));
                        if let Some(check) = self.checks.get_mut(*index) {
                            check.success = *success;
                        } else if *index == self.checks.len() && *index < MAX_CHECKS {
                            self.checks.push(Check {
                                success: *success,
                                detail: String::new(),
                            });
                        }
                    }
                }
                _ => {}
            }
        }
        self.events = event_details(&span.events);
    }
    fn infer_loop_failure(&mut self) {
        if self.loop_kind.is_some() && self.status == Status::Failed {
            self.reason.get_or_insert(LoopFinishReason::StepFailed);
        }
    }
    fn infer_trace_waits(&mut self, detail_lost: bool) {
        // Without a reported total, retained iterations are only a lower bound
        // when the trace may also have lost iteration spans.
        self.wait_count_uncertain = detail_lost && !self.executed_confirmed;
        // An interrupted repeat may have waited after its last iteration.
        // Omissions are counted across the trace, so assume that wait may
        // be missing only when we lost detail and the ending permits it.
        let executed = self.executed.unwrap_or_default();
        let terminal_wait_possible = detail_lost
            && matches!(
                self.reason,
                None | Some(
                    LoopFinishReason::Timeout
                        | LoopFinishReason::StepFailed
                        | LoopFinishReason::Cancelled
                )
            );
        let expected = if terminal_wait_possible {
            executed
        } else {
            executed.saturating_sub(1)
        };
        // Even a retained wait event may have lost its duration attribute.
        self.waits_expected = expected.max(
            self.events
                .iter()
                .filter(|e| e.name == "flow.loop.wait")
                .count(),
        );
    }
}
#[derive(Clone, Default)]
pub(in super::super) struct Results {
    pub nodes: Vec<Arc<Node>>,
    pub roots: Vec<usize>,
    pub total_rows: usize,
    pub outputs: Vec<NamedValue>,
    pub output_count: usize,
    pub complete: bool,
    value_bytes: usize,
    http_bytes: usize,
    outputs_copy: Option<String>,
    // Sorted exactly like CompiledFlow::steps. Display order stays authored.
    templates: Arc<[Arc<Template>]>,
    // Only authored labels need to outlive a credential snapshot. Structural
    // IDs remain intact for lookup and navigation.
    private_labels: Arc<HashSet<String>>,
    root_span: Option<SpanId>,
    rows: HashMap<SpanId, Option<usize>>,
    pub events: Arc<[EventDetail]>,
    pub omitted: bool,
    pub failure_count: Option<usize>,
}

impl Results {
    pub fn label_is_private(&self, label: &str) -> bool {
        self.private_labels.contains(label)
    }
    fn display_label<'a>(&self, label: &'a str) -> &'a str {
        if self.label_is_private(label) {
            "[REDACTED]"
        } else {
            label
        }
    }
    pub fn from_summary(summary: &postman_flow::multi::FlowSummary) -> Self {
        fn collect(step: &Arc<Template>, templates: &mut Vec<Arc<Template>>) {
            templates.push(step.clone());
            for child in &step.children {
                collect(child, templates);
            }
        }
        let mut result = Self::default();
        let mut templates = Vec::new();
        for step in &summary.steps {
            let template = Template::from_summary(step);
            collect(&template, &mut templates);
            result.insert(None, template, None);
        }
        templates.sort_by(|a, b| a.id.cmp(&b.id));
        result.templates = templates.into();
        result
    }
    pub fn outputs(&mut self, values: Vec<NamedValue>, count: usize) {
        self.output_count = count;
        self.outputs = values;
    }
    pub(super) fn diagnostic(
        &mut self,
        target: &DiagnosticTarget,
        code: &str,
        value: InspectionValue,
    ) -> Option<usize> {
        let active = match target {
            DiagnosticTarget::Step(at, span) => {
                let row = self.invocation(at);
                self.snapshot(row, span.as_deref());
                row
            }
            DiagnosticTarget::Run => self.insert(
                None,
                Arc::new(Template {
                    generic: true,
                    loop_kind: None,
                    id: "Run diagnostics".into(),
                    name: "Run diagnostics".into(),
                    children: Vec::new(),
                    checks: 0,
                    exports: 1,
                }),
                None,
            ),
        };
        if let Some(n) = self.node(active) {
            n.detail = code.into();
            n.status = Status::Failed;
            n.infer_loop_failure();
        }
        self.retain_value(active, "Error".into(), value);
        active
    }
    fn retain_value(&mut self, active: Option<usize>, name: String, value: InspectionValue) {
        let bytes = value.retained_byte_len();
        let retain = self.value_bytes.saturating_add(bytes) <= MAX_VALUE_BYTES;
        if let Some(n) = self.node(active) {
            n.value_count += 1;
            if retain && n.values.len() < MAX_VALUES {
                n.values.push(NamedValue { name, value });
                self.value_bytes += bytes;
            }
        }
    }
    fn insert(
        &mut self,
        parent: Option<usize>,
        template: Arc<Template>,
        iteration: Option<usize>,
    ) -> Option<usize> {
        self.total_rows = self.total_rows.saturating_add(1);
        if self.nodes.len() >= MAX_ROWS {
            return None;
        }
        let id = self.nodes.len();
        let owner = parent.map_or_else(|| template.id.clone(), |p| self.nodes[p].owner.clone());
        self.nodes.push(Arc::new(Node {
            generic: template.generic,
            parent,
            owner,
            path: format!(
                "{}{}",
                parent.map_or(String::new(), |p| format!("{} / ", self.nodes[p].path)),
                iteration.map_or_else(
                    || self.display_label(&template.id).to_owned(),
                    |i| format!("Iteration {}", i + 1)
                )
            ),
            step: template.id.clone(),
            name: iteration.map_or_else(
                || {
                    if template.name.is_empty() {
                        self.display_label(&template.id).to_owned()
                    } else {
                        self.display_label(&template.name).to_owned()
                    }
                },
                |i| format!("Iteration {}", i + 1),
            ),
            children: Vec::new(),
            status: Status::NotExecuted,
            detail: String::new(),
            response: None,
            http: [None, None],
            http_omitted: false,
            checks: Vec::new(),
            check_count: 0,
            expected_checks: if iteration.is_none() {
                template.checks
            } else {
                0
            },
            values: Vec::new(),
            value_count: 0,
            expected_values: if iteration.is_none() {
                template.exports
            } else {
                0
            },
            elapsed: None,
            wait: Duration::ZERO,
            interval: None,
            loop_kind: template.loop_kind.filter(|_| iteration.is_none()),
            executed_confirmed: false,
            wait_count_uncertain: false,
            waits_expected: 0,
            waits_measured: 0,
            observed_iterations: 0,
            sql: Vec::new(),
            limit: None,
            executed: None,
            reason: None,
            iteration,
            events: Arc::default(),
        }));
        if let Some(parent) = parent {
            Arc::make_mut(&mut self.nodes[parent]).children.push(id);
        } else {
            self.roots.push(id);
        }
        Some(id)
    }
    pub(super) fn step_id(&self, span: &TraceSpan) -> Option<&str> {
        span.attributes.iter().find_map(|a| match a {
            Attribute::StepId(index) => self.templates.get(*index).map(|t| t.id.as_str()),
            _ => None,
        })
    }

    fn child(&self, parent: Option<usize>, step: &str) -> Option<usize> {
        let siblings = parent.map_or(&self.roots, |id| &self.nodes[id].children);
        siblings
            .iter()
            .copied()
            .find(|&id| self.nodes[id].step == step)
    }

    // Lookup is side-effect free. Only iteration lifecycle or final trace
    // projection can create an iteration and its authored children.
    fn invocation(&self, at: &Invocation) -> Option<usize> {
        if let Some(id) = at
            .span_id
            .and_then(|id| self.rows.get(&id).copied().flatten())
        {
            return Some(id);
        }
        let mut parent = None;
        for frame in &at.path {
            let owner = self.child(parent, &frame.step_id)?;
            let children = &self.nodes[owner].children;
            let index = children
                .binary_search_by_key(&Some(frame.index), |&id| self.nodes[id].iteration)
                .ok()?;
            parent = Some(children[index]);
        }
        self.child(parent, &at.step_id)
    }

    fn snapshot(&mut self, row: Option<usize>, span: Option<&TraceSpan>) {
        if let Some(span) = span {
            self.rows.insert(span.span_id, row);
            if let Some(n) = self.node(row) {
                n.apply(span);
            }
        } else {
            self.omitted = true;
        }
    }

    fn iteration(&mut self, owner: usize, index: usize) -> Option<usize> {
        let children = &self.nodes[owner].children;
        let position =
            match children.binary_search_by_key(&Some(index), |&id| self.nodes[id].iteration) {
                Ok(position) => return Some(children[position]),
                Err(position) => position,
            };
        let step = &self.nodes[owner].step;
        let template = self.templates.binary_search_by(|t| t.id.cmp(step)).ok()?;
        let template = self.templates[template].clone();
        let node = Arc::make_mut(&mut self.nodes[owner]);
        // A capped iteration can be seen at start, finish and final projection.
        if index < node.observed_iterations {
            return None;
        }
        node.observed_iterations = index + 1;
        node.executed = Some(node.executed.unwrap_or_default().max(index + 1));
        if node.status == Status::Waiting {
            node.status = Status::Running;
        }
        let id = self.insert(Some(owner), template.clone(), Some(index));
        if let Some(id) = id {
            // The final trace may fill a gap left by a suppressed update.
            Arc::make_mut(&mut self.nodes[owner]).children[position..].rotate_right(1);
            for child in &template.children {
                self.insert(Some(id), child.clone(), None);
            }
        } else {
            self.total_rows = self.total_rows.saturating_add(template.children.len());
        }
        id
    }

    fn locate(&mut self, span: &TraceSpan) -> Option<usize> {
        if let Some(&row) = self.rows.get(&span.span_id) {
            return row;
        }
        let parent = span.parent_span_id?;
        let row = if span.name == "flow.iteration" {
            let index = span.attributes.iter().find_map(|a| match a {
                Attribute::Iteration(index) => Some(*index),
                _ => None,
            })?;
            let owner = self.rows.get(&parent).copied().flatten()?;
            self.iteration(owner, index)
        } else {
            let step = self.step_id(span)?;
            let parent = if Some(parent) == self.root_span {
                None
            } else {
                Some(self.rows.get(&parent).copied().flatten()?)
            };
            self.child(parent, step)
        };
        self.rows.insert(span.span_id, row);
        row
    }

    pub(super) fn span(&mut self, span: &TraceSpan) -> Option<usize> {
        if span.parent_span_id.is_none() {
            self.root_span = Some(span.span_id);
            self.events = event_details(&span.events);
            return None;
        }
        let row = self.locate(span)?;
        Arc::make_mut(&mut self.nodes[row]).apply(span);
        Some(row)
    }

    pub(super) fn project(&mut self, trace: &ExecutionTrace) {
        for span in &trace.spans {
            self.span(span);
        }
        let lost = trace.summary.omitted;
        let detail_lost =
            lost.spans > 0 || lost.events > 0 || lost.attributes > 0 || lost.observations > 0;
        self.omitted |= detail_lost;
        for node in &mut self.nodes {
            // A live LoopWaiting count is authoritative. Otherwise wait until
            // all iteration spans have contributed to the executed count.
            if node.loop_kind == Some(LoopKind::RepeatUntil) && node.waits_expected == 0 {
                Arc::make_mut(node).infer_trace_waits(detail_lost);
            }
        }
        self.failure_count = Some(trace.summary.failure_count);
        // Every non-root span is a row. Preallocated not-executed siblings
        // can make the visible tree larger than that lower bound.
        self.total_rows = self.total_rows.max(
            trace
                .spans
                .len()
                .saturating_sub(1)
                .saturating_add(lost.spans),
        );
    }
    fn node(&mut self, id: Option<usize>) -> Option<&mut Node> {
        id.map(|id| Arc::make_mut(&mut self.nodes[id]))
    }
    pub(super) fn http_target(
        &self,
        event: &RunEvent,
        run: u64,
        node: Option<usize>,
    ) -> Option<HttpTarget> {
        let part = match event {
            RunEvent::Request(_) => HttpPart::Request,
            RunEvent::Response { .. } => HttpPart::Response,
            _ => return None,
        };
        let node = node?;
        self.nodes[node].http[part as usize].as_ref()?;
        Some(HttpTarget { run, node, part })
    }
    fn retain_http(&mut self, active: Option<usize>, part: HttpPart, value: &InspectionValue) {
        let retain = self.http_bytes.saturating_add(value.retained_byte_len()) <= MAX_HTTP_BYTES;
        if let Some(n) = self.node(active) {
            if retain {
                n.http[part as usize] = Some(NamedValue {
                    name: part.label().into(),
                    value: value.clone(),
                });
                self.http_bytes += value.retained_byte_len();
            } else {
                n.http_omitted = true;
            }
        }
    }
    pub(super) fn event(
        &mut self,
        event: &RunEvent,
        invocation: Option<&Invocation>,
    ) -> Option<usize> {
        let active = invocation.and_then(|at| self.invocation(at));
        match event {
            RunEvent::Started { root, .. } => self.root_span = *root,
            RunEvent::Lifecycle(state, span) => {
                let owner = active?;
                let row = match *state {
                    Lifecycle::Iteration(index, Status::Running) => self.iteration(owner, index),
                    Lifecycle::Iteration(index, _) => {
                        let children = &self.nodes[owner].children;
                        children
                            .binary_search_by_key(&Some(index), |&id| self.nodes[id].iteration)
                            .ok()
                            .map(|pos| children[pos])
                    }
                    _ => Some(owner),
                };
                self.snapshot(row, span.as_deref());
                let n = self.node(row)?;
                match *state {
                    Lifecycle::Step(status) | Lifecycle::Iteration(_, status) if span.is_none() => {
                        n.status = status;
                        n.infer_loop_failure();
                    }
                    Lifecycle::LoopStarted(limit) => {
                        n.limit = Some(limit);
                        n.executed.get_or_insert(0);
                    }
                    Lifecycle::LoopFinished(count, reason) => {
                        n.executed = Some(count);
                        n.executed_confirmed = true;
                        n.reason = Some(reason);
                    }
                    _ => {}
                }
                return row;
            }
            RunEvent::Request(inspection) => {
                self.retain_http(active, HttpPart::Request, inspection)
            }
            RunEvent::Response {
                metadata,
                inspection,
            } => {
                if let Some(n) = self.node(active) {
                    n.response = *metadata;
                }
                self.retain_http(active, HttpPart::Response, inspection);
            }
            RunEvent::Check { success, detail } => {
                if let Some(n) = self.node(active) {
                    n.check_count += 1;
                    if n.checks.len() < MAX_CHECKS {
                        n.checks.push(Check {
                            success: *success,
                            detail: detail.clone(),
                        });
                    }
                }
            }
            RunEvent::OutputExported { name, value } => {
                self.retain_value(active, name.clone(), value.clone())
            }
            RunEvent::LoopWaiting { interval_ms, .. } => {
                if let Some(n) = self.node(active) {
                    n.interval = Some(*interval_ms);
                    n.waits_expected += 1;
                    n.status = Status::Waiting;
                }
            }
        }
        active
    }
    pub(super) fn reclassify(&mut self, filter: &super::CredentialFilter) {
        let inspector = &filter.stream;
        let private_label = |text: &str| {
            let raw = text.into();
            filter.desktop.is_sensitive("", &raw) || inspector.is_sensitive("", &raw)
        };
        let labels = Arc::make_mut(&mut self.private_labels);
        for template in self.templates.iter() {
            for label in [&template.id, &template.name] {
                if !labels.contains(label) && private_label(label) {
                    labels.insert(label.clone());
                }
            }
        }
        let mask = |text: &mut String| {
            if inspector.is_sensitive("", &text.as_str().into()) {
                *text = "[REDACTED]".into();
            }
        };
        let recheck = |entry: &mut NamedValue, bytes: &mut usize, limit: usize| {
            if private_label(&entry.name) {
                entry.name = "[REDACTED]".into();
            }
            entry.value = inspector.redact_inspection(&entry.value);
            // A short credential can grow when replaced by a marker.
            let next = bytes.saturating_add(entry.value.retained_byte_len());
            if next > limit {
                return false;
            }
            *bytes = next;
            true
        };
        self.http_bytes = 0;
        self.value_bytes = 0;
        for node in &mut self.nodes {
            let hide_name = labels.contains(&node.name);
            let hide_path = !labels.is_empty() && private_label(&node.path);
            if node.values.is_empty()
                && node.http.iter().all(Option::is_none)
                && node.checks.is_empty()
                && node.response.is_none()
                && node.sql.is_empty()
                && !hide_name
                && !hide_path
            {
                continue;
            }
            let node = Arc::make_mut(node);
            if hide_name {
                node.name = "[REDACTED]".into();
            }
            if hide_path {
                node.path = "[REDACTED]".into();
            }
            let public = |n: u64| !inspector.is_sensitive("", &n.into());
            node.response = node.response.filter(|&(status, ms)| {
                public(u64::from(status)) && u64::try_from(ms).is_ok_and(public)
            });
            node.sql.retain(|attr| match *attr {
                Attribute::SqlParameterCount(n)
                | Attribute::SqlRowCount(n)
                | Attribute::SqlColumnCount(n)
                | Attribute::SqlAffectedRows(n) => public(n),
                _ => true,
            });
            for part in &mut node.http {
                if part
                    .take_if(|v| !recheck(v, &mut self.http_bytes, MAX_HTTP_BYTES))
                    .is_some()
                {
                    node.http_omitted = true;
                }
            }
            node.values
                .retain_mut(|v| recheck(v, &mut self.value_bytes, MAX_VALUE_BYTES));
            for check in &mut node.checks {
                mask(&mut check.detail);
            }
            mask(&mut node.detail);
        }
        let mut output_bytes = 0;
        self.outputs
            .retain_mut(|v| recheck(v, &mut output_bytes, MAX_VALUE_BYTES));
    }

    pub fn finish(&mut self, status: Status) {
        for node in &mut self.nodes {
            if node.status.active() {
                let n = Arc::make_mut(node);
                n.status = if status == Status::Cancelled {
                    Status::Cancelled
                } else {
                    Status::Failed
                };
                if status == Status::Cancelled {
                    n.detail = "Cancelled; partial evidence retained.".into();
                }
            }
        }
        self.complete = status.completed();
        if !status.completed() {
            self.outputs.clear();
            self.output_count = 0;
        }
        self.outputs_copy = self.build_outputs_json();
    }
    pub fn can_copy_outputs(&self) -> bool {
        self.outputs_copy.is_some()
    }
    pub fn outputs_json(&self) -> Option<String> {
        self.outputs_copy.clone()
    }
    fn build_outputs_json(&self) -> Option<String> {
        if !self.complete || self.outputs.len() != self.output_count {
            return None;
        }
        let values = self
            .outputs
            .iter()
            .map(|v| Some((v.name.clone(), v.value.value()?.clone())))
            .collect::<Option<serde_json::Map<_, _>>>()?;
        // Redacted labels can collide. A copy must not silently drop entries.
        if values.len() != self.output_count {
            return None;
        }
        serde_json::to_string_pretty(&values).ok()
    }
}
