//! Run lifetimes and immutable engine commands. The bounded mailbox applies backpressure;
//! only sanitized bounded projections reach rendering, and each batch is checked against its run ID.
mod datasources;
mod model;
mod multi;
pub(super) mod results;
pub(super) use model::{Feedback, Run, Status};
#[cfg(test)]
mod tests;

use super::{document::Snapshot, FlowId, FlowsEvent, FlowsView};
use crate::http::executor::RequestExecutor;
use gpui_kit::component::WindowExt;
use gpui_kit::{Context, Window};
use postman_flow::{
    kernel::{LoopFinishReason, LoopKind},
    HttpEvent, InspectionValue,
};

/// Only bounded inspection values may cross the UI mailbox.
#[derive(Debug)]
enum RunEvent {
    Started {
        total_steps: usize,
    },
    StepStarted {
        step_id: String,
    },
    StepSkipped {
        step_id: String,
    },
    Http(HttpEvent),
    OutputExported {
        step_id: String,
        name: String,
        value: InspectionValue,
    },
    StepFinished {
        step_id: String,
        success: bool,
    },
    LoopStarted {
        step_id: String,
        kind: LoopKind,
        limit: usize,
    },
    IterationStarted {
        step_id: String,
        index: usize,
    },
    IterationFinished {
        step_id: String,
        index: usize,
        success: bool,
    },
    LoopWaiting {
        step_id: String,
        index: usize,
        interval_ms: u64,
    },
    LoopFinished {
        step_id: String,
        total_executed: usize,
        reason: LoopFinishReason,
    },
}

use std::{collections::HashMap, time::Instant};
use tokio::sync::{mpsc, oneshot};

pub(super) struct Execution {
    executor: RequestExecutor,
    next_id: u64,
    pub(super) runs: HashMap<FlowId, Run>,
    tasks: HashMap<FlowId, RunningTask>,
    pub(super) datasources: Option<datasources::Configuration>,
    pub(super) loading_datasources: bool,
}
impl Execution {
    pub(super) fn new(executor: RequestExecutor) -> Self {
        Self {
            executor,
            next_id: 0,
            runs: HashMap::new(),
            tasks: HashMap::new(),
            datasources: None,
            loading_datasources: false,
        }
    }
}
struct RunningTask {
    abort: tokio::task::AbortHandle,
    cancel: Option<oneshot::Sender<()>>,
}
impl Drop for RunningTask {
    fn drop(&mut self) {
        self.abort.abort();
    }
}
enum Message {
    Event(RunEvent, Instant),
    Tick,
    Finished(Status),
    Outputs(Vec<results::NamedValue>, usize),
    Diagnostic {
        step: Option<String>,
        code: String,
        value: postman_flow::InspectionValue,
    },
}

/// Bind only declared parameters. Runtime overrides never change the saved defaults.
pub(super) fn bind_inputs(
    document: &Snapshot,
    values: &super::inputs::PreparedInputs,
) -> Result<postman_flow::kernel::FlowInputs, String> {
    let mut inputs = postman_flow::kernel::FlowInputs::new();
    for spec in &document.flow().inputs {
        let Some(value) = values.get(&spec.name) else {
            continue;
        };
        let value = postman_flow::multi::input_value(value.clone())
            .map_err(|_| format!("Invalid typed value for input {}.", spec.name))?;
        inputs.insert(
            spec.name.clone(),
            if spec.sensitive {
                value.sensitive()
            } else {
                value
            },
        );
    }
    Ok(inputs)
}

