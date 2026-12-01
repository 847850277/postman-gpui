use super::*;
use futures::{task::noop_waker_ref, FutureExt};
use std::{pin::Pin, task::Context};

#[derive(Default)]
struct PoolState {
    active: usize,
    clean_returns: usize,
    dirty_returns: usize,
    discarded: usize,
    starts: usize,
    finishes: Vec<RunOutcome>,
}
struct Handle {
    state: Arc<Mutex<PoolState>>,
    active: bool,
    detached: bool,
}
impl Handle {
    fn new(state: Arc<Mutex<PoolState>>) -> Self {
        state.lock().unwrap().active += 1;
        Self {
            state,
            active: true,
            detached: false,
        }
    }
    fn rollback(&mut self) {
        self.active = false;
    }
}
impl Discard for Handle {
    fn discard(mut self) {
        self.detached = true;
        self.state.lock().unwrap().discarded += 1;
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap();
        state.active -= 1;
        if !self.detached {
            if self.active {
                state.dirty_returns += 1;
            } else {
                state.clean_returns += 1;
            }
        }
    }
}
struct Hooks {
    state: Arc<Mutex<PoolState>>,
    start_pending: bool,
    finish_pending: bool,
    start_fail: bool,
    finish_fail: bool,
}
impl RunHooks for Hooks {
    fn on_run_start<'a>(
        &'a self,
        resources: &'a mut ResourceBag,
    ) -> BoxFuture<'a, Result<(), StepError>> {
        Box::pin(async move {
            self.state.lock().unwrap().starts += 1;
            resources.insert(DirtyResource::new_dirty(Handle::new(self.state.clone())));
            if self.start_pending {
                futures::future::pending::<()>().await;
            }
            if self.start_fail {
                return Err(StepError::new("StartFailed", "private lifecycle detail"));
            }
            Ok(())
        })
    }
    fn on_run_finish<'a>(
        &'a self,
        outcome: RunOutcome,
        resources: &'a mut ResourceBag,
    ) -> BoxFuture<'a, Result<(), StepError>> {
        Box::pin(async move {
            self.state.lock().unwrap().finishes.push(outcome);
            if self.finish_pending {
                futures::future::pending::<()>().await;
            }
            if self.finish_fail {
                return Err(StepError::new("FinishFailed", "private finish detail"));
            }
            if let Some(resource) = resources.get_mut::<DirtyResource<Handle>>() {
                resource.dirty_mut().rollback();
                resource.mark_clean();
            }
            Ok(())
        })
    }
}
fn setup(
    pending: bool,
) -> (
    FlowDefinition,
    FlowSessionEnvironment,
    Arc<Mutex<PoolState>>,
) {
    let state = Arc::new(Mutex::new(PoolState::default()));
    let step = if pending {
        mock("pending", BTreeMap::new(), &[], |_| {
            Box::pin(futures::future::pending())
        })
    } else {
        echo("ok", ValueReference::literal(true))
    };
    let flow = definition(vec![step]);
    let mut env = environment();
    env.hooks = Arc::new(Hooks {
        state: state.clone(),
        start_pending: false,
        finish_pending: false,
        start_fail: false,
        finish_fail: false,
    });
    (flow, env, state)
}
fn poll_until_pending(stream: &mut RunStream) {
    let mut cx = Context::from_waker(noop_waker_ref());
    for _ in 0..100 {
        match futures::Stream::poll_next(Pin::new(&mut *stream), &mut cx) {
            std::task::Poll::Pending => return,
            std::task::Poll::Ready(Some(_)) => {}
            std::task::Poll::Ready(None) => panic!("unexpected completion"),
        }
    }
    panic!("stream did not suspend");
}
#[tokio::test]
async fn explicit_cancel_awaits_finish_and_clean_rollback() {
    let (flow, env, state) = setup(true);
    let mut stream = execute_flow(plan(&flow), env).unwrap();
    poll_until_pending(&mut stream);
    assert_eq!(state.lock().unwrap().active, 1);
    let report = stream.cancel().await;
    assert_eq!(report.outcome, RunOutcome::Cancelled);
    let state = state.lock().unwrap();
    assert_eq!(state.finishes, vec![RunOutcome::Cancelled]);
    assert_eq!(state.clean_returns, 1);
    assert_eq!(state.dirty_returns, 0);
    assert_eq!(state.discarded, 0);
    assert_eq!(state.active, 0);
}
#[test]
fn stream_drop_discards_dirty_handles_without_an_async_runtime() {
    let (flow, env, state) = setup(true);
    let mut stream = execute_flow(plan(&flow), env).unwrap();
    poll_until_pending(&mut stream);
    drop(stream);
    let state = state.lock().unwrap();
    assert_eq!(state.starts, 1);
    assert!(state.finishes.is_empty());
    assert_eq!(state.discarded, 1);
    assert_eq!(state.clean_returns, 0);
    assert_eq!(state.dirty_returns, 0);
    assert_eq!(state.active, 0);
}
#[test]
fn drop_during_start_finish_or_cancel_cleanup_always_discards() {
    for (start_pending, finish_pending) in [(true, false), (false, true)] {
        let (flow, mut env, state) = setup(false);
        env.hooks = Arc::new(Hooks {
            state: state.clone(),
            start_pending,
            finish_pending,
            start_fail: false,
            finish_fail: false,
        });
        let mut stream = execute_flow(plan(&flow), env).unwrap();
        poll_until_pending(&mut stream);
        drop(stream);
        let state = state.lock().unwrap();
        assert_eq!(state.discarded, 1);
        assert_eq!(state.dirty_returns, 0);
        assert_eq!(state.active, 0);
    }
    let (flow, mut env, state) = setup(true);
    env.hooks = Arc::new(Hooks {
        state: state.clone(),
        start_pending: false,
        finish_pending: true,
        start_fail: false,
        finish_fail: false,
    });
    let mut stream = execute_flow(plan(&flow), env).unwrap();
    poll_until_pending(&mut stream);
    assert!(stream.cancel().now_or_never().is_none());
    drop(stream);
    let state = state.lock().unwrap();
    assert_eq!(state.finishes, vec![RunOutcome::Cancelled]);
    assert_eq!(state.discarded, 1);
    assert_eq!(state.dirty_returns, 0);
}
#[tokio::test]
async fn finish_runs_on_success_start_failure_and_step_failure() {
    for (start_fail, step_fail) in [(false, false), (true, false), (false, true)] {
        let (mut flow, mut env, state) = setup(false);
        env.hooks = Arc::new(Hooks {
            state: state.clone(),
            start_pending: false,
            finish_pending: false,
            start_fail,
            finish_fail: false,
        });
        if step_fail {
            flow.steps = vec![fail("bad")];
        }
        let (events, report) = run(&flow, env).await;
        let expected = if start_fail || step_fail {
            RunOutcome::Failed
        } else {
            RunOutcome::Succeeded
        };
        assert_eq!(report.outcome, expected);
        let state = state.lock().unwrap();
        assert_eq!(state.finishes, vec![expected]);
        assert_eq!(state.clean_returns, 1);
        assert_eq!(state.dirty_returns, 0);
        assert_eq!(state.active, 0);
        assert!(!serde_json::to_string(&events)
            .unwrap()
            .contains("private lifecycle detail"));
    }
    let (flow, mut env, state) = setup(false);
    env.hooks = Arc::new(Hooks {
        state: state.clone(),
        start_pending: false,
        finish_pending: false,
        start_fail: false,
        finish_fail: true,
    });
    let (_, report) = run(&flow, env).await;
    assert_eq!(report.outcome, RunOutcome::Failed);
    assert_eq!(report.failures[0].code, "FinishFailed");
    assert_eq!(report.failures[0].message, "[REDACTED]");
    assert_eq!(state.lock().unwrap().discarded, 1);
}
#[test]
fn lazy_stream_and_resource_replacement_have_synchronous_safety() {
    let (flow, env, state) = setup(false);
    drop(execute_flow(plan(&flow), env).unwrap());
    assert_eq!(state.lock().unwrap().starts, 0);
    let mut bag = ResourceBag::default();
    bag.insert(DirtyResource::new_dirty(Handle::new(state.clone())));
    bag.insert(DirtyResource::new_dirty(Handle::new(state.clone())));
    assert_eq!(state.lock().unwrap().discarded, 1);
    drop(bag);
    assert_eq!(state.lock().unwrap().discarded, 2);
}
#[tokio::test]
async fn cancellation_token_wakes_a_pending_stream_and_never_continues_iterations() {
    let (mut flow, env, state) = setup(true);
    let pending = flow.steps.remove(0);
    flow.steps = vec![each(
        vec![pending, fail("unreached")],
        LoopErrorPolicy::Continue,
        2,
    )];
    let mut stream = execute_flow(plan(&flow), env).unwrap();
    poll_until_pending(&mut stream);
    stream.cancellation_token().cancel();
    while stream.next().await.is_some() {}
    assert_eq!(stream.report().unwrap().outcome, RunOutcome::Cancelled);
    assert!(stream.report().unwrap().failures.is_empty());
    assert_eq!(state.lock().unwrap().finishes, vec![RunOutcome::Cancelled]);
}
