//! The main window: first run, then the sessions sidebar and settings.

use gpui::{
    AnyElement, Context, Div, Entity, FontWeight, IntoElement, ParentElement, Render, SharedString,
    Stateful, StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::*, px, rgb,
    rgba, svg,
};

use crate::app::{Link, OzApp, Page, Phase};
use crate::assets;
use crate::recording::RecordError;
use crate::text_input::TextInput;
use crate::theme;
use crate::titlebar::{self, TitleBar};
use desktop_core::capture::StreamKind;
use desktop_core::stream::DraftLine;

pub struct MainView {
    app: Entity<OzApp>,
    titlebar: Entity<TitleBar>,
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
        let titlebar = cx.new(|_| TitleBar::new("Oz Desktop"));
        let server_input = cx.new(|cx| TextInput::new("https://gateway.example.test", &server, cx));
        let name_input = cx.new(|cx| TextInput::new("This computer", &hostname, cx));
        let observe = cx.observe(&app, |_, _, cx| cx.notify());
        MainView {
            app,
            titlebar,
            server_input,
            name_input,
            _observe: observe,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Violet: the one main action on a screen.
    Primary,
    /// Lavender on Ink: a strong action that is not Oz's, such as Stop.
    Strong,
    /// An outlined, neutral action.
    Secondary,
}

fn button(id: &'static str, label: &str, kind: Kind) -> Stateful<Div> {
    let base = div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .px(px(16.))
        .h(px(36.))
        .rounded(px(8.))
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .child(SharedString::from(label.to_owned()));
    match kind {
        Kind::Primary => base
            .bg(rgb(theme::VIOLET))
            .text_color(rgb(theme::INK))
            .hover(|s| s.opacity(0.9)),
        Kind::Strong => base
            .bg(rgb(theme::LAVENDER))
            .text_color(rgb(theme::INK))
            .hover(|s| s.opacity(0.9)),
        Kind::Secondary => base
            .border_1()
            .border_color(rgb(theme::INK_LINE))
            .text_color(rgb(theme::TEXT))
            .hover(|s| s.bg(rgb(theme::INK_RAISED))),
    }
}

fn heading(text: &str) -> Div {
    div()
        .font_family(theme::DISPLAY)
        .text_size(px(28.))
        .line_height(px(34.))
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(theme::LAVENDER))
        .child(SharedString::from(text.to_owned()))
}

fn para(text: &str) -> Div {
    div()
        .text_size(px(14.))
        .line_height(px(22.))
        .text_color(rgb(theme::LILAC))
        .child(SharedString::from(text.to_owned()))
}

/// A line in a meaning color: pink for an error, amber for something still open.
fn tinted(text: &str, color: u32) -> Div {
    div()
        .text_size(px(14.))
        .line_height(px(22.))
        .text_color(rgb(color))
        .child(SharedString::from(text.to_owned()))
}

fn error_line(error: Option<&String>) -> Option<Div> {
    error.map(|e| tinted(e, theme::PINK))
}

/// Small uppercase group label, as in the docs sidebar.
fn label(text: &str) -> Div {
    div()
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme::LILAC_DIM))
        .child(SharedString::from(text.to_uppercase()))
}

fn dot(color: u32) -> Div {
    div().flex_none().size(px(8.)).rounded_full().bg(rgb(color))
}

/// A filled tag: Ink text on the color that carries the meaning.
fn pill(text: &str, color: u32) -> Div {
    div()
        .flex_none()
        .px(px(8.))
        .py(px(1.))
        .rounded_full()
        .bg(rgb(color))
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme::INK))
        .child(SharedString::from(text.to_owned()))
}

fn mono(text: impl Into<SharedString>) -> Div {
    div().font_family(theme::MONO).child(text.into())
}

/// A raised card with a hairline all round.
fn card() -> Div {
    div()
        .flex()
        .flex_col()
        .rounded(px(12.))
        .border_1()
        .border_color(rgb(theme::INK_LINE))
        .bg(rgb(theme::INK_RAISED))
}

/// Meter steps: the bar moves in 5% steps, so it reads as a level, not a
/// moving waveform.
const METER_STEPS: f32 = 20.0;

