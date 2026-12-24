//! macOS capture: the default input through Core Audio (cpal) for the mic,
//! and ScreenCaptureKit for system audio. ScreenCaptureKit is asked for
//! 16 kHz mono; the mic arrives at the device rate and is resampled later.
//!
//! Each capture object lives on its own thread for its whole life, since
//! neither cpal's stream nor `SCStream` promises to be `Send`.

use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use screencapturekit::prelude::*;

use super::{CaptureError, FrameSink, Frames, Running, Source, StreamKind};
use crate::audio::SAMPLE_RATE;

const MIC_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";
const SCREEN_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

fn mic_permission() -> Result<(), CaptureError> {
    // SAFETY: AVMediaTypeAudio is an immutable framework constant.
    let Some(audio) = (unsafe { AVMediaTypeAudio }) else {
        return Ok(());
    };
    // SAFETY: a class method with a valid media type.
    let status = unsafe { AVCaptureDevice::authorizationStatusForMediaType(audio) };
    if status == AVAuthorizationStatus::Denied || status == AVAuthorizationStatus::Restricted {
        return Err(CaptureError::Permission {
            what: "the Microphone",
            settings: Some(MIC_SETTINGS),
        });
    }
    // Not asked yet: opening the input shows the system prompt.
    Ok(())
}

fn screen_permission() -> Result<(), CaptureError> {
    // SAFETY: plain CoreGraphics calls with no arguments.
    if unsafe { CGPreflightScreenCaptureAccess() } {
        return Ok(());
    }
    // Shows the system prompt the first time; later it only answers.
    // SAFETY: as above.
    unsafe { CGRequestScreenCaptureAccess() };
    Err(CaptureError::Permission {
        what: "Screen and System Audio Recording",
        settings: Some(SCREEN_SETTINGS),
    })
}

pub fn check_permissions() -> Result<(), CaptureError> {
    mic_permission()?;
    screen_permission()
}

pub fn source(kind: StreamKind) -> Box<dyn Source> {
    Box::new(MacSource { kind })
}

struct MacSource {
    kind: StreamKind,
}

struct Capturing {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Running for Capturing {}

impl Drop for Capturing {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Source for MacSource {
    fn start(self: Box<Self>, sink: FrameSink) -> Result<Box<dyn Running>, CaptureError> {
        match self.kind {
            StreamKind::Mic => mic_permission()?,
            StreamKind::System => screen_permission()?,
        }
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), CaptureError>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let kind = self.kind;
        let thread = std::thread::Builder::new()
            .name(format!("oz-mac-{}", kind.label()))
            .spawn(move || match kind {
                StreamKind::Mic => run_mic(sink, &ready_tx, stop_rx),
                StreamKind::System => run_system(sink, &ready_tx, stop_rx),
            })
            .map_err(|e| CaptureError::Unavailable(e.to_string()))?;
        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => Ok(Box::new(Capturing {
                stop: Some(stop_tx),
                thread: Some(thread),
            })),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err(CaptureError::Unavailable(
                "Audio capture did not start in time.".into(),
            )),
        }
    }
}

fn unavailable(what: &str, e: impl std::fmt::Display) -> CaptureError {
    CaptureError::Unavailable(format!("Could not capture {what}: {e}"))
}

