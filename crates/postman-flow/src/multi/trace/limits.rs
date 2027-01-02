use super::model::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum TraceInspection {
    /// Record export occurrences only.
    #[default]
    MetadataOnly,
    /// Additionally classify small, inspected outputs. No values or names.
    OutputTypes,
}

#[derive(Clone, Copy, Debug)]
pub struct TraceOptions {
    pub enabled: bool,
    pub inspection: TraceInspection,
    pub limits: TraceLimits,
}

impl Default for TraceOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            inspection: TraceInspection::default(),
            limits: TraceLimits::default(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TraceLimits {
    /// Includes the fixed summary reserve. Values below [`Self::MIN_BYTES`]
    /// retain only the summary and are rounded up to that minimum.
    pub max_bytes: usize,
    pub max_spans: usize,
    /// Number of levels including the root.
    pub max_depth: usize,
    pub max_events_per_span: usize,
    pub max_links_per_span: usize,
    /// Applied separately to each span, event and link.
    pub max_attributes: usize,
    /// Text attribute values. Schema keys, enum tags and operation names are fixed.
    pub max_string_bytes: usize,
    pub max_preview_bytes: usize,
    /// Cumulative charges for all updates, including repeated span snapshots.
    pub max_update_bytes: usize,
}

impl TraceLimits {
    /// Fixed charge for the trace ID, terminal evidence and omission counters.
    pub const MIN_BYTES: usize = HEADER;

    pub fn effective_max_bytes(&self) -> usize {
        self.max_bytes.max(Self::MIN_BYTES)
    }
}

impl Default for TraceLimits {
    fn default() -> Self {
        Self {
            max_bytes: 4 * 1024 * 1024,
            max_spans: 2_000,
            max_depth: 16,
            max_events_per_span: 64,
            max_links_per_span: 16,
            max_attributes: 16,
            max_string_bytes: 128,
            max_preview_bytes: 256,
            max_update_bytes: 16 * 1024 * 1024,
        }
    }
}

// Conservative per-record charges for the closed vocabulary, including Vec
// growth and compact JSON punctuation. No payload-sized heap strings. Reserve
// the entire header up front, so finalization never competes with detail.
const HEADER: usize = 768;
const SPAN: usize = 640;
const EVENT: usize = 160;
const ATTRIBUTE: usize = 96;
const LINK: usize = 128;

pub(super) enum Projection {
    NoChange,
    OmittedByBudget,
    Update(SpanId),
}

impl Projection {
    pub fn for_span(id: Option<SpanId>) -> Self {
        id.map_or(Self::OmittedByBudget, Self::Update)
    }
}

#[derive(PartialEq, Eq)]
enum EventPriority {
    Detail,
    PassedAssertion,
    Other,
    Failure,
}

pub(super) struct Recorder {
    pub trace: ExecutionTrace,
    pub limits: TraceLimits,
    // Parallel to spans and their events. Classify before attribute limits
    // can remove the outcome and keep this bookkeeping out of the trace.
    event_priorities: Vec<Vec<EventPriority>>,
}

impl Recorder {
    pub fn new(limits: TraceLimits) -> Self {
        Self {
            trace: ExecutionTrace {
                trace_id: TraceId::generate(),
                summary: TraceSummary::default(),
                spans: Vec::new(),
                retained_bytes: HEADER,
                update_bytes: 0,
            },
            limits,
            event_priorities: Vec::new(),
        }
    }

    fn reserve(&mut self, bytes: usize) -> bool {
        if bytes > self.limits.effective_max_bytes() - self.trace.retained_bytes {
            return false;
        }
        self.trace.retained_bytes += bytes;
        true
    }

    pub fn span(
        &mut self,
        depth: usize,
        parent: Option<SpanId>,
        name: &'static str,
    ) -> Option<SpanId> {
        let index = self.trace.spans.len();
        if depth >= self.limits.max_depth
            || index >= self.limits.max_spans
            || (depth > 0 && parent.is_none())
            || !self.reserve(SPAN)
        {
            self.trace.summary.omitted.spans += 1;
            return None;
        }
        let span_id = SpanId::for_index(index);
        self.trace.spans.push(TraceSpan {
            bytes: SPAN,
            span_id,
            parent_span_id: parent,
            name,
            start_offset_ms: (depth == 0).then_some(0),
            duration_ms: None,
            status: SpanStatus::Unset,
            skipped: false,
            loop_finish_reason: None,
            attributes: Vec::new(),
            events: Vec::new(),
            links: Vec::new(),
        });
        self.event_priorities.push(Vec::new());
        Some(span_id)
    }

    fn allow_attribute(&mut self, count: usize, attr: Attribute) -> bool {
        let text_len = match attr {
            Attribute::HttpMethod(s)
            | Attribute::DbSystemName(s)
            | Attribute::DbOperationName(s)
            | Attribute::SqlMode(s)
            | Attribute::AssertionProjection(s)
            | Attribute::AssertionPredicate(s)
            | Attribute::AssertionOutcome(s)
            | Attribute::AssertionExpectedType(s)
            | Attribute::AssertionActualType(s)
            | Attribute::SqlTransactionRequested(s)
            | Attribute::SqlTransactionOutcome(s)
            | Attribute::SqlTransactionScope(s)
            | Attribute::OutputPreview(s)
            | Attribute::DecisionRole(s)
            | Attribute::DecisionOperator(s)
            | Attribute::DecisionResult(s)
            | Attribute::BindingKind(s)
            | Attribute::BindingTarget(s)
            | Attribute::ErrorCategory(s) => s.len(),
            _ => 0,
        };
        if count >= self.limits.max_attributes
            || text_len > self.limits.max_string_bytes
            || !self.reserve(ATTRIBUTE)
        {
            self.trace.summary.omitted.attributes += 1;
            return false;
        }
        true
    }

    pub fn attribute(&mut self, id: Option<SpanId>, attr: Attribute) {
        if let Some(id) = id {
            let count = self.trace.spans[id.index()].attributes.len();
            if self.allow_attribute(count, attr) {
                let span = &mut self.trace.spans[id.index()];
                span.bytes += ATTRIBUTE;
                span.attributes.push(attr);
            }
        }
    }

    pub fn event(&mut self, id: Option<SpanId>, name: &'static str, attrs: &[Attribute]) -> bool {
        self.event_at(id, name, attrs, None)
    }

    pub fn event_at(
        &mut self,
        id: Option<SpanId>,
        name: &'static str,
        attrs: &[Attribute],
        offset_ms: Option<u64>,
    ) -> bool {
        let priority = match name {
            "flow.read" | "flow.decision" => EventPriority::Detail,
            "flow.failure" => EventPriority::Failure,
            "flow.sql.assertion" if attrs.contains(&Attribute::AssertionOutcome("failed")) => {
                EventPriority::Failure
            }
            "flow.sql.assertion" if attrs.contains(&Attribute::AssertionOutcome("passed")) => {
                EventPriority::PassedAssertion
            }
            _ => EventPriority::Other,
        };
        // Evict the latest event in the lowest priority class first.
        if let Some(id) = id {
            let span = &mut self.trace.spans[id.index()];
            if span.events.len() == self.limits.max_events_per_span
                && span.name == "flow.step.sql"
                && priority == EventPriority::Failure
            {
                let priorities = &mut self.event_priorities[id.index()];
                if let Some(index) = priorities
                    .iter()
                    .rposition(|p| *p == EventPriority::Detail)
                    .or_else(|| {
                        priorities
                            .iter()
                            .rposition(|p| *p == EventPriority::PassedAssertion)
                    })
                {
                    priorities.remove(index);
                    let removed = span.events.remove(index);
                    let charge = EVENT + ATTRIBUTE * removed.attributes.len();
                    span.bytes -= charge;
                    self.trace.retained_bytes -= charge;
                    self.trace.summary.omitted.events += 1;
                }
            }
        }
        let Some(id) = id.filter(|id| {
            self.trace.spans[id.index()].events.len() < self.limits.max_events_per_span
                && self.reserve(EVENT)
        }) else {
            self.trace.summary.omitted.events += 1;
            return false;
        };
        let mut attributes = Vec::new();
        for &attr in attrs {
            if self.allow_attribute(attributes.len(), attr) {
                attributes.push(attr);
            }
        }
        let complete = attributes.len() == attrs.len();
        let span = &mut self.trace.spans[id.index()];
        span.bytes += EVENT + ATTRIBUTE * attributes.len();
        span.events.push(SpanEvent {
            name,
            attributes,
            offset_ms,
        });
        self.event_priorities[id.index()].push(priority);
        complete
    }

    pub fn link(&mut self, id: Option<SpanId>, producer: SpanId) -> bool {
        if id.is_none_or(|id| {
            producer.index() >= id.index()
                || self.trace.spans[id.index()].links.len() >= self.limits.max_links_per_span
        }) {
            self.trace.summary.omitted.links += 1;
            return false;
        }
        self.dependency(id, Some(producer), &[])
    }

    // A loop or flow can consume its own descendants. Both endpoints must
    // already exist, but their order in the span vector is immaterial.
    pub fn dependency(
        &mut self,
        id: Option<SpanId>,
        producer: Option<SpanId>,
        attrs: &[Attribute],
    ) -> bool {
        let Some((id, producer)) = id.zip(producer).filter(|(a, b)| a != b) else {
            self.trace.summary.omitted.links += 1;
            return false;
        };
        let span = &self.trace.spans[id.index()];
        if span
            .links
            .iter()
            .any(|l| l.span_id == producer && l.attributes == attrs)
        {
            return false;
        }
        let charge = LINK + ATTRIBUTE * attrs.len();
        // Retain metadata atomically so truncated links cannot alias distinct fields.
        if span.links.len() >= self.limits.max_links_per_span
            || attrs.len() > self.limits.max_attributes
            || attrs.iter().any(|a| matches!(a, Attribute::BindingKind(s) | Attribute::BindingTarget(s) if s.len() > self.limits.max_string_bytes))
            || !self.reserve(charge)
        {
            self.trace.summary.omitted.links += 1;
            return false;
        }
        let span = &mut self.trace.spans[id.index()];
        span.bytes += charge;
        span.links.push(SpanLink {
            span_id: producer,
            attributes: attrs.to_vec(),
        });
        true
    }

    pub fn update(&mut self, change: Projection, terminal: bool) -> Option<TraceUpdate<'_>> {
        let mut span = match change {
            Projection::NoChange => return None,
            Projection::OmittedByBudget => None,
            Projection::Update(id) => Some(&self.trace.spans[id.index()]),
        };
        let remaining = self.limits.max_update_bytes - self.trace.update_bytes;
        // Keep one header for the terminal outcome, even when every detail
        // update has been suppressed.
        let available = if terminal {
            remaining
        } else {
            remaining.saturating_sub(HEADER)
        };
        let mut charge = HEADER + span.map_or(0, |s| s.bytes);
        if terminal && charge > available {
            span = None;
            charge = HEADER;
        }
        if charge > available || span.is_none() && !terminal {
            self.trace.summary.omitted.updates += 1;
            return None;
        }
        self.trace.update_bytes += charge;
        Some(TraceUpdate {
            trace_id: self.trace.trace_id,
            span,
            summary: &self.trace.summary,
        })
    }
}
