//! Flow-owned declaration drafts and run overrides; only definition edits reach the document.
#[cfg(test)]
mod tests;
mod value;
mod view;
use super::document::InputDraft;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, ScrollHandle,
    Subscription, Window,
};
use postman_flow::validate_definition_name;
/// Prepared runtime values are never included in debug logs.
#[derive(Default)]
pub(super) struct PreparedInputs(pub(super) std::collections::BTreeMap<String, Value>);
impl PreparedInputs {
    pub(super) fn get(&self, name: &str) -> Option<&Value> {
        self.0.get(name)
    }
}
impl std::fmt::Debug for PreparedInputs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedInputs")
            .field("count", &self.0.len())
            .finish_non_exhaustive()
    }
}
use serde_json::Value;
use std::{borrow::Cow, collections::HashMap};
use value::ValueEditor;

pub(super) enum InputsEvent {
    Definitions {
        values: Vec<InputDraft>,
        invalid: bool,
    },
    Back,
}
impl EventEmitter<InputsEvent> for InputsInspector {}

struct Row {
    id: u64,
    name: Entity<InputState>,
    default: Entity<ValueEditor>,
    runtime: Entity<ValueEditor>,
    has_default: bool,
    sensitive: bool,
    overridden: bool,
    applied: Option<InputDraft>,
    error: Option<String>,
    anchor: gpui_kit::ScrollAnchor,
    _subscriptions: Vec<Subscription>,
}
impl Row {
    fn declaration_sensitive(&self, cx: &App) -> bool {
        self.sensitive
            || postman_flow::kernel::sensitive_name(&self.name.read(cx).value())
            || self
                .applied
                .as_ref()
                .is_some_and(super::document::input_sensitive)
    }

    fn sync_runtime_sensitivity(&self, cx: &mut App) {
        self.runtime.update(cx, |editor, cx| {
            let sensitive = self.declaration_sensitive(cx)
                || editor
                    .parsed
                    .as_ref()
                    .is_ok_and(super::document::value_sensitive);
            editor.sensitive(sensitive, cx);
        });
    }
}

