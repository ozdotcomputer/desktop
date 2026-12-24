//! The record toggle: the consent reminder, starting and stopping the
//! recorder, and the status the window and tray show while it runs.

use std::time::{Duration, SystemTime};

use desktop_core::capture::{self, CaptureError, Source, StreamKind};
use desktop_core::recorder::{Options, Recorder, StartError, Status};
use desktop_core::spool::{EndReason, PieceState, SessionMeta, Spool};
use desktop_core::stream::{self, DraftLine, StreamEvent};
use desktop_core::time::unix_ms;
use gpui::{Context, Task};

use crate::app::OzApp;

/// How often the window and tray refresh while recording.
const TICK: Duration = Duration::from_millis(100);

/// Draft lines kept on screen.
const TRANSCRIPT_LINES: usize = 200;

/// A recording in progress.
pub struct Recording {
    recorder: Option<Recorder>,
    pub status: Status,
    /// The levels the meters show: the status levels, eased so the bars
    /// drift instead of jumping on every tick.
    pub meters: [f32; 2],
    /// Draft lines from the stream sockets, oldest first. Display only.
    pub transcript: Vec<DraftLine>,
    /// Why there is no live transcript, when there is none.
    pub stream_note: Option<String>,
    _stream_events: Option<Task<()>>,
}

/// Adds a draft line. It replaces the same stream's interim lines over the
/// same time, and a final line for exactly the same span; other lines stay.
pub fn add_draft(lines: &mut Vec<DraftLine>, d: DraftLine) {
    let overlaps = |l: &DraftLine| l.start_ms < d.end_ms && d.start_ms < l.end_ms;
    lines.retain(|l| {
        l.kind != d.kind
            || if l.is_final {
                (l.start_ms, l.end_ms) != (d.start_ms, d.end_ms)
            } else {
                !overlaps(l)
            }
    });
    let at = lines.partition_point(|l| l.start_ms <= d.start_ms);
    lines.insert(at, d);
    if lines.len() > TRANSCRIPT_LINES {
        lines.drain(..lines.len() - TRANSCRIPT_LINES);
    }
}

impl Recording {
    /// Stops the recorder and ends the session.
    pub fn finish(mut self, reason: EndReason) -> std::io::Result<Option<SessionMeta>> {
        self.recorder.take().map(|r| r.stop(reason)).transpose()
    }
}

/// Why recording could not start, and where to fix it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordError {
    pub message: String,
    /// Opens the system setting that grants the missing permission.
    pub settings: Option<&'static str>,
}

impl From<CaptureError> for RecordError {
    fn from(e: CaptureError) -> RecordError {
        let settings = match &e {
            CaptureError::Permission { settings, .. } => *settings,
            CaptureError::Unavailable(_) => None,
        };
        RecordError {
            message: e.to_string(),
            settings,
        }
    }
}

/// One session in the sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRow {
    pub id: String,
    pub title: String,
    pub length: String,
    pub status: &'static str,
}

/// Sessions on disk, newest first.
pub fn session_rows(spool: &Spool, recording: Option<&str>) -> Vec<SessionRow> {
    let sessions = spool.sessions().unwrap_or_else(|e| {
        log::warn!("sessions not readable: {e}");
        Vec::new()
    });
    let now = unix_ms(SystemTime::now());
    let mut rows: Vec<SessionRow> = sessions
        .iter()
        .map(|s| {
            let m = &s.meta;
            let live = recording == Some(m.id.as_str());
            let end = m
                .ended_at_ms
                .unwrap_or(if live { now } else { m.started_at_ms });
            let waiting = s
                .pieces()
                .map(|ps| ps.iter().any(|p| p.meta.state != PieceState::Accepted))
                .unwrap_or(false);
            SessionRow {
                id: m.id.clone(),
                title: desktop_core::time::local_label(m.started_at_ms),
                length: desktop_core::time::clock(end - m.started_at_ms),
                status: if live {
                    "Recording"
                } else if waiting {
                    "Uploading"
                } else {
                    "Sent"
                },
            }
        })
        .collect();
    rows.reverse();
    rows
}

/// Share of the gap to the new level the meter closes per tick: about two
/// thirds of the way in half a second.
const METER_EASE: f32 = 0.2;

