//! A tone generator that behaves like a capture source, for tests and for
//! trying the pipeline on a machine without audio devices.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::{CaptureError, FrameSink, Frames, Running, Source};

/// A sine at `hz`, delivered in real time at `rate` with `channels`.
#[derive(Debug, Clone, Copy)]
pub struct Tone {
    pub hz: f32,
    pub rate: u32,
    pub channels: u16,
    /// Delivery speed; 1.0 is real time. Tests use more.
    pub speed: f32,
}

impl Tone {
    pub fn new(hz: f32, rate: u32) -> Tone {
        Tone {
            hz,
            rate,
            channels: 1,
            speed: 1.0,
        }
    }
}

struct Generator {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Running for Generator {}

impl Drop for Generator {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Source for Tone {
    fn start(self: Box<Self>, sink: FrameSink) -> Result<Box<dyn Running>, CaptureError> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let tone = *self;
        let thread = std::thread::Builder::new()
            .name("oz-tone".into())
            .spawn(move || {
                let block = (tone.rate / 100) as usize; // 10 ms
                let began = Instant::now();
                let mut n: u64 = 0;
                while !flag.load(Ordering::Relaxed) {
                    let mut samples = Vec::with_capacity(block * tone.channels as usize);
                    for _ in 0..block {
                        let v = (n as f32 * tone.hz * std::f32::consts::TAU / tone.rate as f32)
                            .sin()
                            * 0.3;
                        samples.extend(std::iter::repeat_n(v, tone.channels as usize));
                        n += 1;
                    }
                    if !sink.send(Frames {
                        rate: tone.rate,
                        channels: tone.channels,
                        samples,
                    }) {
                        return;
                    }
                    let due = Duration::from_secs_f64(
                        n as f64 / tone.rate as f64 / f64::from(tone.speed),
                    );
                    if let Some(wait) = due.checked_sub(began.elapsed()) {
                        std::thread::sleep(wait);
                    }
                }
            })
            .map_err(|e| CaptureError::Unavailable(e.to_string()))?;
        Ok(Box::new(Generator {
            stop,
            thread: Some(thread),
        }))
    }
}
