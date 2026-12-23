//! Filter only at the public boundary. Removing a declaration during name
//! resolution could reveal a shadowed binding or invent a missing reference.
use super::*;

struct Disclosure<'a>(&'a FlowMcpServer);

impl Disclosure<'_> {
    fn text(&self, text: &str) -> bool {
        !text.contains("://")
            && !text.chars().any(char::is_control)
            && !self
                .0
                .policy
                .as_ref()
                .is_some_and(|p| p.secrets.is_sensitive("", &Value::from(text)))
    }

    fn field(&self, field: &str) -> bool {
        if !self.text(field) {
            return false;
        }
        if self.0.policy.is_none() || !field.contains('\\') {
            return true;
        }
        // field_path::key escapes punctuation. Check the original spelling
        // as well, e.g. a profile path used as an object key.
        let mut chars = field.chars();
        let mut plain = String::with_capacity(field.len());
        while let Some(c) = chars.next() {
            plain.push(if c == '\\' {
                chars.next().unwrap_or(c)
            } else {
                c
            });
        }
        self.text(&plain)
    }

    fn site(&self, site: &Site) -> bool {
        self.field(&site.field)
            && site.step_id.as_deref().is_none_or(|v| self.text(v))
            && site.file.as_deref().is_none_or(|v| self.text(v))
            && site.source_field.as_deref().is_none_or(|v| self.field(v))
    }

    fn candidate(&self, candidate: &Candidate) -> bool {
        self.text(&candidate.name)
            && self.site(&candidate.origin)
            && !self
                .0
                .policy
                .as_ref()
                .is_some_and(|p| p.secrets.is_sensitive("", &candidate.reference))
    }

    fn optional(&self, text: &mut Option<String>) -> bool {
        text.take_if(|v| !self.text(v)).is_some()
    }
}

impl Report {
    pub(super) fn protect(&mut self, server: &FlowMcpServer) {
        let safe = Disclosure(server);
        let graph = &mut self.graph;
        let mut omitted = self.position.take_if(|site| !safe.site(site)).is_some();
        let mut keep = |candidate: &Candidate| {
            let public = safe.candidate(candidate);
            omitted |= !public;
            public
        };
        self.candidates.retain(&mut keep);
        for step in &mut graph.steps {
            step.outputs.retain(&mut keep);
        }
        graph.steps.retain_mut(|step| {
            omitted |= safe.optional(&mut step.api);
            omitted |= step
                .profile
                .take_if(|v| !crate::policy::disclose_profile(v, server.policy.as_deref()))
                .is_some();
            omitted |= safe.optional(&mut step.transaction);
            omitted |= safe.optional(&mut step.action);
            let public = safe.site(&step.origin)
                && step.enclosing_loops.iter().all(|v| safe.text(v))
                && [&step.guard, &step.until, &step.fail_when]
                    .into_iter()
                    .flatten()
                    .all(|s| safe.site(s));
            omitted |= !public;
            public
        });
        graph.dependencies.retain(|edge| {
            let public = safe.candidate(&edge.producer) && safe.site(&edge.consumer);
            omitted |= !public;
            public
        });
        graph.scope_fields.retain(|field| {
            let public = safe.field(field);
            omitted |= !public;
            public
        });
        if graph.scope_fields.is_empty() {
            graph.next_tool = None;
        }
        for d in &mut graph.diagnostics {
            let at = &mut d.location;
            omitted |= safe.optional(&mut at.file);
            omitted |= safe.optional(&mut at.step_id);
            omitted |= safe.optional(&mut at.api_id);
            if !safe.field(&at.field) {
                at.field = "$".into();
                omitted = true;
            }
            if !safe.text(&d.message) || !safe.text(&d.hint) {
                d.message = "Flow analysis failed".into();
                d.hint = "Check the source and host permissions.".into();
                omitted = true;
            }
        }
        graph.truncated |= omitted;
    }
}