pub(super) struct InputsInspector {
    rows: Vec<Row>,
    next_id: u64,
    definitions: bool,
    scroll: [ScrollHandle; 2],
    add_focus: FocusHandle,
    tab_focus: [FocusHandle; 2],
    environment: Entity<crate::app::environments::Environments>,
    _environment: Subscription,
}
impl Focusable for InputsInspector {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.tab_focus[usize::from(self.definitions)].clone()
    }
}
impl InputsInspector {
    pub(super) fn new(
        document: &super::document::Snapshot,
        environment: Entity<crate::app::environments::Environments>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.observe(&environment, |_, _, cx| cx.notify());
        let mut this = Self {
            rows: Vec::new(),
            next_id: 0,
            definitions: false,
            scroll: std::array::from_fn(|_| ScrollHandle::new()),
            add_focus: cx.focus_handle().tab_stop(true),
            tab_focus: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            environment,
            _environment: subscription,
        };
        for value in &document.flow().inputs {
            let row = this.row(Some(value.clone()), window, cx);
            this.rows.push(row);
        }
        this
    }
    fn row(
        &mut self,
        applied: Option<InputDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Row {
        let id = self.next_id;
        self.next_id += 1;
        let name = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Input name");
            input.set_value(
                applied.as_ref().map(|v| v.name.clone()).unwrap_or_default(),
                window,
                cx,
            );
            input
        });
        let default = cx.new(|cx| {
            ValueEditor::new(
                format!("flow-input-default-{id}"),
                applied
                    .as_ref()
                    .and_then(|v| v.default.clone())
                    .unwrap_or(Value::String(String::new())),
                window,
                cx,
            )
        });
        let runtime = cx.new(|cx| {
            ValueEditor::new(
                format!("flow-input-runtime-{id}"),
                Value::String(String::new()),
                window,
                cx,
            )
        });
        let sensitive = applied
            .as_ref()
            .is_some_and(super::document::input_sensitive);
        for editor in [&default, &runtime] {
            editor.update(cx, |v, cx| v.sensitive(sensitive, cx));
        }
        let subscriptions = vec![
            cx.subscribe(&name, move |this, _, event, cx| {
                if matches!(event, InputEvent::Change) && this.rows.iter().any(|r| r.id == id) {
                    this.apply(cx);
                }
            }),
            cx.subscribe(&default, move |this, _, _: &value::Changed, cx| {
                if this.rows.iter().any(|r| r.id == id && r.has_default) {
                    this.apply(cx);
                }
            }),
            cx.subscribe(&runtime, move |this, _, _: &value::Changed, cx| {
                if let Some(row) = this.rows.iter().find(|row| row.id == id) {
                    row.sync_runtime_sensitivity(cx);
                    cx.notify();
                }
            }),
        ];
        Row {
            id,
            name,
            has_default: applied.as_ref().is_some_and(|v| v.default.is_some()),
            default,
            runtime,
            sensitive,
            overridden: false,
            applied,
            error: None,
            anchor: gpui_kit::ScrollAnchor::for_handle(self.scroll[1].clone()),
            _subscriptions: subscriptions,
        }
    }
    fn apply(&mut self, cx: &mut Context<Self>) {
        let candidates = self
            .rows
            .iter()
            .map(|r| {
                let name = r.name.read(cx).value().to_string();
                validate_definition_name(&name).map_err(str::to_owned)?;
                let default = if r.has_default {
                    Some(r.default.read(cx).parsed.clone().map_err(str::to_owned)?)
                } else {
                    None
                };
                let mut spec = InputDraft {
                    name,
                    default,
                    sensitive: r.sensitive,
                };
                spec.sensitive = super::document::input_sensitive(&spec);
                Ok(spec)
            })
            .collect();
        let previous: Vec<_> = self.rows.iter().map(|r| r.applied.clone()).collect();
        for (row, result) in self.rows.iter_mut().zip(reconcile(candidates, &previous)) {
            row.error = result.as_ref().err().cloned();
            if let Ok(value) = result {
                row.applied = Some(value);
            }
            row.default.update(cx, |v, cx| {
                // A blank or duplicate name can prevent this draft from being applied.
                let sensitive = row.declaration_sensitive(cx)
                    || v.parsed
                        .as_ref()
                        .is_ok_and(super::document::value_sensitive);
                v.sensitive(sensitive, cx);
            });
            row.sync_runtime_sensitivity(cx);
        }
        cx.emit(InputsEvent::Definitions {
            values: self.rows.iter().filter_map(|r| r.applied.clone()).collect(),
            invalid: self.rows.iter().any(|r| r.error.is_some()),
        });
        cx.notify();
    }
    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.conceal(cx);
        self.definitions = true;
        let row = self.row(None, window, cx);
        row.name.focus_handle(cx).focus(window, cx);
        row.anchor.scroll_to(window, cx);
        self.rows.push(row);
        self.apply(cx);
    }
    fn remove(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.rows.iter().position(|r| r.id == id) else {
            return;
        };
        self.rows.remove(ix);
        self.rows
            .get(ix)
            .or_else(|| self.rows.last())
            .map(|r| r.name.focus_handle(cx))
            .unwrap_or_else(|| self.add_focus.clone())
            .focus(window, cx);
        self.apply(cx);
    }
    pub(super) fn conceal(&self, cx: &mut Context<Self>) {
        for row in &self.rows {
            for editor in [&row.default, &row.runtime] {
                editor.update(cx, |v, cx| v.conceal(cx));
            }
        }
    }
    fn set_definitions(&mut self, definitions: bool, cx: &mut Context<Self>) {
        self.conceal(cx);
        self.definitions = definitions;
        cx.notify();
    }
    fn inherited<'a>(
        &'a self,
        row: &'a Row,
        cx: &'a App,
    ) -> (Option<Cow<'a, Value>>, &'static str) {
        let Some(spec) = row.applied.as_ref() else {
            return (None, "Incomplete definition");
        };
        if spec.name == "base_url" {
            if let Some(base) = self.environment.read(cx).active_base() {
                return (
                    Some(Cow::Owned(Value::String(base.to_owned()))),
                    "Environment",
                );
            }
        }
        (
            spec.default.as_ref().map(Cow::Borrowed),
            if spec.default.is_some() {
                "Default"
            } else {
                "Required / missing"
            },
        )
    }
    fn override_value(
        &mut self,
        id: u64,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.rows.iter().find(|r| r.id == id) else {
            return;
        };
        if enabled {
            let value = self
                .inherited(row, cx)
                .0
                .map(Cow::into_owned)
                .unwrap_or(Value::String(String::new()));
            row.runtime
                .update(cx, |v, cx| v.set_value(value, window, cx));
        }
        row.sync_runtime_sensitivity(cx);
        row.runtime.update(cx, |v, cx| v.conceal(cx));
        self.rows
            .iter_mut()
            .find(|r| r.id == id)
            .unwrap()
            .overridden = enabled;
        cx.notify();
    }
    /// Explicit run boundary. Rendering never prepares a snapshot. Invalid drafts block it.
    pub(super) fn show_runtime(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.definitions = false;
        self.tab_focus[0].focus(window, cx);
        cx.notify();
    }
    pub(super) fn prepare(&self, cx: &App) -> Result<PreparedInputs, Vec<String>> {
        let mut values = PreparedInputs::default();
        let mut errors = Vec::new();
        for row in &self.rows {
            if row.error.is_some() || row.applied.is_none() {
                errors.push("Correct the input definition before preparing parameters.".into());
                continue;
            }
            let spec = row.applied.as_ref().unwrap();
            let value = if row.overridden {
                row.runtime.read(cx).parsed.clone().map_err(str::to_owned)
            } else {
                self.inherited(row, cx)
                    .0
                    .map(Cow::into_owned)
                    .ok_or_else(|| format!("Required input '{}' is missing.", spec.name))
            };
            match value {
                Ok(value) => {
                    values.0.insert(spec.name.clone(), value);
                }
                Err(error) => errors.push(error),
            }
        }
        if errors.is_empty() {
            Ok(values)
        } else {
            Err(errors)
        }
    }
}
fn reconcile(
    mut candidates: Vec<Result<InputDraft, String>>,
    previous: &[Option<InputDraft>],
) -> Vec<Result<InputDraft, String>> {
    loop {
        let mut names: HashMap<&str, Vec<usize>> = HashMap::new();
        for (ix, result) in candidates.iter().enumerate() {
            if let Some(v) = result.as_ref().ok().or(previous[ix].as_ref()) {
                names.entry(&v.name).or_default().push(ix);
            }
        }
        let mut conflicts = Vec::new();
        for (name, rows) in names.into_iter().filter(|(_, rows)| rows.len() > 1) {
            let owners: Vec<_> = rows
                .iter()
                .copied()
                .filter(|ix| previous[*ix].as_ref().is_some_and(|v| v.name == name))
                .collect();
            let owner = (owners.len() == 1).then(|| owners[0]);
            for ix in rows {
                if Some(ix) != owner && candidates[ix].is_ok() {
                    conflicts.push(ix);
                }
            }
        }
        if conflicts.is_empty() {
            return candidates;
        }
        for ix in conflicts {
            candidates[ix] = Err("Input name is already declared.".into());
        }
    }
}

impl InputsInspector {
    pub(super) fn draft_issues(&self) -> Vec<super::validation::Issue> {
        self.rows
            .iter()
            .filter(|r| r.error.is_some() || r.applied.is_none())
            .map(|r| super::validation::Issue {
                message: format!(
                    "UnappliedDraft · flow.inputs · row {}: {}",
                    r.id,
                    r.error
                        .as_deref()
                        .unwrap_or("Complete or remove this input definition.")
                ),
                target: super::validation::Target::Input(r.id),
            })
            .collect()
    }
    pub(super) fn definition_row_id(&self, index: usize) -> Option<u64> {
        self.rows
            .iter()
            .filter(|r| r.applied.is_some())
            .nth(index)
            .map(|r| r.id)
    }
    pub(super) fn locate_definition(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_definitions(true, cx);
        if let Some(row) = self.rows.iter().find(|r| r.id == id) {
            row.name.focus_handle(cx).focus(window, cx);
            row.anchor.scroll_to(window, cx);
        }
        cx.notify();
    }
}
