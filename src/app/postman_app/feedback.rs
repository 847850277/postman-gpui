use crate::{
    ui::theme::{metrics as m, LINE, MUTED, OK},
    updater::CURRENT_VERSION,
};
use gpui_kit::{
    component::{
        button::{Button, ButtonVariants},
        IconName, Sizable, WindowExt,
    },
    div,
    prelude::FluentBuilder,
    App, AppContext, ClipboardItem, Context, InteractiveElement, IntoElement, ParentElement,
    Render, Styled, Task, Window,
};
use std::{
    env::consts::{ARCH, OS},
    time::Duration,
};

#[cfg(test)]
mod tests;

const ISSUE_URL: &str = "https://github.com/847850277/postman-gpui/issues/new";
const IDEAS_URL: &str = "https://github.com/847850277/postman-gpui/discussions/new?category=ideas";

// The preview, clipboard and issue template share this allowlist. Keep it independent of app state.
fn system_info() -> String {
    format!("Version: {CURRENT_VERSION} · OS: {OS} · Arch: {ARCH}")
}

fn bug_report_url() -> String {
    let body = format!(
        "## What happened?\n\n\n\
         ## Steps to reproduce\n\n\n\
         ## Expected behavior\n\n\n\
         ## System info\n\n{}",
        system_info()
    );
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("labels", "bug")
        .append_pair("body", &body)
        .finish();
    format!("{ISSUE_URL}?{query}")
}

pub(super) fn open(window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    let feedback = cx.new(|_| Feedback { confirmation: None });
    window.open_dialog(cx, move |dialog, window, _| {
        let content = feedback.clone();
        dialog
            .title("Feedback on GitHub")
            .w(
                (window.rem_size() * 26.)
                    .min(window.viewport_size().width - window.rem_size() * 2.),
            )
            .close_button(true)
            .content(move |c, _, _| c.child(content.clone()))
            .on_ok(|_, _, _| false)
    });
}

struct Feedback {
    confirmation: Option<Task<()>>,
}

impl Feedback {
    fn copy_system_info(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(system_info()));
        // Replacing the task restarts the timeout after a second copy.
        self.confirmation = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |this, cx| {
                this.confirmation = None;
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Render for Feedback {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let link = |id: &'static str, label: &'static str| {
            Button::new(id)
                .debug_selector(move || id.into())
                .w_full()
                .icon(IconName::ExternalLink)
                .label(label)
        };
        let copied = self.confirmation.is_some();
        let (icon, label) = if copied {
            (IconName::Check, "Copied")
        } else {
            (IconName::Copy, "Copy system info")
        };
        div()
            .debug_selector(|| "feedback-dialog".into())
            .flex()
            .flex_col()
            .gap_2()
            .text_size(m::LABEL)
            .child(
                link("feedback-report-bug", "Report a bug")
                    .on_click(|_, _, cx| cx.open_url(&bug_report_url())),
            )
            .child(
                link("feedback-share-idea", "Share feedback / feature idea")
                    .on_click(|_, _, cx| cx.open_url(IDEAS_URL)),
            )
            .child(
                div()
                    .mt_1()
                    .pt_2()
                    .border_t_1()
                    .border_color(LINE.resolve(cx))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child("Included in bug reports")
                    .child(
                        Button::new("feedback-copy-system-info")
                            .debug_selector(|| "feedback-copy-system-info".into())
                            .small()
                            .ghost()
                            .icon(icon)
                            .label(label)
                            .when(copied, |b| b.text_color(OK.resolve(cx)))
                            .on_click(cx.listener(|this, _, _, cx| this.copy_system_info(cx))),
                    ),
            )
            .child(div().text_color(MUTED.resolve(cx)).child(system_info()))
    }
}
