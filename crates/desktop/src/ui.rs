//! The main window: first run, then the sessions sidebar and settings.

use gpui::{
    AnyElement, Context, Div, Entity, FontWeight, IntoElement, ParentElement, Render, SharedString,
    Stateful, StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::*, px, rgb,
};

use crate::app::{Link, OzApp, Page, Phase};
use crate::text_input::TextInput;
use crate::theme;

pub struct MainView {
    app: Entity<OzApp>,
    server_input: Entity<TextInput>,
    name_input: Entity<TextInput>,
    _observe: Subscription,
}

impl MainView {
    pub fn new(app: Entity<OzApp>, cx: &mut Context<Self>) -> MainView {
        let (server, hostname) = {
            let a = app.read(cx);
            (a.server_url.clone(), a.hostname.clone())
        };
        let server_input = cx.new(|cx| TextInput::new("https://gateway.example.test", &server, cx));
        let name_input = cx.new(|cx| TextInput::new("This computer", &hostname, cx));
        let observe = cx.observe(&app, |_, _, cx| cx.notify());
        MainView {
            app,
            server_input,
            name_input,
            _observe: observe,
        }
    }
}

fn button(id: &'static str, label: &str, primary: bool) -> Stateful<Div> {
    let base = div()
        .id(id)
        .px(px(14.))
        .py(px(8.))
        .rounded(px(6.))
        .text_size(px(14.))
        .cursor_pointer()
        .child(SharedString::from(label.to_owned()));
    if primary {
        base.bg(rgb(theme::ACCENT))
            .text_color(rgb(theme::ACCENT_TEXT))
            .hover(|s| s.opacity(0.9))
    } else {
        base.border_1()
            .border_color(rgb(theme::BORDER))
            .bg(rgb(theme::FIELD))
            .hover(|s| s.bg(rgb(theme::SIDEBAR)))
    }
}

