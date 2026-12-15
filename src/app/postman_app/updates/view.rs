use super::{InstallPlan, Phase, Prepared, Progress, Restart, Updates};
use crate::{
    ui::theme::{metrics as m, ACCENT, ACCENT_SOFT, ERROR, LINE, MUTED, OK, PANEL_ALT, TEXT},
    updater::{Package, CURRENT_VERSION, RELEASES},
};
use gpui_kit::component::{
    button::{Button, ButtonVariants},
    Sizable, WindowExt,
};
use gpui_kit::{
    div, prelude::FluentBuilder, relative, rems, App, Context, Entity, InteractiveElement,
    IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Window,
};

fn progress_label(received: u64, total: Option<u64>) -> String {
    match total.filter(|size| *size > 0) {
        Some(size) => {
            let percent = received as f64 / size as f64 * 100.;
            format!("Downloading…  {percent:.0}%   ·   {received} / {size} bytes")
        }
        None => format!("Downloading…  {received} bytes"),
    }
}

fn summary(notes: &str) -> String {
    let mut chars = notes.trim().chars();
    let mut text: String = chars.by_ref().take(600).collect();
    if chars.next().is_some() {
        text.push('…');
    }
    text
}

impl Updates {
    pub(in crate::app::postman_app) fn button(panel: &Entity<Self>, cx: &App) -> Button {
        let (label, highlight) = match &panel.read(cx).phase {
            Phase::Available => ("Update available", true),
            Phase::Working(_) => ("Updating…", true),
            Phase::Ready(Prepared::Downloaded(_)) => ("Download ready", true),
            Phase::Ready(_) => ("Restart to update", true),
            Phase::Failed(_) => ("Update failed", true),
            _ => ("Check for updates", false),
        };
        let panel = panel.clone();
        Button::new("check-updates")
            .debug_selector(|| "check-updates".into())
            .label(label)
            .xsmall()
            .ghost()
            .when(highlight, |b| {
                b.bg(ACCENT_SOFT.resolve(cx)).text_color(ACCENT.resolve(cx))
            })
            .on_click(move |_, window, cx| {
                panel.update(cx, |panel, cx| panel.open(window, cx));
            })
    }

    fn message(&self) -> String {
        match &self.phase {
            Phase::Idle if self.endpoint.is_none() => "Update checks are disabled.".into(),
            Phase::Idle => "This version has been skipped.".into(),
            Phase::Checking { .. } => "Checking for updates…".into(),
            Phase::Current => "You're up to date.".into(),
            Phase::Available => "A new version is available.".into(),
            Phase::Skipping => "Saving your preference…".into(),
            Phase::Working(Progress::Downloading { received, total }) => {
                progress_label(*received, *total)
            }
            Phase::Working(Progress::Verifying) => "Verifying SHA-256…".into(),
            Phase::Working(Progress::Preparing) => "Preparing installation…".into(),
            Phase::Ready(Prepared::Downloaded(path)) => {
                format!("Verified download saved to {}", path.display())
            }
            Phase::Ready(_) if self.flow_busy => {
                "You can install and restart when the current Flow file operation finishes.".into()
            }
            Phase::Ready(_) => "Verified and ready to restart.".into(),
            Phase::Failed(error) => error.clone(),
        }
    }

    fn guidance(&self) -> Option<&'static str> {
        if !matches!(self.phase, Phase::Available | Phase::Ready(_)) {
            return None;
        }
        match self.plan {
            InstallPlan::Manual(Package::MacApp) => Some(
                "Running outside an app bundle. Unzip the download and move the app to Applications.",
            ),
            InstallPlan::Manual(_) => Some(
                "Use your package manager to install the .deb, or open the release for other formats.",
            ),
            InstallPlan::Unsupported => Some("Open the release page for installation options."),
            _ => None,
        }
    }

    fn action(&self, cx: &mut Context<Self>) -> Option<Button> {
        let button = |id: &'static str, label: &'static str| {
            Button::new(id)
                .debug_selector(move || id.into())
                .label(label)
                .small()
                .primary()
        };
        match &self.phase {
            Phase::Available => {
                let label = match self.plan {
                    InstallPlan::Manual(Package::MacApp) => "Download .app.zip",
                    InstallPlan::Manual(_) => "Download .deb",
                    InstallPlan::Unsupported => return None,
                    _ => "Update now",
                };
                Some(
                    button("update-now", label)
                        .on_click(cx.listener(|this, _, _, cx| this.download(cx))),
                )
            }
            Phase::Ready(Prepared::Downloaded(path)) => {
                let path = path.clone();
                Some(
                    button("update-folder", "Show in folder")
                        .on_click(move |_, _, cx| cx.reveal_path(&path)),
                )
            }
            Phase::Ready(_) if self.flow_busy => None,
            Phase::Ready(_) => {
                let restart = button("update-restart", "Install and restart");
                Some(restart.on_click(cx.listener(|_, _, window, cx| {
                    window.close_dialog(cx);
                    cx.defer_in(window, |_, _, cx| cx.emit(Restart));
                })))
            }
            Phase::Current | Phase::Failed(_) => {
                let label = if matches!(self.phase, Phase::Current) {
                    "Check again"
                } else {
                    "Retry"
                };
                Some(
                    button("update-retry", label)
                        .on_click(cx.listener(|this, _, _, cx| this.check(false, cx))),
                )
            }
            _ => None,
        }
    }
}

