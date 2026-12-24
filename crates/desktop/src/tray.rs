//! The tray (Linux) or menu bar (macOS) item.
//!
//! Linux uses StatusNotifierItem through `ksni`. When the desktop has no
//! StatusNotifierItem host, [`spawn`] returns `None` and the app keeps its
//! window as the only way in.

use tokio::sync::mpsc::UnboundedSender;

/// What the item shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayState {
    SignedOut,
    Idle,
    #[expect(
        dead_code,
        reason = "recording arrives with capture in a later version"
    )]
    Recording,
    Offline,
}

impl TrayState {
    pub fn label(self) -> &'static str {
        match self {
            TrayState::SignedOut => "Not signed in",
            TrayState::Idle => "Idle",
            TrayState::Recording => "Recording",
            TrayState::Offline => "Offline",
        }
    }

    /// The dot color, RGB.
    pub fn color(self) -> [u8; 3] {
        match self {
            TrayState::SignedOut => [0x8a, 0x84, 0x7b],
            TrayState::Idle => [0x2f, 0x9e, 0x5b],
            TrayState::Recording => [0xd9, 0x30, 0x25],
            TrayState::Offline => [0xe0, 0x9b, 0x1a],
        }
    }
}

/// What the user picked in the item's menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    Open,
    Quit,
}

const TITLE: &str = "Oz Desktop";
const RECORD_LABEL: &str = "Start recording (coming later)";

/// A filled dot on a transparent square, RGBA.
pub fn dot_rgba(size: u32, [r, g, b]: [u8; 3]) -> Vec<u8> {
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    let c = (size as f32 - 1.0) / 2.0;
    let radius = size as f32 * 0.36;
    for y in 0..size {
        for x in 0..size {
            let d = ((x as f32 - c).powi(2) + (y as f32 - c).powi(2)).sqrt();
            // One pixel of antialiasing at the edge.
            let alpha = (radius + 0.5 - d).clamp(0.0, 1.0);
            out.extend_from_slice(&[r, g, b, (alpha * 255.0) as u8]);
        }
    }
    out
}

#[cfg(target_os = "linux")]
mod platform {
    use ksni::menu::StandardItem;
    use ksni::{MenuItem, TrayMethods};

    use super::*;

    struct Item {
        state: TrayState,
        events: UnboundedSender<TrayEvent>,
    }

    impl Item {
        fn send(&self, event: TrayEvent) {
            // The app is quitting when nobody listens; nothing to do then.
            let _ = self.events.send(event);
        }
    }

    impl ksni::Tray for Item {
        fn id(&self) -> String {
            "oz-desktop".into()
        }

        fn title(&self) -> String {
            format!("{TITLE}: {}", self.state.label())
        }

        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            [22u32, 32, 48]
                .into_iter()
                .map(|size| {
                    let mut data = dot_rgba(size, self.state.color());
                    // RGBA to ARGB, network byte order.
                    for px in data.as_chunks_mut::<4>().0 {
                        px.rotate_right(1);
                    }
                    ksni::Icon {
                        width: size as i32,
                        height: size as i32,
                        data,
                    }
                })
                .collect()
        }

        fn tool_tip(&self) -> ksni::ToolTip {
            ksni::ToolTip {
                title: TITLE.into(),
                description: self.state.label().into(),
                ..Default::default()
            }
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            self.send(TrayEvent::Open);
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            vec![
                StandardItem {
                    label: self.title(),
                    enabled: false,
                    ..Default::default()
                }
                .into(),
                StandardItem {
                    label: RECORD_LABEL.into(),
                    enabled: false,
                    ..Default::default()
                }
                .into(),
                MenuItem::Separator,
                StandardItem {
                    label: "Open Oz Desktop".into(),
                    activate: Box::new(|item: &mut Self| item.send(TrayEvent::Open)),
                    ..Default::default()
                }
                .into(),
                StandardItem {
                    label: "Quit".into(),
                    activate: Box::new(|item: &mut Self| item.send(TrayEvent::Quit)),
                    ..Default::default()
                }
                .into(),
            ]
        }
    }

    pub struct Tray {
        handle: ksni::Handle<Item>,
        rt: tokio::runtime::Handle,
    }

    impl Tray {
        pub fn set_state(&self, state: TrayState) {
            let handle = self.handle.clone();
            self.rt.spawn(async move {
                handle.update(|item| item.state = state).await;
            });
        }
    }

    pub fn spawn(
        rt: &tokio::runtime::Handle,
        state: TrayState,
        events: UnboundedSender<TrayEvent>,
    ) -> Option<Tray> {
        match rt.block_on(Item { state, events }.spawn()) {
            Ok(handle) => Some(Tray {
                handle,
                rt: rt.clone(),
            }),
            Err(e) => {
                log::warn!("no tray on this desktop, using the window only: {e}");
                None
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

    use super::*;

    pub struct Tray {
        icon: TrayIcon,
        status: MenuItem,
    }

    fn icon(state: TrayState) -> Option<Icon> {
        Icon::from_rgba(dot_rgba(36, state.color()), 36, 36).ok()
    }

    impl Tray {
        pub fn set_state(&self, state: TrayState) {
            self.status.set_text(format!("{TITLE}: {}", state.label()));
            if let Err(e) = self.icon.set_icon(icon(state)) {
                log::warn!("menu bar icon not updated: {e}");
            }
        }
    }

    pub fn spawn(
        _rt: &tokio::runtime::Handle,
        state: TrayState,
        events: UnboundedSender<TrayEvent>,
    ) -> Option<Tray> {
        let status = MenuItem::new(format!("{TITLE}: {}", state.label()), false, None);
        let record = MenuItem::new(RECORD_LABEL, false, None);
        let open = MenuItem::new("Open Oz Desktop", true, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::new();
        let separator = PredefinedMenuItem::separator();
        if let Err(e) = menu.append_items(&[&status, &record, &separator, &open, &quit]) {
            log::warn!("menu bar menu not built: {e}");
            return None;
        }
        let (open_id, quit_id) = (open.id().clone(), quit.id().clone());
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
            let picked = if event.id == open_id {
                TrayEvent::Open
            } else if event.id == quit_id {
                TrayEvent::Quit
            } else {
                return;
            };
            // The app is quitting when nobody listens; nothing to do then.
            let _ = events.send(picked);
        })));
        let mut builder = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(TITLE);
        if let Some(icon) = icon(state) {
            builder = builder.with_icon(icon);
        }
        match builder.build() {
            Ok(icon) => Some(Tray { icon, status }),
            Err(e) => {
                log::warn!("no menu bar item, using the window only: {e}");
                None
            }
        }
    }
}

pub use platform::{Tray, spawn};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dot_is_opaque_in_the_middle_and_clear_in_the_corner() {
        let size = 22;
        let px = dot_rgba(size, [1, 2, 3]);
        assert_eq!(px.len(), (size * size * 4) as usize);
        let at = |x: u32, y: u32| &px[((y * size + x) * 4) as usize..][..4];
        assert_eq!(at(11, 11), &[1, 2, 3, 255]);
        assert_eq!(at(0, 0)[3], 0);
    }
}
