use super::*;
use crate::plan::CleanupPlan;

pub(super) struct Budget {
    remaining: usize,
    deadline: u64,
}

impl Runner {
    pub(super) fn cleanup_budget(&mut self) -> Result<(), ExecutionError> {
        let now = self.context.clock.monotonic_ms();
        for budget in &self.cleanup_budgets {
            if now >= budget.deadline {
                return Err(ExecutionError::new(
                    "CleanupTimeout",
                    "cleanup time budget exhausted",
                    LoopFinishReason::Timeout,
                ));
            }
            if budget.remaining == 0 {
                return Err(ExecutionError::new(
                    "CleanupStepLimit",
                    "cleanup step budget exhausted",
                    LoopFinishReason::Timeout,
                ));
            }
        }
        // An attempt rejected by any inner scope must consume no outer slot.
        for budget in &mut self.cleanup_budgets {
            budget.remaining -= 1;
        }
        Ok(())
    }

    pub(super) async fn cleanup(
        &mut self,
        id: &str,
        cleanup: Option<&CleanupPlan>,
    ) -> Result<(), ExecutionError> {
        let Some(cleanup) = cleanup else {
            return Ok(());
        };
        let outer = self.context.clone();
        let failure_start = self.failures.len();
        let deadline = self
            .context
            .clock
            .monotonic_ms()
            .saturating_add(cleanup.timeout_ms)
            .min(self.cleanup_budgets.last().map_or(u64::MAX, |b| b.deadline));
        self.cleanup_budgets.push(Budget {
            remaining: cleanup.max_steps,
            deadline,
        });
        self.emit(FlowEvent::CleanupStarted {
            step_id: id.into(),
            timeout_ms: cleanup.timeout_ms,
            max_steps: cleanup.max_steps,
        })
        .await;
        let result = self
            .sequence(&cleanup.steps, LoopErrorPolicy::Continue, Some(deadline))
            .await;
        if let Err(error) = &result {
            if let Some(error) = &error.error {
                self.failure(
                    FailureOrigin::Cleanup,
                    id,
                    error.as_ref().clone(),
                    self.context.control_sensitive,
                );
            }
        }
        let failure_count = self.failures.len() - failure_start;
        self.cleanup_budgets.pop();
        self.context = outer;
        if !self.path.is_empty() {
            self.context
                .failures
                .extend_from_slice(&self.failures[failure_start..]);
        }
        let success = result.is_ok() && failure_count == 0;
        self.emit(FlowEvent::CleanupFinished {
            step_id: id.into(),
            success,
            failure_count,
        })
        .await;
        if success {
            Ok(())
        } else {
            Err(ExecutionError::failed())
        }
    }

    pub(super) async fn group(
        &mut self,
        step: &StepPlan,
        sensitive: bool,
        deadline: Option<u64>,
    ) -> Result<(), ExecutionError> {
        let ActionPlan::Group {
            steps,
            outputs,
            inputs,
            output_types,
            inner_finally,
        } = &step.action
        else {
            unreachable!("group action")
        };
        let outer = self.context.clone();
        let failure_start = self.failures.len();
        let blocked_start = self.blocked;
        let mut boundary = Ok(());
        if let Some(inputs) = inputs {
            let mut values = BTreeMap::new();
            for input in inputs {
                match input.value.evaluate(&outer) {
                    Ok(value) if input.value_type.accepts(&value) => {
                        values.insert(
                            input.name.clone(),
                            self.redactor.protect(value.taint(
                                sensitive || input.sensitive || sensitive_name(&input.name),
                            )),
                        );
                    }
                    _ => {
                        self.failure(
                            FailureOrigin::Step,
                            &step.id,
                            StepError::new(
                                "SubflowType",
                                "call argument is unavailable or has a different type",
                            ),
                            sensitive,
                        );
                        boundary = Err(ExecutionError::failed());
                    }
                }
            }
            self.context.inputs = values;
            self.context.outputs.clear();
            self.context.sensitive_steps.clear();
            self.context.blocked_steps.clear();
            self.context.failures.clear();
        }
        self.context.control_sensitive |= sensitive;
        self.emit(FlowEvent::GroupStarted {
            step_id: step.id.clone(),
        })
        .await;
        let mut result = if boundary.is_ok() {
            self.sequence(steps, LoopErrorPolicy::FailFast, deadline)
                .await
        } else {
            boundary
        };
        let mut exports = BTreeMap::new();
        if result.is_ok() && self.blocked == blocked_start {
            for (output, taint) in outputs {
                match output.value.evaluate(&self.context) {
                    Ok(value)
                        if output_types
                            .get(&output.name)
                            .is_none_or(|kind| kind.accepts(&value)) =>
                    {
                        exports.insert(
                            output.name.clone(),
                            self.redactor.protect(value.taint(sensitive || *taint)),
                        );
                    }
                    evaluated => {
                        let (code, message) = if evaluated.is_ok() {
                            ("SubflowType", "call output has a different type".to_owned())
                        } else {
                            ("UnavailableOutput", "call output is unavailable".to_owned())
                        };
                        self.failure(
                            FailureOrigin::Step,
                            &step.id,
                            StepError::new(code, message),
                            sensitive || *taint,
                        );
                        result = Err(ExecutionError::failed());
                    }
                }
            }
        }
        let cleanup = self
            .cleanup(
                &step.id,
                if inputs.is_some() {
                    inner_finally.as_ref()
                } else {
                    step.finally.as_ref()
                },
            )
            .await;
        if result.is_ok() && cleanup.is_err() {
            result = cleanup;
        }
        let acquired_taint = self
            .context
            .sensitive_steps
            .iter()
            .any(|id| !outer.sensitive_steps.contains(id))
            || exports.values().any(FlowValue::is_sensitive)
            || outputs
                .iter()
                .any(|(output, taint)| *taint || self.context.value_sensitive(&output.value));
        self.context = outer;
        if acquired_taint {
            self.context.sensitive_steps.insert(step.id.clone());
        }
        if inputs.is_some() {
            // Call-site cleanup sees validated exports in the caller's lexical
            // scope, but they are not public until both cleanup scopes succeed.
            let caller_outputs = self.context.outputs.clone();
            if result.is_ok() && self.blocked == blocked_start {
                for (name, value) in &exports {
                    self.redactor.remember(value);
                    self.context
                        .outputs
                        .insert((step.id.clone(), name.clone()), value.clone());
                }
            }
            let cleanup = self.cleanup(&step.id, step.finally.as_ref()).await;
            self.context.outputs = caller_outputs;
            if result.is_ok() && cleanup.is_err() {
                result = cleanup;
            }
        }
        if !self.path.is_empty() {
            self.context
                .failures
                .extend_from_slice(&self.failures[failure_start..]);
        }
        if result.is_ok() && self.blocked == blocked_start {
            for (name, value) in exports {
                self.redactor.remember(&value);
                self.context
                    .outputs
                    .insert((step.id.clone(), name.clone()), value.clone());
                self.emit(FlowEvent::OutputExported {
                    step_id: step.id.clone(),
                    name,
                    value,
                })
                .await;
            }
        }
        self.emit(FlowEvent::GroupFinished {
            step_id: step.id.clone(),
        })
        .await;
        result
    }
}
