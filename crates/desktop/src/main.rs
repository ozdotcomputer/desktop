//! Oz Desktop: pairs this computer with an Oz runtime and lives in the tray.

mod app;
mod text_input;
mod theme;
mod tray;
mod ui;

use std::sync::Arc;

use desktop_core::config::ConfigStore;
use desktop_core::device;
use desktop_core::secrets::KeyringStore;
use gpui::{
    App, AppContext, Bounds, Entity, Global, KeyBinding, QuitMode, TitlebarOptions, WindowBounds,
    WindowHandle, WindowOptions, actions, px, size,
};

use crate::app::{OzApp, Services, Startup};
use crate::tray::{TrayEvent, TrayState};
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
    let services = Services {
        rt: rt.handle().clone(),
        http: desktop_core::http::client(),
        secrets: Arc::new(KeyringStore::device_token()),
        config,
    };
    let startup = load_startup(&services);

    // `rt` stays owned here, not by the closure: GPUI drops the closure once it
    // has run, and dropping the runtime would cancel every network task.
    gpui_platform::application().run(move |cx: &mut App| {
        text_input::bind_keys(cx);
        cx.bind_keys([KeyBinding::new(text_input::secondary!("q"), Quit, None)]);
        cx.on_action(|_: &Quit, cx| cx.quit());

        let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
        let initial = if startup.paired.is_some() {
            TrayState::Idle
        } else {
            TrayState::SignedOut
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
            titlebar: Some(TitlebarOptions {
                title: Some("Oz Desktop".into()),
                ..Default::default()
            }),
            app_id: Some("oz-desktop".into()),
            window_min_size: Some(size(px(640.), px(420.))),
            ..Default::default()
        },
        move |_, cx| cx.new(|cx| MainView::new(app, cx)),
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
