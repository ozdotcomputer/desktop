//! App state: where first run is, the pairing, the heartbeat and the tray.

use std::sync::Arc;

use tokio::sync::Notify;

use desktop_core::config::{ConfigStore, PairedDevice};
use desktop_core::device::{self, Paired};
use desktop_core::heartbeat::{self, Beat};
use desktop_core::http::check_base_url;
use desktop_core::oauth::{self, SignedIn};
use desktop_core::secrets::SecretStore;
use desktop_core::spool::Spool;
use gpui::{Context, Task};

use crate::recording::{RecordError, Recording, SessionRow};
use crate::tray::{Tray, TrayModel, TrayState};

/// What the app needs from outside the UI. Cheap to clone.
#[derive(Clone)]
pub struct Services {
    /// Runs network and keychain work; GPUI's executor is not tokio.
    pub rt: tokio::runtime::Handle,
    pub http: reqwest::Client,
    pub secrets: Arc<dyn SecretStore>,
    pub config: ConfigStore,
    /// Recorded audio on disk.
    pub spool: Spool,
}

/// Where the window is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Welcome,
    Server,
    SigningIn,
    Naming,
    Pairing,
    Home,
}

/// The page shown once paired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Sessions,
    Settings,
}

/// What the last heartbeat found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Checking,
    Online,
    Offline(String),
}

pub struct OzApp {
    pub(crate) services: Services,
    pub phase: Phase,
    pub page: Page,
    /// The current first-run step's error.
    pub error: Option<String>,
    /// A banner that outlives one step, such as "this computer was removed".
    pub notice: Option<String>,
    pub server_url: String,
    pub hostname: String,
    pub device: Option<PairedDevice>,
    pub link: Link,
    signed_in: Option<SignedIn>,
    sign_in_job: Option<tokio::task::AbortHandle>,
    heartbeat: Option<Task<()>>,
    tray: Option<Tray>,
    pub recording: Option<Recording>,
    /// The consent reminder is open.
    pub consent: bool,
    pub record_error: Option<RecordError>,
    pub sessions: Vec<SessionRow>,
    pub(crate) ticker: Option<Task<()>>,
    /// Pieces waiting for upload.
    pub waiting: usize,
    /// Why the last upload failed, until one succeeds.
    pub upload_problem: Option<String>,
    pub(crate) upload_wake: Arc<Notify>,
    pub(crate) uploader: Option<tokio::task::AbortHandle>,
    pub(crate) upload_events: Option<Task<()>>,
    /// Where audio goes while paired: the uploader and each recording's sockets.
    pub(crate) target: Option<desktop_core::upload::Target>,
}

/// What the app found on start.
pub struct Startup {
    pub server_url: String,
    pub paired: Option<Paired>,
    pub notice: Option<String>,
}

impl OzApp {
    pub fn new(
        services: Services,
        startup: Startup,
        tray: Option<Tray>,
        cx: &mut Context<Self>,
    ) -> OzApp {
        let mut app = OzApp {
            services,
            phase: Phase::Welcome,
            page: Page::Sessions,
            error: None,
            notice: startup.notice,
            server_url: startup.server_url,
            hostname: desktop_core::hostname(),
            device: None,
            link: Link::Checking,
            signed_in: None,
            sign_in_job: None,
            heartbeat: None,
            tray,
            recording: None,
            consent: false,
            record_error: None,
            sessions: Vec::new(),
            ticker: None,
            waiting: 0,
            upload_problem: None,
            upload_wake: Arc::new(Notify::new()),
            uploader: None,
            upload_events: None,
            target: None,
        };
        app.refresh_sessions();
        if let Some(paired) = startup.paired {
            app.enter_home(paired, cx);
        }
        app.sync_tray();
        app
    }

    pub fn has_tray(&self) -> bool {
        self.tray.is_some()
    }

    pub fn config_path(&self) -> String {
        self.services.config.path().display().to_string()
    }