fn run_mic(
    sink: FrameSink,
    ready: &mpsc::Sender<Result<(), CaptureError>>,
    stop: mpsc::Receiver<()>,
) {
    let started = (|| {
        let device = cpal::default_host()
            .default_input_device()
            .ok_or_else(|| CaptureError::Unavailable("There is no microphone.".into()))?;
        let supported = device
            .default_input_config()
            .map_err(|e| unavailable("the microphone", e))?;
        let config = supported.config();
        let (rate, channels) = (config.sample_rate, config.channels);
        let failed = sink.clone();
        let on_error = move |e: cpal::Error| failed.failed(format!("Microphone stopped: {e}"));
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => device.build_input_stream::<f32, _, _>(
                config,
                move |data: &[f32], _| {
                    sink.send(Frames {
                        rate,
                        channels,
                        samples: data.to_vec(),
                    });
                },
                on_error,
                None,
            ),
            cpal::SampleFormat::I16 => device.build_input_stream::<i16, _, _>(
                config,
                move |data: &[i16], _| {
                    sink.send(Frames {
                        rate,
                        channels,
                        samples: data.iter().map(|s| f32::from(*s) / 32768.0).collect(),
                    });
                },
                on_error,
                None,
            ),
            other => {
                return Err(CaptureError::Unavailable(format!(
                    "The microphone uses a sample format this app does not read ({other:?})."
                )));
            }
        }
        .map_err(|e| unavailable("the microphone", e))?;
        stream
            .play()
            .map_err(|e| unavailable("the microphone", e))?;
        Ok(stream)
    })();
    match started {
        Ok(stream) => {
            let _ = ready.send(Ok(()));
            // Runs until the handle drops its sender.
            let _ = stop.recv();
            drop(stream);
        }
        Err(e) => {
            let _ = ready.send(Err(e));
        }
    }
}

struct SystemAudio {
    sink: FrameSink,
}

impl SCStreamOutputTrait for SystemAudio {
    fn did_output_sample_buffer(&self, sample: CMSampleBuffer, output_type: SCStreamOutputType) {
        if output_type != SCStreamOutputType::Audio {
            return;
        }
        let Some(format) = sample.format_description() else {
            return;
        };
        let rate = format.audio_sample_rate().map_or(SAMPLE_RATE, |r| r as u32);
        let Ok(list) = sample.audio_buffer_list() else {
            return;
        };
        // Float32, one buffer per channel: average the buffers.
        let buffers: Vec<Vec<f32>> = list
            .iter()
            .map(|b| {
                b.data()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| f32::from_le_bytes(*c))
                    .collect()
            })
            .collect();
        let Some(len) = buffers.iter().map(Vec::len).min() else {
            return;
        };
        let n = buffers.len() as f32;
        let samples: Vec<f32> = (0..len)
            .map(|i| buffers.iter().map(|b| b[i]).sum::<f32>() / n)
            .collect();
        if !samples.is_empty() {
            self.sink.send(Frames {
                rate,
                channels: 1,
                samples,
            });
        }
    }
}

fn run_system(
    sink: FrameSink,
    ready: &mpsc::Sender<Result<(), CaptureError>>,
    stop: mpsc::Receiver<()>,
) {
    let started = (|| {
        let content = SCShareableContent::get().map_err(|e| unavailable("system audio", e))?;
        let display = content.displays().into_iter().next().ok_or_else(|| {
            CaptureError::Unavailable("There is no display to capture audio from.".into())
        })?;
        let filter = SCContentFilter::create()
            .with_display(&display)
            .with_excluding_windows(&[])
            .build()
            .map_err(|e| unavailable("system audio", e))?;
        // ScreenCaptureKit always captures video too; keep it as small as it goes.
        let config = SCStreamConfiguration::new()
            .with_width(2)
            .with_height(2)
            .with_captures_audio(true)
            .with_excludes_current_process_audio(true)
            .with_sample_rate(SAMPLE_RATE as i32)
            .with_channel_count(1);
        let mut stream =
            SCStream::new(&filter, &config).map_err(|e| unavailable("system audio", e))?;
        stream
            .add_output_handler(SystemAudio { sink }, SCStreamOutputType::Audio)
            .map_err(|e| unavailable("system audio", e))?;
        stream
            .start_capture()
            .map_err(|e| unavailable("system audio", e))?;
        Ok(stream)
    })();
    match started {
        Ok(stream) => {
            let _ = ready.send(Ok(()));
            let _ = stop.recv();
            if let Err(e) = stream.stop_capture() {
                log::warn!("system audio did not stop cleanly: {e}");
            }
        }
        Err(e) => {
            let _ = ready.send(Err(e));
        }
    }
}
