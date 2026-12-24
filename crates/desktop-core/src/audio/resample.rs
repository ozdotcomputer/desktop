//! Mono resampling to [`SAMPLE_RATE`]: a windowed-sinc low-pass at the input
//! rate, then linear interpolation. Plenty for speech headed to a 32 kbit/s
//! codec, and small enough to keep in the crate.

use super::SAMPLE_RATE;

const TAPS: usize = 63;
/// Below the 8 kHz Nyquist of the output, with room for the filter's slope.
const CUTOFF_HZ: f64 = 7_000.0;

/// Streaming resampler from one fixed input rate.
pub struct Resampler {
    /// Input samples per output sample.
    step: f64,
    taps: Vec<f32>,
    /// The last `TAPS - 1` inputs, for the filter.
    tail: Vec<f32>,
    /// Filtered samples not yet passed.
    filtered: Vec<f32>,
    /// Position of the next output in `filtered`.
    pos: f64,
}

impl Resampler {
    pub fn new(input_rate: u32) -> Resampler {
        let step = f64::from(input_rate) / f64::from(SAMPLE_RATE);
        let taps = if input_rate <= SAMPLE_RATE {
            Vec::new()
        } else {
            low_pass(CUTOFF_HZ / f64::from(input_rate))
        };
        Resampler {
            step,
            tail: vec![0.0; taps.len().saturating_sub(1)],
            taps,
            filtered: Vec::new(),
            pos: 0.0,
        }
    }

    pub fn is_passthrough(&self) -> bool {
        self.step == 1.0
    }

    /// Resamples `input` and appends the result to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.is_passthrough() {
            out.extend_from_slice(input);
            return;
        }
        if self.taps.is_empty() {
            self.filtered.extend_from_slice(input);
        } else {
            self.tail.extend_from_slice(input);
            let n = self.taps.len();
            for i in 0..input.len() {
                let window = &self.tail[i..i + n];
                let acc: f32 = window.iter().zip(&self.taps).map(|(x, h)| x * h).sum();
                self.filtered.push(acc);
            }
            self.tail.drain(..input.len());
        }
        while self.pos + 1.0 < self.filtered.len() as f64 {
            let i = self.pos as usize;
            let frac = (self.pos - i as f64) as f32;
            out.push(self.filtered[i] * (1.0 - frac) + self.filtered[i + 1] * frac);
            self.pos += self.step;
        }
        let used = (self.pos as usize).min(self.filtered.len());
        self.filtered.drain(..used);
        self.pos -= used as f64;
    }
}

/// Blackman-windowed sinc low-pass, `cutoff` as a fraction of the rate,
/// normalized to unity gain.
fn low_pass(cutoff: f64) -> Vec<f32> {
    let m = (TAPS - 1) as f64;
    let mut h: Vec<f64> = (0..TAPS)
        .map(|i| {
            let x = i as f64 - m / 2.0;
            let sinc = if x == 0.0 {
                2.0 * cutoff
            } else {
                (std::f64::consts::TAU * cutoff * x).sin() / (std::f64::consts::PI * x)
            };
            let w = 0.42 - 0.5 * (std::f64::consts::TAU * i as f64 / m).cos()
                + 0.08 * (2.0 * std::f64::consts::TAU * i as f64 / m).cos();
            sinc * w
        })
        .collect();
    let sum: f64 = h.iter().sum();
    h.iter_mut().for_each(|v| *v /= sum);
    h.into_iter().map(|v| v as f32).collect()
}

/// Averages interleaved channels to mono.
pub fn downmix(interleaved: &[f32], channels: usize, out: &mut Vec<f32>) {
    if channels <= 1 {
        out.extend_from_slice(interleaved);
        return;
    }
    out.extend(
        interleaved
            .chunks_exact(channels)
            .map(|f| f.iter().sum::<f32>() / channels as f32),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, hz: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (i as f32 * hz * std::f32::consts::TAU / rate as f32).sin())
            .collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt()
    }

    #[test]
    fn keeps_length_and_passes_speech_band() {
        for rate in [44_100, 48_000, 24_000, 8_000] {
            let mut r = Resampler::new(rate);
            let mut out = Vec::new();
            // Fed in uneven pieces, like a capture callback.
            let input = sine(rate, 440.0, rate as usize);
            for piece in input.chunks(997) {
                r.process(piece, &mut out);
            }
            let expected = SAMPLE_RATE as usize;
            assert!(out.len().abs_diff(expected) <= 2, "{rate}: {}", out.len());
            let level = rms(&out[2000..]);
            assert!((level - 0.707).abs() < 0.03, "{rate}: {level}");
        }
    }

    #[test]
    fn cuts_what_16k_cannot_hold() {
        let mut r = Resampler::new(48_000);
        let mut out = Vec::new();
        r.process(&sine(48_000, 12_000.0, 48_000), &mut out);
        assert!(rms(&out[2000..]) < 0.02, "{}", rms(&out[2000..]));
    }

    #[test]
    fn passthrough_and_downmix() {
        let mut r = Resampler::new(SAMPLE_RATE);
        let mut out = Vec::new();
        r.process(&[0.1, 0.2], &mut out);
        assert_eq!(out, [0.1, 0.2]);
        let mut mono = Vec::new();
        downmix(&[1.0, 0.0, 0.5, 0.5], 2, &mut mono);
        assert_eq!(mono, [0.5, 0.5]);
    }
}
