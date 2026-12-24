//! The audio format every stream ends up in: 16 kHz mono Ogg Opus at
//! 32 kbit/s VBR, the template contract for `/v1/audio`.

pub mod encode;
pub mod level;
pub mod ogg;
pub mod resample;

/// Samples per second after resampling.
pub const SAMPLE_RATE: u32 = 16_000;

/// One Opus frame: 20 ms.
pub const FRAME_MS: u64 = 20;

/// Samples in one frame at [`SAMPLE_RATE`].
pub const FRAME_SAMPLES: usize = (SAMPLE_RATE as u64 * FRAME_MS / 1000) as usize;

/// Target bitrate, VBR.
pub const BITRATE: i32 = 32_000;