/// A labelled level bar, 0..=1. Plain and static: a track and a fill.
fn meter(label: &str, level: f32) -> Div {
    let level = (level.clamp(0.0, 1.0) * METER_STEPS).round() / METER_STEPS;
    div()
        .flex()
        .items_center()
        .gap(px(16.))
        .text_size(px(13.))
        .child(
            div()
                .w(px(96.))
                .flex_none()
                .text_color(rgb(theme::LILAC))
                .child(SharedString::from(label.to_owned())),
        )
        .child(
            div()
                .flex_1()
                .h(px(6.))
                .rounded_full()
                .bg(rgb(theme::INK_LINE))
                .child(
                    div()
                        .h_full()
                        .rounded_full()
                        .w(gpui::relative(level))
                        .bg(rgb(theme::LILAC)),
                ),
        )
}

/// Lines of the live transcript shown at once, newest last.
const TRANSCRIPT_SHOWN: usize = 12;

/// The live transcript from the stream drafts. Mic lines are the member,
/// system lines are the other side of the call.
fn transcript(lines: &[DraftLine], note: Option<&String>) -> Div {
    let mut list = card()
        .gap(px(10.))
        .p(px(16.))
        .text_size(px(14.))
        .line_height(px(22.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(label("Live transcript"))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(theme::LILAC_DIM))
                        .child("A draft. Oz keeps its own."),
                ),
        );
    if lines.is_empty() && note.is_none() {
        list = list.child(para("Waiting for the first words."));
    }
    let skip = lines.len().saturating_sub(TRANSCRIPT_SHOWN);
    for l in &lines[skip..] {
        let who = match l.kind {
            StreamKind::Mic => "You",
            StreamKind::System => "Call",
        };
        list = list.child(
            div()
                .flex()
                .gap(px(12.))
                .child(
                    div()
                        .w(px(36.))
                        .flex_none()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(theme::LILAC_DIM))
                        .child(who),
                )
                .child(
                    div()
                        .flex_1()
                        .text_color(rgb(if l.is_final {
                            theme::TEXT
                        } else {
                            theme::LILAC_DIM
                        }))
                        .child(SharedString::from(l.text.clone())),
                ),
        );
    }
    list.children(note.map(|n| para(n)))
}

/// Why recording did not start, with a way to the system setting.
fn record_error(e: RecordError, cx: &mut Context<MainView>) -> Div {
    let mut row = div().flex().gap(px(10.));
    if let Some(url) = e.settings {
        row = row.child(
            button("open-settings", "Open System Settings", Kind::Secondary).on_click(
                move |_, _, _| {
                    if let Err(err) = open::that_detached(url) {
                        log::warn!("system settings did not open: {err}");
                    }
                },
            ),
        );
    }
    row = row.child(
        button("dismiss-record-error", "Dismiss", Kind::Secondary).on_click(cx.listener(
            |this, _, _, cx| this.app.update(cx, |app, cx| app.dismiss_record_error(cx)),
        )),
    );
    card()
        .gap(px(12.))
        .p(px(16.))
        .border_color(rgb(theme::PINK))
        .child(tinted(&e.message, theme::PINK))
        .child(row)
}

/// A column for one first-run step.
fn step() -> Div {
    div().flex().flex_col().gap(px(16.)).w(px(460.)).p(px(32.))
}

/// "Step 1 of 3" over a first-run heading.
fn step_marker(n: usize) -> Div {
    div()
        .font_family(theme::MONO)
        .text_size(px(12.))
        .text_color(rgb(theme::LILAC_DIM))
        .child(SharedString::from(format!("Step {n} of 3")))
}

fn actions() -> Div {
    div().flex().gap(px(10.)).pt(px(8.))
}