fn heading(text: &str) -> Div {
    div()
        .text_size(px(22.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(SharedString::from(text.to_owned()))
}

fn para(text: &str) -> Div {
    div()
        .text_size(px(14.))
        .text_color(rgb(theme::MUTED))
        .child(SharedString::from(text.to_owned()))
}

fn error_line(error: Option<&String>) -> Option<Div> {
    error.map(|e| {
        div()
            .text_size(px(14.))
            .text_color(rgb(theme::DANGER))
            .child(SharedString::from(e.clone()))
    })
}

/// A centered column for one first-run step.
fn step() -> Div {
    div().flex().flex_col().gap(px(14.)).w(px(440.)).p(px(28.))
}

impl MainView {
    fn notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let text = self.app.read(cx).notice.clone()?;
        Some(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .px(px(16.))
                .py(px(10.))
                .bg(rgb(theme::NOTICE))
                .border_b_1()
                .border_color(rgb(theme::NOTICE_BORDER))
                .text_size(px(14.))
                .child(div().flex_1().child(SharedString::from(text)))
                .child(
                    button("dismiss-notice", "Dismiss", false).on_click(cx.listener(
                        |this, _, _, cx| this.app.update(cx, |app, cx| app.dismiss_notice(cx)),
                    )),
                )
                .into_any_element(),
        )
    }

    fn welcome(&self, cx: &mut Context<Self>) -> AnyElement {
        step()
            .child(heading("Welcome to Oz Desktop"))
            .child(para(
                "Oz Desktop pairs this computer with your Oz, like a mic in the room. \
                 Later versions record calls while you turn recording on, and send the audio \
                 only to the Oz you pair with.",
            ))
            .child(para(
                "You sign in with your browser. Nothing is recorded in this version.",
            ))
            .child(
                div()
                    .flex()
                    .child(button("get-started", "Get started", true).on_click(
                        cx.listener(|this, _, _, cx| this.app.update(cx, |app, cx| app.start(cx))),
                    )),
            )
            .into_any_element()
    }

    fn server(&self, cx: &mut Context<Self>) -> AnyElement {
        let error = self.app.read(cx).error.clone();
        step()
            .child(heading("Your Oz server"))
            .child(para(
                "The address of the Oz gateway you sign in at. If you run your own Oz, use its address.",
            ))
            .child(self.server_input.clone())
            .children(error_line(error.as_ref()))
            .child(
                div().flex().child(button("sign-in", "Sign in with your browser", true).on_click(
                    cx.listener(|this, _, _, cx| {
                        let server = this.server_input.read(cx).text().to_owned();
                        this.app.update(cx, |app, cx| app.sign_in(server, cx));
                    }),
                )),
            )
            .into_any_element()
    }

    fn signing_in(&self, cx: &mut Context<Self>) -> AnyElement {
        step()
            .child(heading("Finish signing in"))
            .child(para(
                "Your browser opened the Oz sign-in page. Sign in there and allow Oz Desktop \
                 to pair this computer. This window moves on by itself.",
            ))
            .child(
                div()
                    .flex()
                    .child(
                        button("cancel-sign-in", "Cancel", false).on_click(cx.listener(
                            |this, _, _, cx| this.app.update(cx, |app, cx| app.cancel_sign_in(cx)),
                        )),
                    ),
            )
            .into_any_element()
    }

    fn naming(&self, cx: &mut Context<Self>) -> AnyElement {
        let (error, hostname) = {
            let a = self.app.read(cx);
            (a.error.clone(), a.hostname.clone())
        };
        step()
            .child(heading("Name this computer"))
            .child(para(
                "This is the name people see in the Devices list in Oz.",
            ))
            .child(self.name_input.clone())
            .child(para(&format!("Host name: {hostname}")))
            .children(error_line(error.as_ref()))
            .child(
                div()
                    .flex()
                    .child(
                        button("pair", "Pair this computer", true).on_click(cx.listener(
                            |this, _, _, cx| {
                                let name = this.name_input.read(cx).text().to_owned();
                                this.app.update(cx, |app, cx| app.pair(name, cx));
                            },
                        )),
                    ),
            )
            .into_any_element()
    }

    fn pairing(&self) -> AnyElement {
        step()
            .child(heading("Pairing"))
            .child(para("Getting a device token from your Oz..."))
            .into_any_element()
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let app = self.app.read(cx);
        let status = match &app.link {
            Link::Checking => "Connecting...".to_owned(),
            Link::Online => "Connected".to_owned(),
            Link::Offline(_) => "Offline".to_owned(),
        };
        let page = app.page;
        div()
            .flex()
            .flex_col()
            .w(px(240.))
            .h_full()
            .bg(rgb(theme::SIDEBAR))
            .border_r_1()
            .border_color(rgb(theme::BORDER))
            .child(
                div()
                    .px(px(16.))
                    .pt(px(18.))
                    .pb(px(8.))
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::MUTED))
                    .child("SESSIONS"),
            )
            .child(
                div()
                    .id("sessions-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .px(px(16.))
                    .text_size(px(13.))
                    .text_color(rgb(theme::MUTED))
                    .child("No sessions yet."),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .p(px(16.))
                    .border_t_1()
                    .border_color(rgb(theme::BORDER))
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgb(theme::MUTED))
                            .child(SharedString::from(status)),
                    )
                    .child(
                        button(
                            "toggle-settings",
                            if page == Page::Settings {
                                "Back to sessions"
                            } else {
                                "Settings"
                            },
                            false,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let next = if page == Page::Settings {
                                Page::Sessions
                            } else {
                                Page::Settings
                            };
                            this.app.update(cx, |app, cx| app.show(next, cx));
                        })),
                    ),
            )
            .into_any_element()
    }

    fn sessions_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let app = self.app.read(cx);
        let offline = match &app.link {
            Link::Offline(reason) => Some(format!("Oz is not reachable right now: {reason}")),
            _ => None,
        };
        step()
            .child(heading("No sessions yet"))
            .child(para(
                "This computer is paired. Recording, sessions and meeting notes arrive in a later version.",
            ))
            .children(error_line(offline.as_ref()))
            .into_any_element()
    }

    fn settings_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let app = self.app.read(cx);
        let row = |label: &str, value: String| {
            div()
                .flex()
                .gap(px(12.))
                .text_size(px(14.))
                .child(
                    div()
                        .w(px(120.))
                        .text_color(rgb(theme::MUTED))
                        .child(SharedString::from(label.to_owned())),
                )
                .child(div().flex_1().child(SharedString::from(value)))
        };
        let section = |title: &str| {
            div()
                .pt(px(8.))
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme::MUTED))
                .child(SharedString::from(title.to_uppercase()))
        };
        let device = app.device.clone();
        let mut col = step().w(px(520.)).child(heading("Settings"));
        if let Some(d) = &device {
            col = col
                .child(section("Account"))
                .child(row("Runtime", d.runtime_id.clone()))
                .child(row("Server", app.server_url.clone()))
                .child(section("This computer"))
                .child(row("Name", d.name.clone()))
                .child(row("Host name", d.hostname.clone()))
                .child(row(
                    "Device id",
                    d.device_id
                        .clone()
                        .unwrap_or_else(|| "Not reported yet".to_owned()),
                ))
                .child(row("Device URL", d.device_base_url.clone()))
                .child(
                    div().flex().pt(px(4.)).child(
                        button("unpair", "Unpair this computer", false)
                            .text_color(rgb(theme::DANGER))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.app.update(cx, |app, cx| app.unpair(cx))
                            })),
                    ),
                )
                .child(para(
                    "Unpairing removes the device token from this computer's keychain. \
                     Remove the device in Oz's Devices list to revoke it on the server too.",
                ));
        }
        col.child(section("About"))
            .child(row(
                "Version",
                format!("Oz Desktop {}", desktop_core::VERSION),
            ))
            .child(row("Settings file", app.config_path()))
            .child(row(
                "Tray",
                if app.has_tray() {
                    "Shown. Closing this window keeps Oz Desktop running there.".to_owned()
                } else {
                    "Not available on this desktop. Closing this window quits.".to_owned()
                },
            ))
            .into_any_element()
    }
}

impl Render for MainView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (phase, page) = {
            let a = self.app.read(cx);
            (a.phase, a.page)
        };
        let body = match phase {
            Phase::Welcome => self.welcome(cx),
            Phase::Server => self.server(cx),
            Phase::SigningIn => self.signing_in(cx),
            Phase::Naming => self.naming(cx),
            Phase::Pairing => self.pairing(),
            Phase::Home => {
                let content = match page {
                    Page::Sessions => self.sessions_page(cx),
                    Page::Settings => self.settings_page(cx),
                };
                div()
                    .flex()
                    .size_full()
                    .child(self.sidebar(cx))
                    .child(
                        div()
                            .id("content")
                            .flex_1()
                            .overflow_y_scroll()
                            .child(content),
                    )
                    .into_any_element()
            }
        };
        let centered = phase != Phase::Home;
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(theme::BACKGROUND))
            .text_color(rgb(theme::TEXT))
            .children(self.notice(cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .when(centered, |d| d.items_center().justify_center())
                    .child(body),
            )
    }
}
