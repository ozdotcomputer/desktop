//! Audio capture: the microphone and the computer's own output.
//!
//! - Linux: PipeWire. The mic is the default source; system audio is the
//!   default sink's monitor.
//! - macOS: the default input through Core Audio (cpal) for the mic, and
//!   ScreenCaptureKit for system audio.
//!
//! A source hands raw frames at whatever rate and channel count the platform
//! gives; the recorder downmixes and resamples them.

use std::fmt;
use std::sync::mpsc::Sender;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
mod pipewire;
pub mod synthetic;

/// The two streams a session records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamKind {
    /// The member, and anyone in the room with them.
    Mic,
    /// The far side of the call: what the computer plays.
    System,
}

impl StreamKind {
    pub const ALL: [StreamKind; 2] = [StreamKind::Mic, StreamKind::System];

    /// The `stream` label on the wire.
    pub fn label(self) -> &'static str {
        match self {
            StreamKind::Mic => "mic",
            StreamKind::System => "system",
        }
    }

    pub fn from_label(label: &str) -> Option<StreamKind> {
        StreamKind::ALL.into_iter().find(|k| k.label() == label)
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

/// Interleaved float samples from a source.
#[derive(Debug, Clone, PartialEq)]
pub struct Frames {
    pub rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

/// Where a source delivers frames. Cheap to clone; sending never blocks.
#[derive(Clone)]
pub struct FrameSink {
    tx: Sender<crate::recorder::WorkerMsg>,
}

impl FrameSink {
    pub(crate) fn new(tx: Sender<crate::recorder::WorkerMsg>) -> FrameSink {
        FrameSink { tx }
    }

    /// Hands frames to the recorder. Returns false once it stopped listening.
    pub fn send(&self, frames: Frames) -> bool {
        self.tx
            .send(crate::recorder::WorkerMsg::Frames(frames))
            .is_ok()
    }

    /// Reports that the source stopped on its own.
    pub fn failed(&self, reason: String) {
        let _ = self
            .tx
            .send(crate::recorder::WorkerMsg::SourceFailed(reason));
    }
}

/// Why capture could not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureError {
    /// The OS has not granted access. `settings` opens the setting to grant it.
    Permission {
        what: &'static str,
        settings: Option<&'static str>,
    },
    /// Anything else: no audio server, no device.
    Unavailable(String),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CaptureError::Permission { what, .. } => {
                write!(
                    f,
                    "Oz Desktop needs permission for {what}. Allow it in System Settings, then try again."
                )
            }
            CaptureError::Unavailable(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for CaptureError {}

/// Something that can capture one stream.
pub trait Source: Send {
    fn start(self: Box<Self>, sink: FrameSink) -> Result<Box<dyn Running>, CaptureError>;
}

/// A started source. Dropping it stops capture.
pub trait Running: Send {}

/// This platform's source for `kind`.
pub fn platform_source(kind: StreamKind) -> Box<dyn Source> {
    #[cfg(target_os = "linux")]
    return Box::new(pipewire::PipeWireSource::new(kind));
    #[cfg(target_os = "macos")]
    return macos::source(kind);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    return Box::new(Unsupported(kind));
}

/// Checks the OS permissions both streams need, without starting capture.
pub fn check_permissions() -> Result<(), CaptureError> {
    #[cfg(target_os = "macos")]
    return macos::check_permissions();
    #[cfg(not(target_os = "macos"))]
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
struct Unsupported(StreamKind);

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl Source for Unsupported {
    fn start(self: Box<Self>, _: FrameSink) -> Result<Box<dyn Running>, CaptureError> {
        Err(CaptureError::Unavailable(
            "Capture is not supported on this platform.".into(),
        ))
    }
}