impl MainView {
    fn notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let text = self.app.read(cx).notice.clone()?;
        Some(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(16.))
                .px(px(16.))
                .py(px(10.))
                .bg(rgb(theme::INK_RAISED))
                .border_b_1()
                .border_color(rgb(theme::INK_LINE))
                .text_size(px(13.))
                .line_height(px(20.))
                .child(div().flex_1().child(SharedString::from(text)))
                .child(
                    button("dismiss-notice", "Dismiss", Kind::Secondary).on_click(cx.listener(
                        |this, _, _, cx| this.app.update(cx, |app, cx| app.dismiss_notice(cx)),
                    )),
                )
                .into_any_element(),
        )
    }

    fn welcome(&self, cx: &mut Context<Self>) -> AnyElement {
        step()
            .child(
                svg()
                    .path(assets::OZ)
                    .w(px(64.))
                    .h(px(48.))
                    .mb(px(8.))
                    .text_color(rgb(theme::VIOLET)),
            )
            .child(heading("Welcome to Oz Desktop"))
            .child(para(
                "Oz Desktop pairs this computer with your Oz, like a mic in the room. \
                 It records calls only while you turn recording on, and sends the audio \
                 only to the Oz you pair with.",
            ))
            .child(para("You sign in with your browser."))
            .child(actions().child(
                button("get-started", "Get started", Kind::Primary).on_click(
                    cx.listener(|this, _, _, cx| this.app.update(cx, |app, cx| app.start(cx))),
                ),
            ))
            .into_any_element()
    }

    fn server(&self, cx: &mut Context<Self>) -> AnyElement {
        let error = self.app.read(cx).error.clone();
        step()
            .child(step_marker(1))
            .child(heading("Your Oz server"))
            .child(para(
                "The address of the Oz gateway you sign in at. If you run your own Oz, use its address.",
            ))
            .child(self.server_input.clone())
            .children(error_line(error.as_ref()))
            .child(
                actions().child(
                    button("sign-in", "Sign in with your browser", Kind::Primary).on_click(
                        cx.listener(|this, _, _, cx| {
                            let server = this.server_input.read(cx).text().to_owned();
                            this.app.update(cx, |app, cx| app.sign_in(server, cx));
                        }),
                    ),
                ),
            )
            .into_any_element()
    }

    fn signing_in(&self, cx: &mut Context<Self>) -> AnyElement {
        step()
            .child(step_marker(2))
            .child(heading("Finish signing in"))
            .child(para(
                "Your browser opened the Oz sign-in page. Sign in there and allow Oz Desktop \
                 to pair this computer. This window moves on by itself.",
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(dot(theme::AMBER))
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgb(theme::LILAC))
                            .child("Waiting for the browser"),
                    ),
            )
            .child(actions().child(
                button("cancel-sign-in", "Cancel", Kind::Secondary).on_click(cx.listener(
                    |this, _, _, cx| this.app.update(cx, |app, cx| app.cancel_sign_in(cx)),
                )),
            ))
            .into_any_element()
    }

    fn naming(&self, cx: &mut Context<Self>) -> AnyElement {
        let (error, hostname) = {
            let a = self.app.read(cx);
            (a.error.clone(), a.hostname.clone())
        };
        step()
            .child(step_marker(3))
            .child(heading("Name this computer"))
            .child(para(
                "This is the name people see in the Devices list in Oz.",
            ))
            .child(self.name_input.clone())
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .text_size(px(13.))
                    .text_color(rgb(theme::LILAC_DIM))
                    .child("Host name")
                    .child(mono(hostname).text_color(rgb(theme::LILAC))),
            )
            .children(error_line(error.as_ref()))
            .child(actions().child(
                button("pair", "Pair this computer", Kind::Primary).on_click(cx.listener(
                    |this, _, _, cx| {
                        let name = this.name_input.read(cx).text().to_owned();
                        this.app.update(cx, |app, cx| app.pair(name, cx));
                    },
                )),
            ))
            .into_any_element()
    }

    fn pairing(&self) -> AnyElement {
        step()
            .child(step_marker(3))
            .child(heading("Pairing"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(dot(theme::AMBER))
                    .child(para("Getting a device token from your Oz.")),
            )
            .into_any_element()
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let app = self.app.read(cx);
        let (link_color, link_text) = match &app.link {
            Link::Checking => (theme::AMBER, "Connecting"),
            Link::Online => (theme::TEAL, "Connected"),
            Link::Offline(_) => (theme::PINK, "Offline"),
        };
        let queue_color = if app.waiting > 0 {
            theme::AMBER
        } else {
            theme::TEAL
        };
        let queue_text = crate::uploads::queue_line(app.waiting);
        let page = app.page;
        let rows = app.sessions.clone();
        let count = rows.len();
        let list = if rows.is_empty() {
            div()
                .px(px(8.))
                .text_size(px(13.))
                .text_color(rgb(theme::LILAC_DIM))
                .child("No sessions yet.")
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(rows.into_iter().map(|r| {
                    let status = match r.status {
                        "Recording" => pill(r.status, theme::VIOLET),
                        "Uploading" => pill(r.status, theme::AMBER),
                        _ => pill(r.status, theme::TEAL),
                    };
                    div()
                        .id(SharedString::from(format!("session-{}", r.id)))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(8.))
                        .hover(|s| s.bg(rgb(theme::INK_RAISED)))
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(theme::TEXT))
                                .truncate()
                                .child(SharedString::from(r.title)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    mono(r.length)
                                        .text_size(px(12.))
                                        .text_color(rgb(theme::LILAC)),
                                )
                                .child(status),
                        )
                }))
                .into_any_element()
        };
        let status_line = |color: u32, text: String| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .text_size(px(13.))
                .text_color(rgb(theme::LILAC))
                .child(dot(color))
                .child(SharedString::from(text))
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(248.))
            .h_full()
            .border_r_1()
            .border_color(rgb(theme::INK_LINE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(18.))
                    .pt(px(20.))
                    .pb(px(10.))
                    .child(label("Sessions"))
                    .child(
                        mono(count.to_string())
                            .text_size(px(11.))
                            .text_color(rgb(theme::LILAC_DIM)),
                    ),
            )
            .child(
                div()
                    .id("sessions-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .px(px(8.))
                    .child(list),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .p(px(16.))
                    .border_t_1()
                    .border_color(rgb(theme::INK_LINE))
                    .child(status_line(link_color, link_text.to_owned()))
                    .child(status_line(queue_color, queue_text))
                    .child(
                        button(
                            "toggle-settings",
                            if page == Page::Settings {
                                "Back to sessions"
                            } else {
                                "Settings"
                            },
                            Kind::Secondary,
                        )
                        .mt(px(4.))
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
        let error = app.record_error.clone();
        let upload_problem = app
            .upload_problem
            .clone()
            .filter(|_| app.waiting > 0)
            .map(|p| format!("{} chunks wait to upload: {p}", app.waiting));
        let Some(rec) = app.recording.as_ref() else {
            return page()
                .child(heading("Record a call"))
                .child(para(
                    "Turn recording on when a call starts. Oz Desktop records your microphone \
                     and the call audio as two streams, keeps them on this computer and sends \
                     them to your Oz.",
                ))
                .children(error.map(|e| record_error(e, cx)))
                .children(error_line(offline.as_ref()))
                .children(upload_problem.map(|p| tinted(&p, theme::AMBER)))
                .child(actions().child(
                    button("record", "Start recording", Kind::Primary).on_click(cx.listener(
                        |this, _, _, cx| this.app.update(cx, |app, cx| app.toggle_recording(cx)),
                    )),
                ))
                .into_any_element();
        };
        let st = &rec.status;
        let paused = st.paused.map(|_| {
            "Recording is paused: less than 0.5 GB is free on disk. It goes on by itself once \
             1 GB is free. Nothing recorded so far is removed."
                .to_owned()
        });
        page()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(dot(theme::VIOLET))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(theme::LILAC))
                            .child(if st.paused.is_some() {
                                "Recording paused"
                            } else {
                                "Recording"
                            }),
                    ),
            )
            .child(
                mono(desktop_core::time::clock(st.elapsed_ms))
                    .text_size(px(44.))
                    .line_height(px(52.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(theme::LAVENDER)),
            )
            .child(
                card()
                    .gap(px(14.))
                    .p(px(16.))
                    .child(meter("Microphone", rec.meters[0]))
                    .child(meter("Call audio", rec.meters[1])),
            )
            .children(paused.map(|p| tinted(&p, theme::AMBER)))
            .children(st.problems.iter().map(|p| para(p)))
            .children(error_line(offline.as_ref()))
            .child(
                actions().child(button("stop", "Stop recording", Kind::Strong).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.app.update(cx, |app, cx| app.toggle_recording(cx))
                    }),
                )),
            )
            .child(transcript(&rec.transcript, rec.stream_note.as_ref()))
            .into_any_element()
    }

    /// The consent reminder, shown on every start. It dims everything under
    /// the title bar, so the window can still be moved and closed.
    fn consent(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        titlebar::round_bottom_like_window(
            div()
                .absolute()
                .top(titlebar::HEIGHT)
                .bottom_0()
                .left_0()
                .right_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x150d18c0)),
            window,
        )
        .child(
            card()
                .gap(px(16.))
                .w(px(440.))
                .p(px(28.))
                .rounded(px(16.))
                .child(heading("Tell everyone on the call"))
                .child(para(
                    "Everyone on this call will be recorded and transcribed by Oz. \
                     Tell them before you start.",
                ))
                .child(
                    actions()
                        .child(
                            button("consent-start", "Start recording", Kind::Primary).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.app.update(cx, |app, cx| app.start_recording(cx))
                                }),
                            ),
                        )
                        .child(
                            button("consent-cancel", "Cancel", Kind::Secondary).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.app.update(cx, |app, cx| app.cancel_consent(cx))
                                }),
                            ),
                        ),
                ),
        )
        .into_any_element()
    }

    fn settings_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let app = self.app.read(cx);
        let field = |label: &str, value: String, is_mono: bool| {
            let mut v = div()
                .flex_1()
                .min_w_0()
                .text_color(rgb(theme::TEXT))
                .child(SharedString::from(value));
            if is_mono {
                v = v.font_family(theme::MONO).text_size(px(12.));
            }
            div()
                .flex()
                .items_center()
                .gap(px(16.))
                .px(px(16.))
                .py(px(10.))
                .text_size(px(13.))
                .child(
                    div()
                        .w(px(120.))
                        .flex_none()
                        .text_color(rgb(theme::LILAC))
                        .child(SharedString::from(label.to_owned())),
                )
                .child(v)
        };
        let group = |title: &str, fields: Vec<Div>| {
            let n = fields.len();
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(label(title))
                .child(
                    card().children(fields.into_iter().enumerate().map(|(i, f)| {
                        f.when(i + 1 < n, |f| {
                            f.border_b_1().border_color(rgb(theme::INK_LINE))
                        })
                    })),
                )
        };
        let device = app.device.clone();
        let mut col = page().child(heading("Settings"));
        if let Some(d) = &device {
            col = col
                .child(group(
                    "Account",
                    vec![
                        field("Runtime", d.runtime_id.clone(), true),
                        field("Server", app.server_url.clone(), true),
                    ],
                ))
                .child(group(
                    "This computer",
                    vec![
                        field("Name", d.name.clone(), false),
                        field("Host name", d.hostname.clone(), true),
                        field(
                            "Device id",
                            d.device_id
                                .clone()
                                .unwrap_or_else(|| "Not reported yet".to_owned()),
                            d.device_id.is_some(),
                        ),
                        field("Device URL", d.device_base_url.clone(), true),
                    ],
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .child(para(
                            "Unpairing removes the device token from this computer's keychain. \
                             Remove the device in Oz's Devices list to revoke it on the server too.",
                        ))
                        .child(
                            div().flex().child(
                                button("unpair", "Unpair this computer", Kind::Secondary)
                                    .text_color(rgb(theme::PINK))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.app.update(cx, |app, cx| app.unpair(cx))
                                    })),
                            ),
                        ),
                );
        }
        col.child(group(
            "About",
            vec![
                field(
                    "Version",
                    format!("Oz Desktop {}", desktop_core::VERSION),
                    false,
                ),
                field("Settings file", app.config_path(), true),
                field(
                    "Recordings",
                    app.services.spool.root().display().to_string(),
                    true,
                ),
                field(
                    "Tray",
                    if app.has_tray() {
                        "Shown. Closing this window keeps Oz Desktop running there.".to_owned()
                    } else {
                        "Not available on this desktop. Closing this window quits.".to_owned()
                    },
                    false,
                ),
            ],
        ))
        .into_any_element()
    }
}

/// A column for a page in the main area.
fn page() -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(20.))
        .w_full()
        .max_w(px(680.))
        .mx_auto()
        .px(px(40.))
        .py(px(36.))
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (phase, page, consent) = {
            let a = self.app.read(cx);
            (a.phase, a.page, a.consent)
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
                            .min_w_0()
                            .overflow_y_scroll()
                            .child(content),
                    )
                    .into_any_element()
            }
        };
        let centered = phase != Phase::Home;
        let overlay = (consent && phase == Phase::Home).then(|| self.consent(window, cx));
        let content = div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .font_family(theme::UI)
            .text_color(rgb(theme::TEXT))
            .child(self.titlebar.clone())
            .children(self.notice(cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .when(centered, |d| d.items_center().justify_center())
                    .child(body),
            )
            .children(overlay);
        titlebar::frame(content, window)
    }
}