impl Render for Updates {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let color = match self.phase {
            Phase::Failed(_) => ERROR,
            Phase::Ready(_) | Phase::Current => OK,
            _ => TEXT,
        };
        let latest = self
            .release
            .as_ref()
            .map(|r| format!("Latest  v{}", r.version));
        let page = self
            .release
            .as_ref()
            .map_or_else(|| RELEASES.to_owned(), |r| r.page.clone());
        let notes = self.release.as_ref().map(|r| summary(&r.notes));
        let action = self.action(cx);
        let progress = match self.phase {
            Phase::Working(Progress::Downloading {
                received,
                total: Some(size),
            }) if size > 0 => Some((received as f32 / size as f32).min(1.)),
            _ => None,
        };
        div()
            .debug_selector(|| "update-dialog".into())
            .flex()
            .flex_col()
            .gap_3()
            .text_size(m::LABEL)
            .text_color(MUTED.resolve(cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(format!("Installed  v{CURRENT_VERSION}"))
                    .when_some(latest, |row, version| {
                        row.child(div().text_color(ACCENT.resolve(cx)).child(version))
                    }),
            )
            .child(
                div()
                    .id("update-status")
                    .max_h_20()
                    .overflow_y_scroll()
                    .text_color(color.resolve(cx))
                    .font_weight(m::SEMIBOLD)
                    .text_size(m::BODY)
                    .child(self.message()),
            )
            .when_some(progress, |d, fraction| {
                d.child(
                    div()
                        .debug_selector(|| "update-progress".into())
                        .h_1()
                        .rounded(m::RADIUS)
                        .bg(LINE.resolve(cx))
                        .child(div().h_full().w(relative(fraction)).bg(ACCENT.resolve(cx))),
                )
            })
            .when_some(notes.filter(|s| !s.is_empty()), |d, notes| {
                d.child(
                    div()
                        .id("update-release-notes")
                        .debug_selector(|| "update-release-notes".into())
                        .max_h(rems(9.))
                        .overflow_y_scroll()
                        .rounded(m::RADIUS)
                        .bg(PANEL_ALT.resolve(cx))
                        .p_3()
                        .line_height(relative(1.5))
                        .child(notes),
                )
            })
            .when_some(self.guidance(), |d, text| d.child(text))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_t_1()
                    .border_color(LINE.resolve(cx))
                    .pt_3()
                    .child(
                        Button::new("update-release")
                            .debug_selector(|| "update-release".into())
                            .label("Open release")
                            .small()
                            .ghost()
                            .on_click(move |_, _, cx| cx.open_url(&page)),
                    )
                    .child(div().flex_1())
                    .when(matches!(self.phase, Phase::Available), |row| {
                        row.child(
                            Button::new("update-skip")
                                .debug_selector(|| "update-skip".into())
                                .label("Skip this version")
                                .small()
                                .ghost()
                                .on_click(cx.listener(|this, _, w, cx| this.skip(w, cx))),
                        )
                    })
                    .child(
                        Button::new("update-later")
                            .debug_selector(|| "update-later".into())
                            .label(
                                if matches!(self.phase, Phase::Available | Phase::Ready(_)) {
                                    "Remind me later"
                                } else {
                                    "Close"
                                },
                            )
                            .small()
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    )
                    .when_some(action, |row, button| row.child(button)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_are_unicode_safe_and_progress_handles_unknown_totals() {
        let text = summary(&"更新".repeat(400));
        assert_eq!(text.chars().count(), 601);
        assert!(text.ends_with('…'));
        assert!(progress_label(5, None).contains("5 bytes"));
        assert!(progress_label(5, Some(10)).contains("50%"));
    }
}
