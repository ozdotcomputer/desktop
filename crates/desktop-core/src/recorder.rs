//! A recording session: both streams captured, encoded and written to the
//! spool as they record.
//!
//! Each stream has a worker thread that downmixes, resamples to 16 kHz,
//! encodes 20 ms Opus packets and writes them into pieces of about a minute.
//! A monitor thread applies the low-disk rule and notices sleep: on wake
//! within ten minutes the session goes on in a new piece, after that it ends.

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crate::audio::encode::Encoder;
use crate::audio::level;
use crate::audio::resample::{Resampler, downmix};
use crate::capture::{CaptureError, FrameSink, Frames, Running, Source, StreamKind};
use crate::disk::{self, DiskChange, DiskGuard};
use crate::spool::{EndReason, Piece, PieceState, PieceWriter, SessionDir, SessionMeta, Spool};
use crate::time::unix_ms;

/// Pieces are cut at about this length, and always on stop.
pub const PIECE_MS: i64 = 60_000;

/// A sleep longer than this ends the session.
pub const MAX_SLEEP: Duration = Duration::from_secs(10 * 60);

/// A wall-clock jump past the monotonic clock this large counts as sleep.
const SLEEP_THRESHOLD_MS: i64 = 5_000;

const MONITOR_EVERY: Duration = Duration::from_secs(1);

/// Messages to a stream worker.
pub(crate) enum WorkerMsg {
    Frames(Frames),
    SourceFailed(String),
    /// End the current piece. With `gap`, the next one starts at the wall
    /// clock instead of where this one ended.
    Cut {
        gap: bool,
    },
    Pause,
    Resume,
    Stop,
}

/// Reports free bytes for a path. Swapped out in tests.
pub type FreeSpace = Arc<dyn Fn(&Path) -> io::Result<u64> + Send + Sync>;

/// Called when a piece is done, with the piece.
pub type OnPiece = Arc<dyn Fn(&Piece) + Send + Sync>;

/// What a stream's worker tells its stream socket, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TapEvent {
    /// A piece began. Packets follow only when `streamed`.
    Opened {
        start_ms: i64,
        pre_skip: u16,
        streamed: bool,
    },
    /// One 20 ms Opus packet of a streamed piece.
    Packet(Vec<u8>),
    /// The piece ended, as `Streaming` when streamed, else `Pending`.
    Closed { start_ms: i64, streamed: bool },
}

/// Feeds one stream's packets to its socket. While `live` is false, new
/// pieces go to the batch queue; while it is true, they are streamed and
/// held for the socket's acks.
#[derive(Clone)]
pub struct Tap {
    pub tx: tokio::sync::mpsc::UnboundedSender<TapEvent>,
    pub live: Arc<AtomicBool>,
}

#[derive(Clone)]
pub struct Options {
    pub piece_ms: i64,
    pub max_sleep: Duration,
    pub free_space: FreeSpace,
    pub on_piece: Option<OnPiece>,
    /// Stream sockets, per stream. A stream without one is batch only.
    pub taps: Vec<(StreamKind, Tap)>,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            piece_ms: PIECE_MS,
            max_sleep: MAX_SLEEP,
            free_space: Arc::new(|p: &Path| disk::free_bytes(p)),
            on_piece: None,
            taps: Vec::new(),
        }
    }
}

/// Why recording is paused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    LowDisk,
}

/// Why a session could not start.
#[derive(Debug)]
pub enum StartError {
    LowDisk {
        free: u64,
    },
    Capture {
        kind: StreamKind,
        error: CaptureError,
    },
    Io(io::Error),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartError::LowDisk { free } => write!(
                f,
                "Only {:.1} GB free on disk. Recording needs at least 0.5 GB; free some space and try again.",
                *free as f64 / 1e9
            ),
            StartError::Capture { error, .. } => error.fmt(f),
            StartError::Io(e) => write!(f, "Could not write the recording to disk: {e}"),
        }
    }
}

impl std::error::Error for StartError {}