    pub fn tray_state(&self) -> TrayState {
        match (&self.device, &self.link) {
            (None, _) => TrayState::SignedOut,
            (Some(_), _) if self.is_recording() => TrayState::Recording,
            (Some(_), Link::Offline(_)) => TrayState::Offline,
            (Some(_), _) if self.waiting > 0 => TrayState::Uploading,
            (Some(_), _) => TrayState::Idle,
        }
    }

    pub(crate) fn tray_model(&self) -> TrayModel {
        TrayModel {
            state: self.tray_state(),
            can_record: self.device.is_some(),
            elapsed: self
                .recording
                .as_ref()
                .map(|r| desktop_core::time::clock(r.status.elapsed_ms)),
            waiting: self.waiting,
        }
    }

    pub(crate) fn sync_tray(&self) {
        if let Some(tray) = &self.tray {
            tray.set(self.tray_model());
        }
    }

    pub(crate) fn changed(&mut self, cx: &mut Context<Self>) {
        self.sync_tray();
        cx.notify();
    }

    pub fn dismiss_notice(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        cx.notify();
    }

    pub fn show(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        cx.notify();
    }

    /// Welcome, then the server step.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        self.phase = Phase::Server;
        self.error = None;
        self.changed(cx);
    }

    /// Opens the browser at `server` and waits for it to come back.
    pub fn sign_in(&mut self, server: String, cx: &mut Context<Self>) {
        let server = server.trim().to_owned();
        if let Err(e) = check_base_url(&server) {
            self.error = Some(if server.is_empty() {
                "Enter the server address.".to_owned()
            } else {
                e.to_string()
            });
            return self.changed(cx);
        }
        self.server_url = server.clone();
        if let Err(e) = self
            .services
            .config
            .update(|c| c.server_url = Some(server.clone()))
        {
            log::warn!("server address not saved: {e}");
        }
        self.phase = Phase::SigningIn;
        self.error = None;
        self.notice = None;
        self.changed(cx);

        let http = self.services.http.clone();
        let job = self.services.rt.spawn(async move {
            oauth::sign_in(
                &http,
                &server,
                |url| open::that_detached(url),
                oauth::DEFAULT_TIMEOUT,
            )
            .await
        });
        self.sign_in_job = Some(job.abort_handle());
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |app, cx| {
                app.sign_in_job = None;
                if app.phase != Phase::SigningIn {
                    return;
                }
                match result {
                    Ok(Ok(signed_in)) => {
                        app.signed_in = Some(signed_in);
                        app.phase = Phase::Naming;
                    }
                    Ok(Err(e)) => {
                        app.phase = Phase::Server;
                        app.error = Some(e.to_string());
                    }
                    Err(e) => {
                        app.phase = Phase::Server;
                        if !e.is_cancelled() {
                            app.error = Some(format!("Sign-in stopped: {e}"));
                        }
                    }
                }
                app.changed(cx);
            })
        })
        .detach();
    }

    pub fn cancel_sign_in(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = self.sign_in_job.take() {
            job.abort();
        }
        self.signed_in = None;
        self.phase = Phase::Server;
        self.changed(cx);
    }

    /// Mints and claims a pairing code, then starts the heartbeat. The OAuth
    /// token is handed to the pairing call and dropped with it.
    pub fn pair(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(signed_in) = self.signed_in.take() else {
            self.phase = Phase::Server;
            self.error = Some("Sign in first.".to_owned());
            return self.changed(cx);
        };
        self.phase = Phase::Pairing;
        self.error = None;
        self.changed(cx);

        let services = self.services.clone();
        let hostname = self.hostname.clone();
        let job = self.services.rt.spawn(async move {
            device::pair(
                &services.http,
                signed_in,
                &name,
                &hostname,
                services.secrets.as_ref(),
                &services.config,
            )
            .await
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |app, cx| {
                match result {
                    Ok(Ok(paired)) => app.enter_home(paired, cx),
                    Ok(Err(e)) => {
                        // The sign-in token is gone with the failed attempt.
                        app.phase = Phase::Server;
                        app.error = Some(e.to_string());
                    }
                    Err(e) => {
                        app.phase = Phase::Server;
                        app.error = Some(format!("Pairing stopped: {e}"));
                    }
                }
                app.changed(cx);
            })
        })
        .detach();
    }

    fn enter_home(&mut self, paired: Paired, cx: &mut Context<Self>) {
        self.phase = Phase::Home;
        self.page = Page::Sessions;
        self.link = Link::Checking;
        match paired.client() {
            Ok(client) => {
                let target = desktop_core::upload::Target {
                    http: self.services.http.clone(),
                    base_url: paired.device.device_base_url.clone(),
                    token: paired.token.clone(),
                };
                self.target = Some(target.clone());
                self.start_uploader(target, cx);
                self.start_heartbeat(client, cx);
            }
            Err(e) => self.link = Link::Offline(e.to_string()),
        }
        self.device = Some(paired.device);
        self.changed(cx);
    }

    fn start_heartbeat(&mut self, client: oz_sdk::Client, cx: &mut Context<Self>) {
        let rt = self.services.rt.clone();
        self.heartbeat = Some(cx.spawn(async move |this, cx| {
            loop {
                let c = client.clone();
                let beat = rt
                    .spawn(async move { heartbeat::beat(&c).await })
                    .await
                    .unwrap_or_else(|e| Beat::Offline(e.to_string()));
                let next = beat.next_in();
                if this.update(cx, |app, cx| app.on_beat(beat, cx)).is_err() {
                    return;
                }
                let Some(wait) = next else {
                    return;
                };
                cx.background_executor().timer(wait).await;
            }
        }));
    }

    fn on_beat(&mut self, beat: Beat, cx: &mut Context<Self>) {
        match beat {
            Beat::Ok(accepted) => {
                self.link = Link::Online;
                if let Some(device) = self.device.as_mut()
                    && device.device_id.as_deref() != Some(accepted.device_id.as_str())
                {
                    device.device_id = Some(accepted.device_id.clone());
                    if let Err(e) =
                        device::remember_device_id(&self.services.config, &accepted.device_id)
                    {
                        log::warn!("device id not saved: {e}");
                    }
                }
            }
            Beat::Removed => {
                self.stop_recording(desktop_core::spool::EndReason::SignedOut, cx);
                self.device_removed();
            }
            Beat::UpgradeRequired => {
                self.link = Link::Offline(
                    "This version of Oz Desktop is too old for the server. Update the app."
                        .to_owned(),
                );
            }
            Beat::Offline(reason) => self.link = Link::Offline(reason),
        }
        self.changed(cx);
    }

    /// 401 from the runtime: the token is gone. Recorded audio stays queued
    /// for the next pairing.
    pub(crate) fn device_removed(&mut self) {
        self.heartbeat = None;
        self.forget_device();
        self.phase = Phase::Server;
        self.notice = Some(
            "This computer was removed from Oz, or paired again somewhere else. \
             Recording stopped and its audio is kept on this computer. Sign in to pair it again."
                .to_owned(),
        );
    }

    /// Unpairs locally. The runtime lists the device until someone removes it.
    pub fn unpair(&mut self, cx: &mut Context<Self>) {
        self.heartbeat = None;
        self.forget_device();
        self.phase = Phase::Server;
        self.notice = Some(
            "This computer is unpaired. It stays in the Devices list in Oz until someone removes it there."
                .to_owned(),
        );
        self.changed(cx);
    }

    fn forget_device(&mut self) {
        // The audio stays on disk and waits for the next pairing.
        if let Some(rec) = self.recording.take() {
            self.ticker = None;
            if let Err(e) = rec.finish(desktop_core::spool::EndReason::SignedOut) {
                log::error!("recording not closed cleanly: {e}");
            }
        }
        self.consent = false;
        self.stop_uploader();
        self.target = None;
        self.device = None;
        self.link = Link::Checking;
        // Done in place, not in the background, so a quick re-pair cannot
        // race it and lose the new token.
        if let Err(e) = device::forget(self.services.secrets.as_ref(), &self.services.config) {
            log::error!("pairing not fully cleared: {e}");
            self.error = Some(e.to_string());
        }
    }
}
