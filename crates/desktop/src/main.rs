//! Oz Desktop: pairs this computer with an Oz runtime and lives in the tray.

mod app;
mod assets;
mod recording;
mod text_input;
mod theme;
mod titlebar;
mod tray;
mod ui;
mod uploads;

use std::sync::Arc;

use desktop_core::config::ConfigStore;
use desktop_core::device;
use desktop_core::secrets::KeyringStore;
use desktop_core::spool::Spool;
use gpui::{
    App, AppContext, Bounds, Entity, Global, KeyBinding, QuitMode, TitlebarOptions, WindowBounds,
    WindowDecorations, WindowHandle, WindowOptions, actions, px, size,
};

use crate::app::{OzApp, Services, Startup};
use crate::tray::{TrayEvent, TrayModel, TrayState};
use crate::ui::MainView;

actions!(oz_desktop, [Quit]);

/// The open main window, if any.
struct MainWindow(Option<WindowHandle<MainView>>);

impl Global for MainWindow {}

fn main() {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,zbus=warn,tracing=warn"),
    )
    .init();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("oz-desktop-io")
        .enable_all()
        .build()
        .expect("tokio runtime starts");

    let Some(config) = ConfigStore::default_location() else {
        log::error!("no home directory, so there is nowhere to keep settings");
        std::process::exit(1);
    };
    let Some(spool) = Spool::default_location() else {
        log::error!("no home directory, so there is nowhere to keep recordings");
        std::process::exit(1);
    };
    let services = Services {
        rt: rt.handle().clone(),
        http: desktop_core::http::client(),
        secrets: Arc::new(KeyringStore::device_token()),
        config,
        spool,
    };
    let mut startup = load_startup(&services);
    // A recording a crash or quit left open ends now, with what is on disk.
    match services
        .spool
        .recover(desktop_core::time::unix_ms(std::time::SystemTime::now()))
    {
        Ok(r) if !r.sessions.is_empty() => {
            log::info!(
                "ended {} open session(s), {} piece(s) queued",
                r.sessions.len(),
                r.pieces
            );
            startup.notice.get_or_insert_with(|| {
                "Oz Desktop closed while recording. That recording is ended and its audio is kept."
                    .to_owned()
            });
        }
        Ok(_) => {}
        Err(e) => log::error!("recordings on disk not checked: {e}"),
    }

    // `rt` stays owned here, not by the closure: GPUI drops the closure once it
    // has run, and dropping the runtime would cancel every network task.
    gpui_platform::application()
        .with_assets(assets::Assets)
        .run(move |cx: &mut App| {
            theme::load_fonts(cx);
            text_input::bind_keys(cx);
            cx.bind_keys([KeyBinding::new(text_input::secondary!("q"), Quit, None)]);
            cx.on_action(|_: &Quit, cx| cx.quit());

            let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
            let initial = TrayModel {
                state: if startup.paired.is_some() {
                    TrayState::Idle
                } else {
                    TrayState::SignedOut
                },
                can_record: startup.paired.is_some(),
                elapsed: None,
                waiting: 0,
            };
            let tray = tray::spawn(&services.rt, initial, events_tx);
            // With a tray, closing the window keeps the app running in it.
            // Without one, the window is the app.
            cx.set_quit_mode(if tray.is_some() {
                QuitMode::Explicit
            } else {
                QuitMode::LastWindowClosed
            });

            let app = cx.new(|cx| OzApp::new(services.clone(), startup, tray, cx));
            cx.set_global(MainWindow(None));
            open_main_window(app.clone(), cx);

            cx.spawn(async move |cx| {
                while let Some(event) = events_rx.recv().await {
                    let app = app.clone();
                    cx.update(|cx| match event {
                        TrayEvent::Open => open_main_window(app, cx),
                        TrayEvent::ToggleRecording => {
                            // Starting shows the consent reminder, which is in the window.
                            if !app.read(cx).is_recording() {
                                open_main_window(app.clone(), cx);
                            }
                            app.update(cx, |app, cx| app.toggle_recording(cx));
                        }
                        TrayEvent::Quit => cx.quit(),
                    });
                }
            })
            .detach();
        });
}

/// Reads the saved server and pairing. Keychain errors become a notice
/// instead of stopping the app.
fn load_startup(services: &Services) -> Startup {
    let config = services.config.load().unwrap_or_else(|e| {
        log::warn!("settings file not readable, starting fresh: {e}");
        Default::default()
    });
    let server_url = config
        .server_url
        .clone()
        .unwrap_or_else(desktop_core::default_server_url);
    let secrets = services.secrets.clone();
    let store = services.config.clone();
    let loaded = services.rt.block_on(
        services
            .rt
            .spawn_blocking(move || device::load(secrets.as_ref(), &store)),
    );
    let (paired, notice) = match loaded {
        Ok(Ok(paired)) => (paired, None),
        Ok(Err(e)) => (None, Some(e.to_string())),
        Err(e) => (None, Some(format!("Could not read the saved pairing: {e}"))),
    };
    Startup {
        server_url,
        paired,
        notice,
    }
}

fn open_main_window(app: Entity<OzApp>, cx: &mut App) {
    if let Some(handle) = cx.global::<MainWindow>().0
        && handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    {
        return;
    }
    let bounds = Bounds::centered(None, size(px(860.), px(580.)), cx);
    let opening = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // The window draws its own title bar (titlebar.rs). On macOS the
            // system bar goes transparent and its traffic lights are hidden
            // below; on Linux the compositor is asked to leave decorations
            // to the app.
            titlebar: Some(TitlebarOptions {
                title: Some("Oz Desktop".into()),
                appears_transparent: true,
                traffic_light_position: None,
            }),
            window_decorations: Some(WindowDecorations::Client),
            app_id: Some("oz-desktop".into()),
            window_min_size: Some(size(px(640.), px(420.))),
            ..Default::default()
        },
        move |window, cx| {
            #[cfg(target_os = "macos")]
            window.set_native_titlebar_visibility(false);
            #[cfg(not(target_os = "macos"))]
            let _ = window;
            cx.new(|cx| MainView::new(app, cx))
        },
    );
    cx.spawn(async move |cx| match opening.await {
        Ok(handle) => cx.update(|cx| {
            cx.set_global(MainWindow(Some(handle)));
            cx.activate(true);
        }),
        Err(e) => log::error!("main window did not open: {e:#}"),
    })
    .detach();
}
