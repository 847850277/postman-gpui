use super::{navigation::AppRoute, PostmanApp};
use crate::{
    app::{NewRequest, ToggleShortcutHelp},
    ui::{
        components::kit_controls,
        theme::{metrics as m, ACCENT, ACCENT_SOFT, BG, LINE, MUTED, SIDEBAR, SUBTEXT, TEXT},
    },
};
use gpui_kit::{
    assets::IconName,
    component::{
        button::{Button, ButtonVariants},
        Icon, Sizable, TitleBar,
    },
};
use gpui_kit::{
    div, prelude::FluentBuilder, App, Context, InteractiveElement, IntoElement, ParentElement,
    Styled, Window,
};

fn rail_button(
    id: &'static str,
    label: &'static str,
    icon: IconName,
    selected: bool,
    cx: &App,
) -> Button {
    Button::new(id)
        .ghost()
        .debug_selector(move || id.into())
        .accessibility_label(label)
        .toggled(selected)
        .w_full()
        .h(gpui_kit::rems(3.5))
        .p_1()
        .bg(if selected { ACCENT_SOFT } else { SIDEBAR }.resolve(cx))
        .text_color(if selected { ACCENT } else { MUTED }.resolve(cx))
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .child(Icon::new(icon).size(m::ICON))
                .child(div().text_size(m::CAPTION).child(label)),
        )
}

