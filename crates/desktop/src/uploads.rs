//! Runs the batch uploader on the tokio runtime and shows its queue.

use std::sync::Arc;

use desktop_core::spool::EndReason;
use desktop_core::upload::{self, UploadEvent, UploadOptions};
use gpui::Context;

use crate::app::OzApp;

/// The tray's queue line.
pub fn queue_line(waiting: usize) -> String {
    match waiting {
        0 => "All audio sent".to_owned(),
        1 => "1 chunk waiting".to_owned(),
        n => format!("{n} chunks waiting"),
    }
}

impl OzApp {
    /// Starts sending the spool's queue with this device's client.
    pub(crate) fn start_uploader(&mut self, client: oz_sdk::Client, cx: &mut Context<Self>) {
        self.stop_uploader();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let job = self.services.rt.spawn(upload::run(
            self.services.spool.clone(),
            client,
            self.upload_wake.clone(),
            tx,
            UploadOptions::default(),
        ));
        self.uploader = Some(job.abort_handle());
        self.upload_events = Some(cx.spawn(async move |this, cx| {
            while let Some(event) = rx.recv().await {
                if this.update(cx, |app, cx| app.on_upload(event, cx)).is_err() {
                    return;
                }
            }
        }));
    }

    pub(crate) fn stop_uploader(&mut self) {
        if let Some(job) = self.uploader.take() {
            job.abort();
        }
        self.upload_events = None;
    }

    /// Called by the recorder for every finished piece.
    pub(crate) fn piece_done_hook(&self) -> desktop_core::recorder::OnPiece {
        let wake = self.upload_wake.clone();
        Arc::new(move |_| wake.notify_one())
    }

    fn on_upload(&mut self, event: UploadEvent, cx: &mut Context<Self>) {
        match event {
            UploadEvent::Uploaded { .. } => {
                self.upload_problem = None;
                self.refresh_sessions();
            }
            UploadEvent::Offline(reason) => self.upload_problem = Some(reason),
            UploadEvent::Rejected { key, reason } => {
                self.upload_problem = Some(format!(
                    "Oz refused {key}: {reason}. It stays on this computer."
                ));
            }
            UploadEvent::Unauthorized => {
                // Recording stops, the queue stays, and the member signs in again.
                self.stop_recording(EndReason::SignedOut, cx);
                self.device_removed();
            }
            UploadEvent::UpgradeRequired => {
                self.upload_problem = Some(
                    "This version of Oz Desktop is too old for the server. Update the app."
                        .to_owned(),
                );
            }
        }
        self.changed(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_line_counts_chunks() {
        assert_eq!(queue_line(0), "All audio sent");
        assert_eq!(queue_line(1), "1 chunk waiting");
        assert_eq!(queue_line(3), "3 chunks waiting");
    }
}
