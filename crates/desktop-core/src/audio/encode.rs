//! 16 kHz mono PCM to 20 ms Opus packets.

use super::{BITRATE, FRAME_SAMPLES, SAMPLE_RATE};

/// Largest packet libopus writes for one frame. Far above 20 ms at 32 kbit/s.
const MAX_PACKET: usize = 4000;

/// Buffers samples and emits one Opus packet per full 20 ms frame.
pub struct Encoder {
    inner: opus::Encoder,
    pending: Vec<f32>,
    pre_skip: u16,
}

impl Encoder {
    pub fn new() -> Result<Encoder, opus::Error> {
        let mut inner =
            opus::Encoder::new(SAMPLE_RATE, opus::Channels::Mono, opus::Application::Voip)?;
        inner.set_bitrate(opus::Bitrate::Bits(BITRATE))?;
        inner.set_vbr(true)?;
        // Lookahead is in samples at the encoder rate; Ogg Opus counts 48 kHz.
        let lookahead = inner.get_lookahead()?;
        let pre_skip =
            u16::try_from(lookahead.max(0) * (48_000 / SAMPLE_RATE as i32)).unwrap_or(u16::MAX);
        Ok(Encoder {
            inner,
            pending: Vec::with_capacity(FRAME_SAMPLES * 2),
            pre_skip,
        })
    }

    /// Samples at 48 kHz the decoder drops at the start (RFC 7845 pre-skip).
    pub fn pre_skip(&self) -> u16 {
        self.pre_skip
    }

    /// Takes samples and calls `out` once per finished packet.
    pub fn push(
        &mut self,
        samples: &[f32],
        mut out: impl FnMut(Vec<u8>),
    ) -> Result<(), opus::Error> {
        self.pending.extend_from_slice(samples);
        let mut start = 0;
        while self.pending.len() - start >= FRAME_SAMPLES {
            let frame = &self.pending[start..start + FRAME_SAMPLES];
            out(self.inner.encode_vec_float(frame, MAX_PACKET)?);
            start += FRAME_SAMPLES;
        }
        self.pending.drain(..start);
        Ok(())
    }

    /// Drops a partial frame, so the next packet starts on fresh audio.
    pub fn clear_partial(&mut self) {
        self.pending.clear();
    }
}