impl FlowsView {
    pub(super) fn running(&self, flow: FlowId) -> bool {
        self.execution.tasks.contains_key(&flow)
    }
    pub(super) fn run_label(&self) -> String {
        self.library
            .active()
            .and_then(|d| {
                self.execution
                    .runs
                    .get(&d.id())
                    .map(|r| r.label(d.revision()))
            })
            .unwrap_or_else(|| "Not run".into())
    }
    pub(super) fn run_or_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        if self.library.active().is_some_and(|d| self.running(d.id())) {
            self.stop_active_flow(cx);
        } else {
            self.run_flow(window, cx);
        }
    }
    pub(in crate::app::postman_app) fn execution_shortcut(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Text/IME and Console retain their own Enter semantics. The explicit toolbar remains
        // available while editing; this shortcut belongs to the canvas/library navigation surface.
        if self.canvas_focus.is_focused(window)
            || self.library_focus.is_focused(window)
            || self.focus.is_focused(window)
        {
            self.run_or_cancel(window, cx);
        }
    }
    pub(super) fn run_flow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) || self.file_operation_pending() {
            return;
        }
        let Some(draft) = self.library.active() else {
            return;
        };
        let (flow, revision) = (draft.id(), draft.revision());
        if self.running(flow) {
            self.console.update(cx, |v, cx| {
                v.runtime_notice(
                    flow,
                    "A run is already active. Use Cancel or stop first.",
                    cx,
                )
            });
            return;
        }
        let plan = match self.prepare_plan(flow, cx) {
            Ok(plan) => plan,
            Err(issues) => {
                self.console
                    .update(cx, |v, cx| v.report(flow, revision, issues, window, cx));
                self.console.update(cx, |v, cx| {
                    v.runtime_notice(
                        flow,
                        "Run blocked. No steps executed; fix the Check diagnostics.",
                        cx,
                    )
                });
                return;
            }
        };
        let inputs = match self
            .inputs
            .get(&flow)
            .expect("Inputs retained for an open Flow")
            .read(cx)
            .prepare(cx)
        {
            Ok(values) => values,
            Err(errors) => {
                self.console
                    .update(cx, |v, cx| v.reject_run(flow, revision, errors, window, cx));
                return;
            }
        };
        let mut session = postman_flow::multi::MultiSession {
            retain_local_http_originals: true,
            ..Default::default()
        };
        if let Some(configuration) = &self.execution.datasources {
            session.sql = Some(configuration.runtime.clone());
        }
        if session.sql.is_none()
            && plan.steps().values().any(|step| {
                matches!(
                    step.kind,
                    postman_flow::multi::StepKind::Sql
                        | postman_flow::multi::StepKind::SqlTransaction
                )
            })
        {
            self.console.update(cx, |v, cx| v.reject_run_at(flow, revision,
                vec!["DatasourceConfigurationRequired: load Datasources… before running SQL steps. No steps executed.".into()],
                super::validation::Target::Datasources, window, cx));
            return;
        }
        session.inputs = match bind_inputs(draft.snapshot(), &inputs) {
            Ok(inputs) => inputs,
            Err(error) => {
                self.console.update(cx, |v, cx| {
                    v.reject_run(flow, revision, vec![error], window, cx)
                });
                return;
            }
        };
        self.execution.next_id += 1;
        let id = self.execution.next_id;
        let run = Run::from_summary(
            id,
            revision,
            &draft.snapshot().summary().expect("compiled document"),
        );
        self.execution.runs.insert(flow, run.clone());
        self.console
            .update(cx, |v, cx| v.begin_run(flow, run, window, cx));
        let (transport, runtime) = self.execution.executor.flow_context();
        let (sender, mut receiver) = mpsc::channel(64);
        let (cancel, cancelled) = oneshot::channel();
        // Flow-level options use product defaults; step overrides belong to the captured plan.
        // Never inherit the unrelated active HTTP tab's options.
        let inspector = self
            .execution
            .datasources
            .as_ref()
            .map(|c| c.inspector.clone())
            .unwrap_or_default();
        let worker = runtime.spawn(multi::drive(
            plan, transport, session, inspector, cancelled, sender,
        ));
        self.execution.tasks.insert(
            flow,
            RunningTask {
                abort: worker.abort_handle(),
                cancel: Some(cancel),
            },
        );
        cx.spawn_in(window, async move |this, cx| loop {
            let runtime = runtime.clone();
            let batch = cx
                .background_executor()
                .spawn(async move {
                    let mut messages = Vec::new();
                    if let Some(message) = runtime.block_on(receiver.recv()) {
                        messages.push(message);
                        while messages.len() < 32 {
                            match receiver.try_recv() {
                                Ok(message) => messages.push(message),
                                Err(_) => break,
                            }
                        }
                    }
                    (receiver, messages)
                })
                .await;
            receiver = batch.0;
            let done =
                batch.1.is_empty() || batch.1.iter().any(|m| matches!(m, Message::Finished(_)));
            let applied = this
                .update_in(cx, |this, window, cx| {
                    this.apply_run_batch(flow, id, batch.1, window, cx)
                })
                .unwrap_or(false);
            if done || !applied {
                break;
            }
        })
        .detach();
        cx.notify();
    }
    fn apply_run_batch(
        &mut self,
        flow: FlowId,
        id: u64,
        messages: Vec<Message>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(run) = self
            .execution
            .runs
            .get_mut(&flow)
            .filter(|r| r.id == id && r.status.active())
        else {
            return false;
        };
        let mut feedback = Vec::new();
        let mut finished = messages.is_empty();
        if finished {
            run.finish(Status::Failed);
        }
        for message in messages {
            match message {
                Message::Tick => run.tick(),
                Message::Outputs(values, count) => {
                    run.output_count = count;
                    run.results.outputs(values, count);
                }
                Message::Diagnostic { step, code, value } => {
                    let owner = run
                        .results
                        .active_owner()
                        .map(str::to_owned)
                        .or_else(|| step.filter(|id| run.steps.iter().any(|s| &s.id == id)));
                    run.results.diagnostic(&code, value);
                    feedback.push(Feedback {
                        status: Status::Failed,
                        step: owner,
                        http: None,
                        message: format!("{code} · inspect Error in Steps for details."),
                    });
                }
                Message::Event(event, observed) => {
                    if let Some(event) = run.event(event, observed) {
                        feedback.push(event);
                    }
                }
                Message::Finished(status) => {
                    run.finish(status);
                    finished = true;
                }
            }
        }
        if finished {
            feedback.push(Feedback {
                status: run.status,
                message: format!(
                    "Run {} · {:.1}s.",
                    run.status.label().to_lowercase(),
                    run.elapsed.as_secs_f32()
                ),
                step: None,
                http: None,
            });
            self.execution.tasks.remove(&flow);
        }
        let projection = run.clone();
        self.console
            .update(cx, |v, cx| v.runtime_update(flow, projection, feedback, cx));
        cx.emit(FlowsEvent::CookiesChanged(
            self.execution.executor.cookie_snapshot(),
        ));
        if finished {
            self.advance_file_close(window, cx);
        }
        cx.notify();
        true
    }
    pub(super) fn stop_active_flow(&mut self, cx: &mut Context<Self>) {
        if let Some(flow) = self.library.active().map(|d| d.id()) {
            self.stop_flow(flow, cx);
        }
    }
    pub(super) fn stop_flow(&mut self, flow: FlowId, cx: &mut Context<Self>) {
        let Some(task) = self.execution.tasks.get_mut(&flow) else {
            self.console.update(cx, |v, cx| {
                v.runtime_notice(flow, "No Flow run is active.", cx)
            });
            return;
        };
        let Some(cancel) = task.cancel.take() else {
            return;
        };
        if let Some(run) = self.execution.runs.get_mut(&flow) {
            run.status = Status::Stopping;
            let projection = run.clone();
            self.console.update(cx, |v, cx| {
                v.runtime_update(
                    flow,
                    projection,
                    vec![Feedback {
                        status: Status::Stopping,
                        message: "Cancellation requested. Waiting for execution to stop.".into(),
                        step: None,
                        http: None,
                    }],
                    cx,
                )
            });
        }
        let _ = cancel.send(());
        cx.notify();
    }
    pub(super) fn forget_run(&mut self, flow: FlowId) {
        self.execution.tasks.remove(&flow);
        self.execution.runs.remove(&flow);
    }
}

/// Shared semantic status treatment for canvas badges and the basic Steps view.
pub(super) fn status_color(status: Status) -> crate::ui::theme::ColorToken {
    use crate::ui::theme::{ERROR, INFO, MUTED, OK, WARNING};
    match status {
        Status::Succeeded => OK,
        Status::Failed => ERROR,
        Status::Running | Status::Waiting => INFO,
        Status::Cancelled | Status::Stopping | Status::CompletedWithErrors => WARNING,
        _ => MUTED,
    }
}
