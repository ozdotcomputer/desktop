//! Icons compiled into the binary, served to GPUI's `svg()` by path.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

pub const OZ: &str = "icons/oz.svg";
pub const MINIMIZE: &str = "icons/minimize.svg";
pub const MAXIMIZE: &str = "icons/maximize.svg";
pub const RESTORE: &str = "icons/restore.svg";
pub const CLOSE: &str = "icons/close.svg";

const ICONS: [(&str, &[u8]); 5] = [
    (OZ, include_bytes!("../assets/icons/oz.svg")),
    (MINIMIZE, include_bytes!("../assets/icons/minimize.svg")),
    (MAXIMIZE, include_bytes!("../assets/icons/maximize.svg")),
    (RESTORE, include_bytes!("../assets/icons/restore.svg")),
    (CLOSE, include_bytes!("../assets/icons/close.svg")),
];

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(ICONS
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .filter(|(p, _)| p.starts_with(path))
            .map(|(p, _)| SharedString::from(*p))
            .collect())
    }
}