/// A snapshot for the UI.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub session_id: String,
    pub started_at_ms: i64,
    pub elapsed_ms: i64,
    /// 0..=1 per stream, indexed by [`StreamKind::index`].
    pub levels: [f32; 2],
    pub paused: Option<PauseReason>,
    /// Set when the session ended on its own, such as after a long sleep.
    pub ended: Option<EndReason>,
    /// Sources that stopped, in the member's words.
    pub problems: Vec<String>,
}

struct Shared {
    session: SessionMeta,
    levels: [AtomicU32; 2],
    paused: AtomicBool,
    ended: Mutex<Option<EndReason>>,
    problems: Mutex<Vec<String>>,
    captures: Mutex<Vec<Box<dyn Running>>>,
    stop: AtomicBool,
}

impl Shared {
    fn set_level(&self, kind: StreamKind, v: f32) {
        self.levels[kind.index()].store(v.to_bits(), Ordering::Relaxed);
    }

    fn problem(&self, p: String) {
        log::warn!("{p}");
        self.problems
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(p);
    }
}

pub struct Recorder {
    shared: Arc<Shared>,
    session: SessionDir,
    workers: Vec<(StreamKind, Sender<WorkerMsg>, JoinHandle<()>)>,
    monitor: Option<JoinHandle<()>>,
    done: bool,
}

/// A new session id: a random UUID v4.
pub fn new_session_id() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("OS random source");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

impl Recorder {
    /// Opens a session and starts every source. If any source fails, the
    /// others stop and the session is removed, since it holds no audio.
    pub fn start(
        spool: &Spool,
        sources: Vec<(StreamKind, Box<dyn Source>)>,
        mut opts: Options,
    ) -> Result<Recorder, StartError> {
        std::fs::create_dir_all(spool.root()).map_err(StartError::Io)?;
        let free = (opts.free_space)(spool.root()).map_err(StartError::Io)?;
        if free < disk::PAUSE_BELOW {
            return Err(StartError::LowDisk { free });
        }
        let started = unix_ms(SystemTime::now());
        let session = spool
            .create_session(&new_session_id(), started, crate::time::local_time_zone())
            .map_err(StartError::Io)?;
        let shared = Arc::new(Shared {
            session: session.meta.clone(),
            levels: Default::default(),
            paused: AtomicBool::new(false),
            ended: Mutex::new(None),
            problems: Mutex::new(Vec::new()),
            captures: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
        });
        let mut rec = Recorder {
            shared: shared.clone(),
            session: session.clone(),
            workers: Vec::new(),
            monitor: None,
            done: false,
        };
        let mut started_sources = Vec::new();
        for (kind, source) in sources {
            let (tx, rx) = mpsc::channel();
            let tap = opts
                .taps
                .iter()
                .find(|(k, _)| *k == kind)
                .map(|(_, t)| t.clone());
            let worker = Worker::new(kind, session.clone(), shared.clone(), opts.clone(), tap);
            let handle = std::thread::Builder::new()
                .name(format!("oz-rec-{}", kind.label()))
                .spawn(move || worker.run(rx))
                .map_err(StartError::Io)?;
            rec.workers.push((kind, tx.clone(), handle));
            match source.start(FrameSink::new(tx)) {
                Ok(running) => started_sources.push(running),
                Err(error) => {
                    drop(started_sources);
                    rec.shutdown();
                    let _ = std::fs::remove_dir_all(session.path());
                    return Err(StartError::Capture { kind, error });
                }
            }
        }
        *shared.captures.lock().unwrap_or_else(|e| e.into_inner()) = started_sources;
        let txs: Vec<Sender<WorkerMsg>> = rec.workers.iter().map(|(_, t, _)| t.clone()).collect();
        let root = spool.root().to_path_buf();
        opts.taps.clear();
        rec.monitor = Some(
            std::thread::Builder::new()
                .name("oz-rec-monitor".into())
                .spawn(move || monitor(shared, txs, root, opts))
                .map_err(StartError::Io)?,
        );
        Ok(rec)
    }

    pub fn session(&self) -> &SessionMeta {
        &self.session.meta
    }

