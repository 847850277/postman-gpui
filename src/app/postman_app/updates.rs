//! One update session per desktop window. Dismissing the dialog leaves the
//! worker and any verified package alive, so reopening it resumes the same job.
mod view;

use crate::updater::{self, InstallPlan, Prepared, Progress, Release};
use anyhow::{Context as _, Result};
use futures::{channel::mpsc, StreamExt};
use gpui_kit::{component::WindowExt, Context, EventEmitter, ParentElement, Window};
use std::{future::Future, path::PathBuf, time::Instant};

pub(super) struct Restart;

pub(super) struct Updates {
    endpoint: Option<String>,
    preference: Option<PathBuf>,
    release: Option<Release>,
    plan: InstallPlan,
    phase: Phase,
}

impl EventEmitter<Restart> for Updates {}

enum Phase {
    Idle,
    Checking { silent: bool },
    Current,
    Available,
    Skipping,
    Working(Progress),
    Ready(Prepared),
    Failed(String),
}

// Run the updater on GPUI's background executor. The short-lived Tokio driver
// owns the network I/O and never blocks GPUI's foreground thread.
fn run<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(future)
}

impl Updates {
    pub(super) fn new(preference: Option<PathBuf>) -> Self {
        Self {
            endpoint: None,
            preference,
            release: None,
            plan: InstallPlan::Unsupported,
            phase: Phase::Idle,
        }
    }

    pub(super) fn start(&mut self, endpoint: &str, cx: &mut Context<Self>) {
        if self.endpoint.is_none() {
            self.endpoint = Some(endpoint.to_owned());
            self.check(true, cx);
        }
    }

