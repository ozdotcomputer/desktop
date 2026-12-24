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
    Recording,
    /// Chunks are waiting for upload.
    Uploading,
    Offline,
}

impl TrayState {
    pub fn label(self) -> &'static str {
        match self {
            TrayState::SignedOut => "Not signed in",
            TrayState::Idle => "Idle",
            TrayState::Recording => "Recording",
            TrayState::Uploading => "Uploading",
            TrayState::Offline => "Offline",
        }
    }

    /// The dot color, RGB.
    pub fn color(self) -> [u8; 3] {
        match self {
            TrayState::SignedOut => [0x8a, 0x84, 0x7b],
            TrayState::Idle => [0x2f, 0x9e, 0x5b],
            TrayState::Recording => [0xd9, 0x30, 0x25],
            TrayState::Uploading => [0x2f, 0x6f, 0xed],
            TrayState::Offline => [0xe0, 0x9b, 0x1a],
        }
    }
}

/// Everything the item shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayModel {
    pub state: TrayState,
    /// Paired, so the record item works.
    pub can_record: bool,
    /// Elapsed time while recording.
    pub elapsed: Option<String>,
    /// Pieces waiting for upload.
    pub waiting: usize,
}

impl TrayModel {
    pub fn status_line(&self) -> String {
        format!("{TITLE}: {}", self.state.label())
    }

    pub fn queue_line(&self) -> String {
        crate::uploads::queue_line(self.waiting)
    }

    pub fn record_label(&self) -> String {
        match &self.elapsed {
            Some(t) => format!("Stop recording ({t})"),
            None => "Start recording...".to_owned(),
        }
    }
}

/// What the user picked in the item's menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    Open,
    ToggleRecording,
    Quit,
}

const TITLE: &str = "Oz Desktop";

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
        model: TrayModel,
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
            self.model.status_line()
        }

        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            [22u32, 32, 48]
                .into_iter()
                .map(|size| {
                    let mut data = dot_rgba(size, self.model.state.color());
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
                description: self.model.state.label().into(),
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
                    label: self.model.record_label(),
                    enabled: self.model.can_record,
                    activate: Box::new(|item: &mut Self| item.send(TrayEvent::ToggleRecording)),
                    ..Default::default()
                }
                .into(),
                StandardItem {
                    label: self.model.queue_line(),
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
        pub fn set(&self, model: TrayModel) {
            let handle = self.handle.clone();
            self.rt.spawn(async move {
                handle.update(|item| item.model = model).await;
            });
        }
    }

    pub fn spawn(
        rt: &tokio::runtime::Handle,
        model: TrayModel,
        events: UnboundedSender<TrayEvent>,
    ) -> Option<Tray> {
        match rt.block_on(Item { model, events }.spawn()) {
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
        record: MenuItem,
        queue: MenuItem,
    }

    fn icon(state: TrayState) -> Option<Icon> {
        Icon::from_rgba(dot_rgba(36, state.color()), 36, 36).ok()
    }

    impl Tray {
        pub fn set(&self, model: TrayModel) {
            self.status.set_text(model.status_line());
            self.record.set_text(model.record_label());
            self.record.set_enabled(model.can_record);
            self.queue.set_text(model.queue_line());
            if let Err(e) = self.icon.set_icon(icon(model.state)) {
                log::warn!("menu bar icon not updated: {e}");
            }
        }
    }

    pub fn spawn(
        _rt: &tokio::runtime::Handle,
        model: TrayModel,
        events: UnboundedSender<TrayEvent>,
    ) -> Option<Tray> {
        let state = model.state;
        let status = MenuItem::new(model.status_line(), false, None);
        let record = MenuItem::new(model.record_label(), model.can_record, None);
        let queue = MenuItem::new(model.queue_line(), false, None);
        let open = MenuItem::new("Open Oz Desktop", true, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::new();
        let separator = PredefinedMenuItem::separator();
        if let Err(e) = menu.append_items(&[&status, &record, &queue, &separator, &open, &quit]) {
            log::warn!("menu bar menu not built: {e}");
            return None;
        }
        let (open_id, quit_id) = (open.id().clone(), quit.id().clone());
        let record_id = record.id().clone();
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
            let picked = if event.id == open_id {
                TrayEvent::Open
            } else if event.id == record_id {
                TrayEvent::ToggleRecording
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
            Ok(icon) => Some(Tray {
                icon,
                status,
                record,
                queue,
            }),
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

    #[test]
    fn record_item_shows_the_elapsed_time() {
        let mut m = TrayModel {
            state: TrayState::Idle,
            can_record: true,
            elapsed: None,
            waiting: 0,
        };
        assert_eq!(m.record_label(), "Start recording...");
        m.state = TrayState::Recording;
        m.elapsed = Some("1:05".into());
        assert_eq!(m.record_label(), "Stop recording (1:05)");
        assert_eq!(m.status_line(), "Oz Desktop: Recording");
    }
}