    /// A handle that ends `kind`'s current piece, so a socket can start on a
    /// piece edge.
    pub fn cutter(&self, kind: StreamKind) -> Option<Cutter> {
        self.workers
            .iter()
            .find(|(k, _, _)| *k == kind)
            .map(|(_, tx, _)| Cutter(tx.clone()))
    }

    pub fn status(&self) -> Status {
        let s = &self.shared;
        let level = |k: StreamKind| f32::from_bits(s.levels[k.index()].load(Ordering::Relaxed));
        Status {
            session_id: s.session.id.clone(),
            started_at_ms: s.session.started_at_ms,
            elapsed_ms: unix_ms(SystemTime::now()) - s.session.started_at_ms,
            levels: [level(StreamKind::Mic), level(StreamKind::System)],
            paused: s
                .paused
                .load(Ordering::Relaxed)
                .then_some(PauseReason::LowDisk),
            ended: *s.ended.lock().unwrap_or_else(|e| e.into_inner()),
            problems: s.problems.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        }
    }

    /// Stops capture, cuts the last pieces and ends the session. A session
    /// that already ended on its own keeps its reason.
    pub fn stop(mut self, reason: EndReason) -> io::Result<SessionMeta> {
        self.shutdown();
        let reason = self
            .shared
            .ended
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unwrap_or(reason);
        self.session.end(reason, unix_ms(SystemTime::now()))?;
        Ok(self.session.meta.clone())
    }

    fn shutdown(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        self.shared.stop.store(true, Ordering::Relaxed);
        // Sources first, so no frame arrives after the last piece is cut.
        self.shared
            .captures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        for (_, tx, handle) in self.workers.drain(..) {
            let _ = tx.send(WorkerMsg::Stop);
            let _ = handle.join();
        }
        if let Some(m) = self.monitor.take() {
            let _ = m.join();
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if !self.done {
            self.shutdown();
            if let Err(e) = self
                .session
                .end(EndReason::Stopped, unix_ms(SystemTime::now()))
            {
                log::error!("session {} not ended: {e}", self.session.meta.id);
            }
        }
    }
}

/// Ends a stream's current piece.
#[derive(Clone)]
pub struct Cutter(Sender<WorkerMsg>);

impl Cutter {
    pub fn cut(&self) {
        // A stopped worker has nothing to cut.
        let _ = self.0.send(WorkerMsg::Cut { gap: false });
    }
}

/// Notices sleep: the wall clock moves on while the monotonic one does not.
#[derive(Debug, Clone, Copy)]
pub struct SleepDetector {
    wall_ms: i64,
    mono: Instant,
}

impl SleepDetector {
    pub fn new(wall_ms: i64, mono: Instant) -> SleepDetector {
        SleepDetector { wall_ms, mono }
    }

    /// The length of a sleep since the last call, if there was one.
    pub fn observe(&mut self, wall_ms: i64, mono: Instant) -> Option<Duration> {
        let wall = wall_ms - self.wall_ms;
        let mono_ms = mono.saturating_duration_since(self.mono).as_millis() as i64;
        self.wall_ms = wall_ms;
        self.mono = mono;
        let gap = wall - mono_ms;
        (gap > SLEEP_THRESHOLD_MS).then(|| Duration::from_millis(gap as u64))
    }
}

fn monitor(
    shared: Arc<Shared>,
    txs: Vec<Sender<WorkerMsg>>,
    root: std::path::PathBuf,
    opts: Options,
) {
    let send = |m: fn() -> WorkerMsg| {
        for tx in &txs {
            let _ = tx.send(m());
        }
    };
    let mut guard = DiskGuard::default();
    let mut sleep = SleepDetector::new(unix_ms(SystemTime::now()), Instant::now());
    let mut next = Instant::now();
    while !shared.stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
        if Instant::now() < next {
            continue;
        }
        next = Instant::now() + MONITOR_EVERY;
        match (opts.free_space)(&root) {
            Ok(free) => match guard.observe(free) {
                Some(DiskChange::Pause) => {
                    log::warn!("{free} bytes free: recording paused");
                    shared.paused.store(true, Ordering::Relaxed);
                    send(|| WorkerMsg::Pause);
                }
                Some(DiskChange::Resume) => {
                    log::info!("{free} bytes free: recording resumed");
                    shared.paused.store(false, Ordering::Relaxed);
                    send(|| WorkerMsg::Resume);
                }
                None => {}
            },
            Err(e) => log::warn!("free space unknown: {e}"),
        }
        if let Some(gap) = sleep.observe(unix_ms(SystemTime::now()), Instant::now()) {
            if gap > opts.max_sleep {
                log::info!("slept {}s: ending the session", gap.as_secs());
                *shared.ended.lock().unwrap_or_else(|e| e.into_inner()) = Some(EndReason::Slept);
                shared
                    .captures
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                send(|| WorkerMsg::Stop);
                return;
            }
            log::info!("slept {}s: same session, new piece", gap.as_secs());
            send(|| WorkerMsg::Cut { gap: true });
        }
    }
}