    fn check(&mut self, silent: bool, cx: &mut Context<Self>) {
        let Some(endpoint) = self.endpoint.clone() else {
            return;
        };
        if !matches!(self.phase, Phase::Idle | Phase::Current | Phase::Failed(_)) {
            return;
        }
        self.phase = Phase::Checking { silent };
        self.release = None;
        let preference = self.preference.clone();
        let task = cx.background_executor().spawn(async move {
            let release = run(updater::check(&endpoint))?;
            let skipped = release
                .as_ref()
                .zip(preference.as_deref())
                .is_some_and(|(release, path)| release.is_skipped(path));
            Ok::<_, anyhow::Error>((release, skipped, InstallPlan::detect()))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let Phase::Checking { silent } = this.phase else {
                    return;
                };
                this.phase = match result {
                    Ok((release, skipped, plan)) => {
                        this.plan = plan;
                        this.release = release;
                        if silent && skipped {
                            Phase::Idle
                        } else if this.release.as_ref().is_some_and(Release::is_newer) {
                            Phase::Available
                        } else {
                            Phase::Current
                        }
                    }
                    Err(_) if silent => Phase::Idle,
                    Err(error) => Phase::Failed(format!("{error:#}")),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        match &mut self.phase {
            Phase::Idle | Phase::Current => self.check(false, cx),
            // Promote an in-flight startup check so its errors and skipped
            // versions are visible to the user who just requested it.
            Phase::Checking { silent } => *silent = false,
            _ => {}
        }
        let entity = cx.entity();
        window.open_dialog(cx, move |dialog, window, _| {
            let content = entity.clone();
            dialog
                .title("Software update")
                .w((window.rem_size() * 35.)
                    .min(window.viewport_size().width - window.rem_size() * 2.))
                .close_button(true)
                .content(move |c, _, _| c.child(content.clone()))
                .on_ok(|_, _, _| false)
        });
        cx.notify();
    }

    fn skip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Phase::Available, Some(release)) = (&self.phase, self.release.clone()) else {
            return;
        };
        let path = self.preference.clone();
        self.phase = Phase::Skipping;
        window.close_dialog(cx);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    release.skip(&path.context("Update preferences directory unavailable")?)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.phase = match result {
                    Ok(()) => Phase::Idle,
                    Err(error) => Phase::Failed(format!("Could not skip this version. {error:#}")),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn download(&mut self, cx: &mut Context<Self>) {
        let (Phase::Available, Some(release)) = (&self.phase, self.release.clone()) else {
            return;
        };
        self.phase = Phase::Working(Progress::Downloading {
            received: 0,
            total: None,
        });
        let plan = self.plan.clone();
        let (tx, mut rx) = mpsc::unbounded();
        let task = cx.background_executor().spawn(async move {
            let mut last = Instant::now();
            run(plan.prepare(&release, |progress| {
                // Bound notifications on fast networks, always deliver the final chunk.
                if let Progress::Downloading { received, total } = progress {
                    if total != Some(received) && last.elapsed().as_millis() < 80 {
                        return;
                    }
                    last = Instant::now();
                }
                let _ = tx.unbounded_send(progress);
            }))
        });
        cx.spawn(async move |this, cx| {
            while let Some(progress) = rx.next().await {
                let _ = this.update(cx, |this, cx| {
                    this.phase = Phase::Working(progress);
                    cx.notify();
                });
            }
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.phase = match result {
                    Ok(prepared) => Phase::Ready(prepared),
                    Err(error) => Phase::Failed(format!("{error:#}")),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Called only after both request and Flow close checks approve quitting.
    pub(super) fn install(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Phase::Ready(update) = std::mem::replace(&mut self.phase, Phase::Idle) else {
            return false;
        };
        if let Err(error) = update.install() {
            self.phase = Phase::Failed(format!("Could not install update. {error:#}"));
            self.open(window, cx);
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{PostmanApp, WorkspaceViewModel};
    use gpui_kit::{
        test::TestWindowExt, AnyWindowHandle, AppContext, Entity, TestAppContext,
        VisualTestContext, WindowOptions,
    };

    fn host(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Updates>) {
        cx.update(|cx| {
            crate::assets::fonts::load_embedded_fonts(cx).unwrap();
            crate::ui::kit::init(cx);
            cx.set_reduce_motion(true);
            let model = cx.new(|_| {
                let mut model = WorkspaceViewModel::new();
                model.active_request_mut().unwrap().set_url("unsaved");
                model
            });
            let (handle, app) = gpui_kit::open_window(WindowOptions::default(), cx, |w, cx| {
                cx.new(|cx| PostmanApp::with_view_model(model, w, cx))
            })
            .unwrap();
            (handle, app.read(cx).updates.clone())
        })
    }

    #[gpui_kit::test]
    fn cancelling_the_save_prompt_keeps_the_update_ready(cx: &mut TestAppContext) {
        let (handle, updates) = host(cx);
        let dir = tempfile::tempdir().unwrap();
        let command = std::process::Command::new(dir.path().join("never-launched"));
        updates.update(cx, |u, cx| {
            u.phase = Phase::Ready(Prepared::Helper(Box::new(command), dir));
            cx.notify();
        });
        let mut win = VisualTestContext::from_window(handle, cx);
        win.run_until_parked();
        win.update(|w, cx| w.click("check-updates", cx));
        win.run_until_parked();
        win.update(|w, cx| w.click("update-restart", cx));
        win.run_until_parked();
        assert!(win.debug_bounds("unsaved-request-dialog").is_some());
        win.update(|w, cx| w.click("request-save-cancel", cx));
        win.run_until_parked();
        assert!(win.update(|_, cx| matches!(updates.read(cx).phase, Phase::Ready(_))));
        win.update(|w, cx| w.click("check-updates", cx));
        win.run_until_parked();
        assert!(win.debug_bounds("update-restart").is_some());
    }

    #[gpui_kit::test]
    fn startup_is_quiet_and_manual_check_can_revisit_a_skipped_release(cx: &mut TestAppContext) {
        let mut server = mockito::Server::new();
        let latest = server
            .mock("GET", "/latest")
            .with_body(r#"{"tag_name":"v9.10.0","body":"Test release"}"#)
            .expect(2)
            .create();
        let (handle, updates) = host(cx);
        let url = format!("{}/latest", server.url());
        updates.update(cx, |u, cx| u.start(&url, cx));
        let mut win = VisualTestContext::from_window(handle, cx);
        win.run_until_parked();
        assert!(win.debug_bounds("update-dialog").is_none());
        assert!(win.update(|_, cx| matches!(updates.read(cx).phase, Phase::Available)));
        win.update(|w, cx| w.click("check-updates", cx));
        win.run_until_parked();
        assert!(win.debug_bounds("update-release-notes").is_some());
        win.update(|w, cx| w.click("update-skip", cx));
        win.run_until_parked();
        assert!(win.debug_bounds("update-dialog").is_none());
        assert!(win.update(|_, cx| matches!(updates.read(cx).phase, Phase::Idle)));
        win.update(|w, cx| w.click("check-updates", cx));
        win.run_until_parked();
        assert!(win.debug_bounds("update-now").is_some());
        win.update(|w, cx| w.click("update-later", cx));
        win.run_until_parked();
        assert!(win.debug_bounds("update-dialog").is_none());
        latest.assert();
    }

    #[gpui_kit::test]
    fn disabled_host_stays_offline_and_manual_errors_offer_retry(cx: &mut TestAppContext) {
        let mut server = mockito::Server::new();
        let error = server
            .mock("GET", "/latest")
            .with_status(403)
            .expect(2)
            .create();
        let (handle, updates) = host(cx);
        let mut win = VisualTestContext::from_window(handle, cx);
        win.run_until_parked();
        win.update(|w, cx| w.click("check-updates", cx));
        win.run_until_parked();
        assert!(win.debug_bounds("update-retry").is_none());
        assert!(win.debug_bounds("update-release").is_some());
        win.update(|w, cx| w.click("update-later", cx));
        let url = format!("{}/latest", server.url());
        win.update(|_, cx| updates.update(cx, |u, cx| u.start(&url, cx)));
        win.run_until_parked();
        assert!(win.update(|_, cx| matches!(updates.read(cx).phase, Phase::Idle)));
        win.update(|w, cx| w.click("check-updates", cx));
        win.run_until_parked();
        assert!(win.debug_bounds("update-retry").is_some());
        assert!(win.debug_bounds("update-now").is_none());
        error.assert();
    }
}