impl PostmanApp {
    pub(super) fn render_top_header(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .debug_selector(|| "top-header".into())
            .flex_none()
            .child(
                TitleBar::new()
                    .h(m::TITLEBAR)
                    .bg(BG.resolve(cx))
                    .border_color(LINE.resolve(cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(m::BODY)
                            .text_color(TEXT.resolve(cx))
                            .child(div().font_weight(m::SEMIBOLD).child("Postman"))
                            .child(
                                div()
                                    .px_1()
                                    .border_1()
                                    .border_color(LINE.resolve(cx))
                                    .rounded_sm()
                                    .text_size(m::CAPTION)
                                    .text_color(SUBTEXT.resolve(cx))
                                    .child("GPUI"),
                            )
                            .child(
                                div()
                                    .ml_3()
                                    .pl_4()
                                    .border_l_1()
                                    .border_color(LINE.resolve(cx))
                                    .text_size(m::LABEL)
                                    .text_color(MUTED.resolve(cx))
                                    .child(self.route.label()),
                            ),
                    )
                    .child(div().mr_3().child(self.render_global_search(window, cx))),
            )
    }

    pub(super) fn render_left_rail(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // Keep every navigation/HTTP tool reachable at the Flow editor's 600px minimum height.
        let item_height =
            gpui_kit::rems(if window.viewport_size().height / window.rem_size() < 40. {
                3.
            } else {
                3.5
            });
        div()
            .id("left-rail")
            .debug_selector(|| "left-rail".into())
            .w(m::RAIL)
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .gap_1()
            .p_2()
            .bg(SIDEBAR.resolve(cx))
            .border_r_1()
            .border_color(LINE.resolve(cx))
            .children(
                [
                    (AppRoute::Home, "nav-home", "Home", IconName::House),
                    (AppRoute::Http, "nav-http", "HTTP", IconName::Terminal),
                    (AppRoute::Flows, "nav-flows", "Flows", IconName::Workflow),
                ]
                .into_iter()
                .map(|(route, id, label, icon)| {
                    rail_button(id, label, icon, self.route == route, cx)
                        .h(item_height)
                        .on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.navigate(route, window, cx)
                            }),
                        )
                }),
            )
            .when(self.route == AppRoute::Http, |rail| {
                rail.child(
                    div()
                        .w_6()
                        .my_2()
                        .border_t_1()
                        .border_color(LINE.resolve(cx)),
                )
                .child(
                    kit_controls::icon_button("rail-new-request", IconName::Plus, "New request")
                        .debug_selector(|| "rail-new-request".into())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.new_request_command(&NewRequest, window, cx)
                        })),
                )
                .child(
                    gpui_kit::base::Button::new("rail-import")
                        .debug_selector(|| "rail-import".into())
                        .accessibility_label("Import cURL")
                        .track_focus(&self.curl_import_focus)
                        .w_full()
                        .h(item_height)
                        .p_1()
                        .rounded(m::RADIUS)
                        .bg(SIDEBAR.resolve(cx))
                        .text_color(MUTED.resolve(cx))
                        .hover(|s| s.bg(ACCENT_SOFT.resolve(cx)))
                        .focus_visible(|s| s.border_1().border_color(ACCENT.resolve(cx)))
                        .child(
                            div()
                                .size_full()
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap_1()
                                .child(Icon::new(IconName::Download).size(m::ICON))
                                .child(div().text_size(m::CAPTION).child("Import")),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.curl_import_focus.focus(window, cx);
                            this.request_workspace
                                .update(cx, |workspace, cx| workspace.open_curl_import(window, cx));
                        })),
                )
                .child(
                    rail_button(
                        "rail-history",
                        "History",
                        IconName::RotateCcw,
                        self.active_tool == Some(super::ToolDialog::History),
                        cx,
                    )
                    .h(item_height)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_finder(super::FinderKind::History, window, cx);
                    })),
                )
                .child(
                    rail_button("rail-search", "Search", IconName::Search, false, cx)
                        .h(item_height)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.begin_global_search_focus(window, cx)
                        })),
                )
                .child(
                    gpui_kit::base::Button::new("cookie-jar-trigger")
                        .debug_selector(|| "cookie-jar-trigger".into())
                        .accessibility_label("Cookies")
                        .track_focus(&self.cookie_trigger_focus)
                        .key_context("OverlayTrigger")
                        .w_full()
                        .h(item_height)
                        .p_1()
                        .rounded(m::RADIUS)
                        .bg(if self.cookie_jar_open {
                            ACCENT_SOFT
                        } else {
                            SIDEBAR
                        }
                        .resolve(cx))
                        .text_color(MUTED.resolve(cx))
                        .hover(|style| style.bg(ACCENT_SOFT.resolve(cx)))
                        .focus_visible(|style| style.border_1().border_color(ACCENT.resolve(cx)))
                        .child(
                            div()
                                .size_full()
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap_1()
                                .child(Icon::new(IconName::Cookie).size(m::ICON))
                                .child(div().text_size(m::CAPTION).child("Cookies")),
                        )
                        .on_click(
                            cx.listener(|this, _, window, cx| this.toggle_cookie_jar(window, cx)),
                        ),
                )
            })
            .child(div().flex_1().min_h_0())
            .child(
                crate::app::appearance::button("appearance-toggle", cx)
                    .debug_selector(|| "appearance-toggle".into()),
            )
            .child(
                div()
                    .w_6()
                    .my_2()
                    .border_t_1()
                    .border_color(LINE.resolve(cx)),
            )
            .child(
                kit_controls::icon_button(
                    "shortcut-help-button",
                    IconName::Keyboard,
                    "Keyboard shortcuts",
                )
                .debug_selector(|| "shortcut-help-button".into())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_shortcut_help(&ToggleShortcutHelp, window, cx)
                })),
            )
    }

    pub(super) fn render_status_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let model = self.view_model.read(cx);
        let running = model.tabs().iter().filter(|tab| tab.is_sending()).count();
        let status = if model.saving_request().is_some() {
            "Saving request…".into()
        } else if let Some(error) = model.documents_error() {
            error.to_owned()
        } else if running > 0 {
            format!("Sending {running} request(s)…")
        } else {
            match self.route {
                AppRoute::Home => "Ready when you are",
                AppRoute::Http => match model.active_request() {
                    Some(r) if r.is_dirty() => "Unsaved changes",
                    Some(r) if r.saved_document_id().is_some() => "All changes saved",
                    _ => "Ready when you are",
                },
                AppRoute::Flows => "Flow files · Save to keep changes",
            }
            .into()
        };
        div()
            .debug_selector(|| "status-bar".into())
            .h(m::STATUSBAR)
            .flex_none()
            .px_3()
            .flex()
            .items_center()
            .gap_3()
            .border_t_1()
            .border_color(LINE.resolve(cx))
            .bg(BG.resolve(cx))
            .text_size(m::CAPTION)
            .text_color(MUTED.resolve(cx))
            .child(div().min_w_0().truncate().child(status))
            .when_some(
                crate::app::appearance::Appearance::error(cx)
                    .or_else(|| crate::app::http_layout::HttpLayoutPreferences::error(cx))
                    .map(str::to_owned),
                |bar, error| {
                    bar.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(crate::ui::theme::ERROR.resolve(cx))
                            .child(error),
                    )
                },
            )
            .child(div().flex_1())
            .when(self.route == AppRoute::Http, |bar| {
                bar.child(div().flex_none().child("⌘/Ctrl ↵  Send request"))
            })
            .child(
                Button::new("feedback-button")
                    .debug_selector(|| "feedback-button".into())
                    .label("Feedback")
                    .xsmall()
                    .ghost()
                    .on_click(|_, window, cx| super::feedback::open(window, cx)),
            )
            .child(super::updates::Updates::button(&self.updates, cx))
    }
}