struct Worker {
    kind: StreamKind,
    session: SessionDir,
    shared: Arc<Shared>,
    opts: Options,
    encoder: Encoder,
    resampler: Option<(u32, Resampler)>,
    current: Option<PieceWriter>,
    /// The current piece goes to the stream socket.
    streamed: bool,
    tap: Option<Tap>,
    /// Where the next piece starts when it continues the last one.
    next_start: Option<i64>,
    paused: bool,
    stopped: bool,
    mono: Vec<f32>,
    resampled: Vec<f32>,
}

impl Worker {
    fn new(
        kind: StreamKind,
        session: SessionDir,
        shared: Arc<Shared>,
        mut opts: Options,
        tap: Option<Tap>,
    ) -> Worker {
        // Only the worker holds its tap, so the socket sees the channel close
        // when the worker ends.
        opts.taps.clear();
        Worker {
            streamed: false,
            tap,
            kind,
            session,
            shared,
            opts,
            encoder: Encoder::new().expect("libopus takes 16 kHz mono"),
            resampler: None,
            current: None,
            next_start: None,
            paused: false,
            stopped: false,
            mono: Vec::new(),
            resampled: Vec::new(),
        }
    }

    fn run(mut self, rx: mpsc::Receiver<WorkerMsg>) {
        loop {
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(WorkerMsg::Frames(f)) => self.frames(f),
                Ok(WorkerMsg::SourceFailed(reason)) => self.shared.problem(reason),
                Ok(WorkerMsg::Cut { gap }) => self.cut(gap),
                Ok(WorkerMsg::Pause) => {
                    self.paused = true;
                    self.cut(true);
                    self.shared.set_level(self.kind, 0.0);
                }
                Ok(WorkerMsg::Resume) => self.paused = false,
                Ok(WorkerMsg::Stop) | Err(RecvTimeoutError::Disconnected) => {
                    self.cut(true);
                    self.stopped = true;
                    self.shared.set_level(self.kind, 0.0);
                    // Drain frames already queued, so nothing reopens a piece.
                    while rx.try_recv().is_ok() {}
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn frames(&mut self, f: Frames) {
        if self.paused || self.stopped || f.rate == 0 {
            return;
        }
        self.mono.clear();
        downmix(&f.samples, f.channels as usize, &mut self.mono);
        if self
            .resampler
            .as_ref()
            .is_none_or(|(rate, _)| *rate != f.rate)
        {
            self.resampler = Some((f.rate, Resampler::new(f.rate)));
        }
        let Some((_, resampler)) = self.resampler.as_mut() else {
            return;
        };
        self.resampled.clear();
        resampler.process(&self.mono, &mut self.resampled);
        self.shared
            .set_level(self.kind, level::meter(&self.resampled));
        let mut packets = Vec::new();
        if let Err(e) = self.encoder.push(&self.resampled, |p| packets.push(p)) {
            self.shared
                .problem(format!("Opus encoder failed on {}: {e}", self.kind.label()));
            return;
        }
        for p in packets {
            self.write(p);
        }
    }

    fn write(&mut self, packet: Vec<u8>) {
        if self.current.is_none() {
            let start = self
                .next_start
                .take()
                .unwrap_or_else(|| unix_ms(SystemTime::now()) - self.session.meta.started_at_ms);
            match self
                .session
                .open_piece(self.kind.label(), start, self.encoder.pre_skip())
            {
                Ok(w) => {
                    self.streamed = self
                        .tap
                        .as_ref()
                        .is_some_and(|t| t.live.load(Ordering::SeqCst));
                    self.send_tap(TapEvent::Opened {
                        start_ms: start,
                        pre_skip: self.encoder.pre_skip(),
                        streamed: self.streamed,
                    });
                    self.current = Some(w);
                }
                Err(e) => {
                    self.shared.problem(format!(
                        "Could not write {} audio to disk: {e}",
                        self.kind.label()
                    ));
                    return;
                }
            }
        }
        if self.streamed {
            self.send_tap(TapEvent::Packet(packet.clone()));
        }
        let Some(w) = self.current.as_mut() else {
            return;
        };
        if let Err(e) = w.write(packet) {
            self.shared.problem(format!(
                "Could not write {} audio to disk: {e}",
                self.kind.label()
            ));
        }
        if w.duration_ms() >= self.opts.piece_ms {
            self.cut(false);
        }
    }

    fn send_tap(&self, event: TapEvent) {
        if let Some(t) = &self.tap {
            // The socket task is gone once recording is over; audio is on disk.
            let _ = t.tx.send(event);
        }
    }

    fn cut(&mut self, gap: bool) {
        if gap {
            self.encoder.clear_partial();
            self.next_start = None;
        }
        let Some(w) = self.current.take() else { return };
        let start_ms = w.piece().meta.start_ms;
        let end = start_ms + w.duration_ms();
        let state = if self.streamed {
            PieceState::Streaming
        } else {
            PieceState::Pending
        };
        let finished = w.finish(state);
        self.send_tap(TapEvent::Closed {
            start_ms,
            streamed: self.streamed,
        });
        match finished {
            Ok(Some(piece)) => {
                if let Some(cb) = &self.opts.on_piece {
                    cb(&piece);
                }
            }
            Ok(None) => {}
            Err(e) => self.shared.problem(format!(
                "Could not finish a {} piece: {e}",
                self.kind.label()
            )),
        }
        if !gap {
            self.next_start = Some(end);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::ogg;
    use crate::capture::synthetic::Tone;
    use crate::spool::tests::temp_spool;

    fn tones(speed: f32) -> Vec<(StreamKind, Box<dyn Source>)> {
        vec![
            (
                StreamKind::Mic,
                Box::new(Tone {
                    speed,
                    ..Tone::new(300.0, 48_000)
                }) as Box<dyn Source>,
            ),
            (
                StreamKind::System,
                Box::new(Tone {
                    speed,
                    channels: 2,
                    ..Tone::new(500.0, 44_100)
                }),
            ),
        ]
    }

    fn wait_for(mut cond: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(20);
        while !cond() {
            assert!(Instant::now() < until, "timed out");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn records_both_streams_in_pieces_cut_on_stop() {
        let spool = temp_spool("record");
        let opts = Options {
            piece_ms: 1_000,
            ..Options::default()
        };
        let rec = Recorder::start(&spool, tones(8.0), opts).unwrap();
        let id = rec.session().id.clone();
        wait_for(|| rec.status().levels.iter().all(|l| *l > 0.5));
        wait_for(|| spool.queue().unwrap().len() >= 6);
        let meta = rec.stop(EndReason::Stopped).unwrap();
        assert_eq!(meta.end_reason, Some(EndReason::Stopped));

        let s = spool.session(&id).unwrap();
        for kind in StreamKind::ALL {
            let mut pieces: Vec<Piece> = s
                .pieces()
                .unwrap()
                .into_iter()
                .filter(|p| p.meta.stream == kind.label())
                .collect();
            pieces.sort_by_key(|p| p.meta.start_ms);
            assert!(pieces.len() >= 3, "{kind:?}: {}", pieces.len());
            // Back to back: each piece starts where the last ended.
            for pair in pieces.windows(2) {
                assert_eq!(pair[0].meta.end_ms(), pair[1].meta.start_ms);
            }
            for p in &pieces {
                assert_eq!(p.meta.state, PieceState::Pending);
                let read = ogg::read_packets(&p.read_audio().unwrap()).unwrap();
                assert_eq!(read.duration_ms() as i64, p.meta.duration_ms);
            }
            // Full pieces are cut at the limit; the last is cut on stop.
            assert!(
                pieces[..pieces.len() - 1]
                    .iter()
                    .all(|p| p.meta.duration_ms == 1_000)
            );
        }
    }

    #[test]
    fn low_disk_blocks_start_and_pauses_then_resumes() {
        let spool = temp_spool("disk");
        let free = Arc::new(AtomicU32::new(100)); // in units of 10 MB
        let f = free.clone();
        let opts = Options {
            free_space: Arc::new(move |_| Ok(u64::from(f.load(Ordering::Relaxed)) * 10_000_000)),
            ..Options::default()
        };
        free.store(40, Ordering::Relaxed);
        assert!(matches!(
            Recorder::start(&spool, tones(4.0), opts.clone()),
            Err(StartError::LowDisk { .. })
        ));
        assert!(spool.sessions().unwrap().is_empty());

        free.store(200, Ordering::Relaxed);
        let rec = Recorder::start(&spool, tones(4.0), opts).unwrap();
        wait_for(|| !rec.session().id.is_empty() && rec.status().levels[0] > 0.5);
        free.store(40, Ordering::Relaxed);
        wait_for(|| rec.status().paused == Some(PauseReason::LowDisk));
        wait_for(|| rec.status().levels == [0.0, 0.0]);
        let paused_pieces = spool.queue().unwrap().len();
        assert!(paused_pieces >= 2, "the open pieces are cut on pause");
        // Between the thresholds: still paused.
        free.store(70, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(1_500));
        assert_eq!(rec.status().paused, Some(PauseReason::LowDisk));
        free.store(150, Ordering::Relaxed);
        wait_for(|| rec.status().paused.is_none());
        wait_for(|| rec.status().levels[0] > 0.5);
        rec.stop(EndReason::Stopped).unwrap();
        assert!(spool.queue().unwrap().len() > paused_pieces);
    }

    #[test]
    fn a_failing_source_leaves_no_session() {
        struct Broken;
        impl Source for Broken {
            fn start(self: Box<Self>, _: FrameSink) -> Result<Box<dyn Running>, CaptureError> {
                Err(CaptureError::Permission {
                    what: "Screen and System Audio Recording",
                    settings: None,
                })
            }
        }
        let spool = temp_spool("broken");
        let sources: Vec<(StreamKind, Box<dyn Source>)> = vec![
            (StreamKind::Mic, Box::new(Tone::new(300.0, 16_000))),
            (StreamKind::System, Box::new(Broken)),
        ];
        let err = Recorder::start(&spool, sources, Options::default())
            .err()
            .unwrap();
        assert!(matches!(
            err,
            StartError::Capture {
                kind: StreamKind::System,
                ..
            }
        ));
        assert!(spool.sessions().unwrap().is_empty());
    }

    #[test]
    fn sleep_detector_sees_wall_clock_jumps() {
        let t0 = Instant::now();
        let mut d = SleepDetector::new(0, t0);
        assert_eq!(d.observe(1_000, t0 + Duration::from_secs(1)), None);
        // The monotonic clock stood still for two minutes of wall time.
        assert_eq!(
            d.observe(121_000, t0 + Duration::from_secs(1)),
            Some(Duration::from_secs(120))
        );
        assert_eq!(d.observe(122_000, t0 + Duration::from_secs(2)), None);
    }

    #[test]
    fn session_ids_are_uuids() {
        let id = new_session_id();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert_ne!(id, new_session_id());
    }
}