/// Moves a meter toward `level` by a fixed share per tick.
pub fn ease(shown: f32, level: f32) -> f32 {
    shown + (level.clamp(0.0, 1.0) - shown) * METER_EASE
}

/// The window's text for a session that ended on its own.
fn ended_notice(reason: EndReason) -> Option<&'static str> {
    match reason {
        EndReason::Slept => Some(
            "Recording ended because the computer slept for more than 10 minutes. \
             The audio up to then is kept.",
        ),
        EndReason::Failed => {
            Some("Recording stopped because capture failed. The audio up to then is kept.")
        }
        _ => None,
    }
}

impl OzApp {
    pub fn is_recording(&self) -> bool {
        self.recording.is_some()
    }

    /// The record button: stops a recording, or shows the consent reminder
    /// before starting one. A missing permission blocks the reminder.
    pub fn toggle_recording(&mut self, cx: &mut Context<Self>) {
        if self.is_recording() {
            return self.stop_recording(EndReason::Stopped, cx);
        }
        if self.device.is_none() {
            return;
        }
        self.record_error = capture::check_permissions().err().map(RecordError::from);
        self.consent = self.record_error.is_none();
        self.changed(cx);
    }

    pub fn cancel_consent(&mut self, cx: &mut Context<Self>) {
        self.consent = false;
        self.changed(cx);
    }

    pub fn dismiss_record_error(&mut self, cx: &mut Context<Self>) {
        self.record_error = None;
        self.changed(cx);
    }

    /// The member agreed to the reminder: start both streams.
    pub fn start_recording(&mut self, cx: &mut Context<Self>) {
        self.consent = false;
        if self.is_recording() {
            return;
        }
        let spool = self.services.spool.clone();
        let sources: Vec<(StreamKind, Box<dyn Source>)> = StreamKind::ALL
            .into_iter()
            .map(|k| (k, capture::platform_source(k)))
            .collect();
        let kinds: &[StreamKind] = if self.target.is_some() {
            &StreamKind::ALL
        } else {
            &[]
        };
        let (taps, ends) = stream::taps(kinds);
        let opts = Options {
            on_piece: Some(self.piece_done_hook()),
            taps,
            ..Options::default()
        };
        match Recorder::start(&spool, sources, opts) {
            Ok(recorder) => {
                self.record_error = None;
                let stream_events = self.target.clone().map(|t| {
                    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                    // The sockets end on their own once the recorder stops.
                    drop(ends.spawn(
                        &self.services.rt,
                        &recorder,
                        &t.base_url,
                        &t.token,
                        &spool,
                        &self.upload_wake,
                        &tx,
                    ));
                    cx.spawn(async move |this, cx| {
                        while let Some(event) = rx.recv().await {
                            if this.update(cx, |app, cx| app.on_stream(event, cx)).is_err() {
                                return;
                            }
                        }
                    })
                });
                self.recording = Some(Recording {
                    status: recorder.status(),
                    meters: [0.0; 2],
                    recorder: Some(recorder),
                    transcript: Vec::new(),
                    stream_note: None,
                    _stream_events: stream_events,
                });
                self.start_ticker(cx);
            }
            Err(e) => {
                self.record_error = Some(match e {
                    StartError::Capture { error, .. } => error.into(),
                    other => RecordError {
                        message: other.to_string(),
                        settings: None,
                    },
                });
            }
        }
        self.refresh_sessions();
        self.changed(cx);
    }

    fn on_stream(&mut self, event: StreamEvent, cx: &mut Context<Self>) {
        if matches!(event, StreamEvent::Unauthorized) {
            // Same as a 401 on upload: stop, keep the audio, sign in again.
            self.stop_recording(EndReason::SignedOut, cx);
            self.device_removed();
            return self.changed(cx);
        }
        let Some(rec) = self.recording.as_mut() else {
            return;
        };
        match event {
            StreamEvent::Ready { drafts, .. } => {
                rec.stream_note = (!drafts)
                    .then(|| "Oz is not sending a live transcript for this runtime.".to_owned());
            }
            StreamEvent::Draft(d) => {
                rec.stream_note = None;
                add_draft(&mut rec.transcript, d);
            }
            StreamEvent::DraftsUnavailable { reason, .. } => {
                rec.stream_note = Some(format!("No live transcript: {reason}"));
            }
            StreamEvent::Stored { .. } => return,
            StreamEvent::Disconnected { .. } => {
                rec.stream_note = Some(
                    "Live transcript paused while Oz reconnects. Audio is saved on this computer."
                        .to_owned(),
                );
            }
            StreamEvent::Batch { .. } => {
                rec.stream_note =
                    Some("No live transcript. The audio uploads in chunks instead.".to_owned());
            }
            StreamEvent::Unauthorized => {}
        }
        cx.notify();
    }

