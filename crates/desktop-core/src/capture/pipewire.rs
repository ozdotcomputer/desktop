//! Linux capture through PipeWire. Each stream runs its own PipeWire main
//! loop on its own thread. PipeWire converts to the format asked for, so the
//! frames arrive as 16 kHz mono float already.

use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use pipewire as pw;
use pw::spa;
use pw::spa::pod::Pod;

use super::{CaptureError, FrameSink, Frames, Running, Source, StreamKind};
use crate::audio::SAMPLE_RATE;

pub struct PipeWireSource {
    kind: StreamKind,
}

impl PipeWireSource {
    pub fn new(kind: StreamKind) -> PipeWireSource {
        PipeWireSource { kind }
    }
}

struct Capturing {
    quit: pw::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl Running for Capturing {}

impl Drop for Capturing {
    fn drop(&mut self) {
        // The loop is gone already when the send fails.
        let _ = self.quit.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Source for PipeWireSource {
    fn start(self: Box<Self>, sink: FrameSink) -> Result<Box<dyn Running>, CaptureError> {
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let (quit_tx, quit_rx) = pw::channel::channel::<()>();
        let kind = self.kind;
        let thread = std::thread::Builder::new()
            .name(format!("oz-pw-{}", kind.label()))
            .spawn(move || {
                let failed = sink.clone();
                if let Err(e) = run(kind, sink, quit_rx, &ready_tx) {
                    // Before ready this reaches `start`; after, the recorder.
                    if ready_tx.send(Err(e.clone())).is_err() {
                        failed.failed(e);
                    }
                }
            })
            .map_err(|e| CaptureError::Unavailable(e.to_string()))?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Box::new(Capturing {
                quit: quit_tx,
                thread: Some(thread),
            })),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(CaptureError::Unavailable(format!(
                    "Could not capture {} through PipeWire: {e}. Check that PipeWire is running.",
                    describe(kind)
                )))
            }
            Err(_) => {
                let _ = quit_tx.send(());
                Err(CaptureError::Unavailable(
                    "PipeWire did not answer. Check that it is running.".into(),
                ))
            }
        }
    }
}

fn describe(kind: StreamKind) -> &'static str {
    match kind {
        StreamKind::Mic => "the microphone",
        StreamKind::System => "system audio",
    }
}

struct Format {
    rate: u32,
    channels: u32,
}

fn run(
    kind: StreamKind,
    sink: FrameSink,
    quit: pw::channel::Receiver<()>,
    ready: &mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| e.to_string())?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| e.to_string())?;
    let core = context.connect_rc(None).map_err(|e| e.to_string())?;

    let mut props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Communication",
        *pw::keys::APP_NAME => "Oz Desktop",
        *pw::keys::NODE_NAME => format!("oz-desktop-{}", kind.label()),
    };
    if kind == StreamKind::System {
        // The default sink's monitor: what the computer plays.
        props.insert(*pw::keys::STREAM_CAPTURE_SINK, "true");
    }
    let stream = pw::stream::StreamBox::new(&core, &format!("oz-desktop-{}", kind.label()), props)
        .map_err(|e| e.to_string())?;

    let failed = sink.clone();
    let _listener = stream
        .add_local_listener_with_user_data(Format {
            rate: SAMPLE_RATE,
            channels: 1,
        })
        .state_changed(move |_, _, _, new| {
            if let pw::stream::StreamState::Error(e) = new {
                failed.failed(format!("PipeWire stream error: {e}"));
            }
        })
        .param_changed(|_, format, id, param| {
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let mut info = spa::param::audio::AudioInfoRaw::new();
            if info.parse(param).is_ok() {
                format.rate = info.rate();
                format.channels = info.channels().max(1);
            }
        })
        .process(move |stream, format| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let datas = buffer.datas_mut();
            let Some(data) = datas.first_mut() else {
                return;
            };
            let size = data.chunk().size() as usize;
            let Some(bytes) = data.data() else { return };
            let bytes = &bytes[..size.min(bytes.len())];
            let samples: Vec<f32> = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b))
                .collect();
            if !samples.is_empty() {
                sink.send(Frames {
                    rate: format.rate,
                    channels: format.channels as u16,
                    samples,
                });
            }
        })
        .register()
        .map_err(|e| e.to_string())?;

    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(SAMPLE_RATE);
    info.set_channels(1);
    let obj = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    let values: Vec<u8> = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .map_err(|e| format!("{e:?}"))?
    .0
    .into_inner();
    let mut params = [Pod::from_bytes(&values).ok_or("bad format pod")?];
    stream
        .connect(
            spa::utils::Direction::Input,
            None,
            pw::stream::StreamFlags::AUTOCONNECT
                | pw::stream::StreamFlags::MAP_BUFFERS
                | pw::stream::StreamFlags::RT_PROCESS,
            &mut params,
        )
        .map_err(|e| e.to_string())?;

    let ml = mainloop.clone();
    let _quit = quit.attach(mainloop.loop_(), move |()| ml.quit());
    let _ = ready.send(Ok(()));
    mainloop.run();
    Ok(())
}
