//! Level meter values.

/// RMS of `samples` mapped to 0..=1 over -60..0 dBFS. Silence is 0.
pub fn meter(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f32 = samples.iter().map(|s| s * s).sum();
    let rms = (sum / samples.len() as f32).sqrt();
    if rms <= 1e-6 {
        return 0.0;
    }
    let db = 20.0 * rms.log10();
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_is_zero_and_full_scale_is_one() {
        assert_eq!(meter(&[]), 0.0);
        assert_eq!(meter(&[0.0; 160]), 0.0);
        assert!((meter(&[1.0; 160]) - 1.0).abs() < 1e-4);
        let quiet = meter(&[0.01; 160]);
        assert!(quiet > 0.2 && quiet < 0.5, "{quiet}");
    }
}