    pub fn stop_recording(&mut self, reason: EndReason, cx: &mut Context<Self>) {
        let Some(rec) = self.recording.take() else {
            return;
        };
        self.ticker = None;
        match rec.finish(reason) {
            Ok(meta) => {
                if let Some(text) = meta.and_then(|m| m.end_reason).and_then(ended_notice) {
                    self.notice = Some(text.to_owned());
                }
            }
            Err(e) => self.notice = Some(format!("The recording did not close cleanly: {e}")),
        }
        self.refresh_sessions();
        self.changed(cx);
    }

    fn start_ticker(&mut self, cx: &mut Context<Self>) {
        self.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let keep = this.update(cx, |app, cx| app.tick(cx)).unwrap_or(false);
                if !keep {
                    return;
                }
            }
        }));
    }

    /// Refreshes the status; returns false once recording is over.
    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(rec) = self.recording.as_mut() else {
            return false;
        };
        let Some(recorder) = rec.recorder.as_ref() else {
            return false;
        };
        let status = recorder.status();
        let second = status.elapsed_ms / 1000;
        let second_changed = second != rec.status.elapsed_ms / 1000;
        let ended = status.ended;
        for (shown, level) in rec.meters.iter_mut().zip(status.levels) {
            *shown = ease(*shown, level);
        }
        rec.status = status;
        if let Some(reason) = ended {
            self.stop_recording(reason, cx);
            return false;
        }
        if second_changed {
            // The sidebar and queue count come from disk; every 2 s is enough.
            if second % 2 == 0 {
                self.refresh_sessions();
            }
            self.sync_tray();
        }
        cx.notify();
        true
    }

    /// Rereads the sessions and the upload queue from disk.
    pub fn refresh_sessions(&mut self) {
        let live = self.recording.as_ref().map(|r| r.status.session_id.clone());
        self.sessions = session_rows(&self.services.spool, live.as_deref());
        self.waiting = self.services.spool.queue().map(|q| q.len()).unwrap_or(0);
    }
}

#[cfg(test)]
mod draft_tests {
    use super::*;

    #[test]
    fn meters_ease_toward_the_level() {
        let mut shown = 0.0;
        shown = ease(shown, 1.0);
        assert!((shown - 0.2).abs() < 1e-6);
        for _ in 0..30 {
            shown = ease(shown, 1.0);
        }
        assert!(shown > 0.99 && shown <= 1.0);
        // Out-of-range levels do not push the bar past full or below empty.
        assert!(ease(1.0, 4.0) <= 1.0);
        assert!(ease(0.0, -1.0) >= 0.0);
    }

    fn line(kind: StreamKind, start_ms: i64, text: &str, is_final: bool) -> DraftLine {
        DraftLine {
            kind,
            start_ms,
            end_ms: start_ms + 1000,
            text: text.to_owned(),
            is_final,
        }
    }

    #[test]
    fn interim_lines_are_replaced_per_stream() {
        let mut lines = Vec::new();
        add_draft(&mut lines, line(StreamKind::Mic, 0, "hel", false));
        add_draft(&mut lines, line(StreamKind::System, 500, "hi there", false));
        add_draft(&mut lines, line(StreamKind::Mic, 0, "hello", true));
        add_draft(&mut lines, line(StreamKind::Mic, 1000, "how", false));
        add_draft(
            &mut lines,
            line(StreamKind::Mic, 1000, "how are you", false),
        );
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["hello", "hi there", "how are you"]);
        // A repeated final line for the same span replaces the earlier one.
        add_draft(&mut lines, line(StreamKind::Mic, 0, "hello!", true));
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["hello!", "hi there", "how are you"]);
    }
}
