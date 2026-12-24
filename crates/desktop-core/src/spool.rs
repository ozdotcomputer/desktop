//! Recorded audio on disk, kept until the runtime has it.
//!
//! ```text
//! <root>/<session id>/session.json
//! <root>/<session id>/<stream>/<start ms>.opus   one Ogg Opus file per piece
//! <root>/<session id>/<stream>/<start ms>.json   the piece's state
//! ```
//!
//! A piece is a run of audio from one stream, at most about a minute, named
//! by its start in ms from the session start. Pieces are the upload queue:
//! the queue survives restarts because it is these files. Audio is removed
//! only once the runtime accepted it and the retention window passed.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::audio::ogg::{self, OggOpusWriter};

/// Environment variable naming another data dir, for development.
pub const DATA_DIR_ENV: &str = "OZ_DESKTOP_DATA_DIR";

/// Accepted audio stays this long, like the Edge Device's retention.
pub const RETENTION: Duration = Duration::from_secs(48 * 3600);

const SESSION_FILE: &str = "session.json";

/// Why a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    /// The member stopped recording.
    Stopped,
    /// The computer slept longer than a session may pause.
    Slept,
    /// The app quit or crashed while recording; ended on the next start.
    Recovered,
    /// The runtime refused the device token.
    SignedOut,
    /// Capture failed.
    Failed,
}

/// One recording session, shared by its streams.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: String,
    /// RFC 3339, what goes on the wire.
    pub started_at: String,
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_reason: Option<EndReason>,
}

/// Where a piece is on its way to the runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PieceState {
    /// Being written.
    Open,
    /// Waiting for `POST /v1/audio`.
    Pending,
    /// Sent on a stream socket and waiting for its ack.
    Streaming,
    /// The runtime has it.
    Accepted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PieceMeta {
    pub stream: String,
    /// Ms from the session start to the first sample.
    pub start_ms: i64,
    pub duration_ms: i64,
    pub state: PieceState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_id: Option<String>,
}

impl PieceMeta {
    pub fn end_ms(&self) -> i64 {
        self.start_ms + self.duration_ms
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let raw = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, raw)?;
    fs::rename(&tmp, path)
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> io::Result<T> {
    serde_json::from_slice(&fs::read(path)?)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// The spool root.
#[derive(Debug, Clone)]
pub struct Spool {
    root: PathBuf,
}

/// What [`Spool::recover`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Recovered {
    /// Sessions that were still open and are now ended.
    pub sessions: Vec<String>,
    /// Pieces that were open or streaming and now wait for upload.
    pub pieces: usize,
}

impl Spool {
    pub fn new(root: impl Into<PathBuf>) -> Spool {
        Spool { root: root.into() }
    }

    /// `sessions` under the platform data dir, or [`DATA_DIR_ENV`].
    pub fn default_location() -> Option<Spool> {
        if let Some(dir) = std::env::var_os(DATA_DIR_ENV).filter(|d| !d.is_empty()) {
            return Some(Spool::new(PathBuf::from(dir).join("sessions")));
        }
        directories::ProjectDirs::from("computer", "oz", "oz-desktop")
            .map(|d| Spool::new(d.data_dir().join("sessions")))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Makes the directory for a new session.
    pub fn create_session(
        &self,
        id: &str,
        started_at_ms: i64,
        time_zone: Option<String>,
    ) -> io::Result<SessionDir> {
        let dir = self.root.join(id);
        fs::create_dir_all(&dir)?;
        let meta = SessionMeta {
            id: id.to_owned(),
            started_at: crate::time::rfc3339(started_at_ms),
            started_at_ms,
            time_zone,
            ended_at_ms: None,
            end_reason: None,
        };
        write_json(&dir.join(SESSION_FILE), &meta)?;
        Ok(SessionDir { dir, meta })
    }

    /// Every session on disk, oldest first. Unreadable ones are skipped.
    pub fn sessions(&self) -> io::Result<Vec<SessionDir>> {
        let entries = match fs::read_dir(&self.root) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let dir = entry.path();
            match read_json::<SessionMeta>(&dir.join(SESSION_FILE)) {
                Ok(meta) => out.push(SessionDir { dir, meta }),
                Err(e) => log::warn!("skipping {}: {e}", dir.display()),
            }
        }
        out.sort_by(|a, b| {
            a.meta
                .started_at_ms
                .cmp(&b.meta.started_at_ms)
                .then(a.meta.id.cmp(&b.meta.id))
        });
        Ok(out)
    }

    pub fn session(&self, id: &str) -> io::Result<SessionDir> {
        let dir = self.root.join(id);
        let meta = read_json(&dir.join(SESSION_FILE))?;
        Ok(SessionDir { dir, meta })
    }

    /// Every piece in `state`, oldest session first, then by start time and
    /// stream, so equal starts come out in the same order on every platform.
    pub fn pieces_in(&self, state: PieceState) -> io::Result<Vec<Piece>> {
        let mut out = Vec::new();
        for s in self.sessions()? {
            let mut pieces: Vec<Piece> = s
                .pieces()?
                .into_iter()
                .filter(|p| p.meta.state == state)
                .collect();
            pieces.sort_by(|a, b| {
                (a.meta.start_ms, &a.meta.stream).cmp(&(b.meta.start_ms, &b.meta.stream))
            });
            out.extend(pieces);
        }
        Ok(out)
    }

    /// Pieces waiting for `POST /v1/audio`.
    pub fn queue(&self) -> io::Result<Vec<Piece>> {
        self.pieces_in(PieceState::Pending)
    }

    /// Ends sessions a crash or quit left open, with what is on disk. Open
    /// and streaming pieces become pending, in every session, since no socket
    /// is live at start: a torn last page is cut off, and a piece with no
    /// whole packet is removed, since it holds no audio.
    pub fn recover(&self, now_ms: i64) -> io::Result<Recovered> {
        let mut report = Recovered::default();
        for mut s in self.sessions()? {
            let open = s.meta.ended_at_ms.is_none();
            let mut last_end = s.meta.started_at_ms;
            for mut p in s.pieces()? {
                if matches!(p.meta.state, PieceState::Open | PieceState::Streaming) {
                    if p.reseal()? {
                        p.set_state(PieceState::Pending)?;
                    }
                    report.pieces += 1;
                }
                last_end = last_end.max(s.meta.started_at_ms + p.meta.end_ms());
            }
            if open {
                s.end(EndReason::Recovered, last_end.min(now_ms))?;
                report.sessions.push(s.meta.id.clone());
            }
        }
        Ok(report)
    }

    /// Removes audio the runtime accepted more than `keep` ago. Audio not yet
    /// accepted is never removed.
    pub fn prune(&self, now_ms: i64, keep: Duration) -> io::Result<usize> {
        let keep_ms = keep.as_millis() as i64;
        let mut removed = 0;
        for s in self.sessions()? {
            for p in s.pieces()? {
                if p.meta.state == PieceState::Accepted
                    && p.meta
                        .accepted_at_ms
                        .is_some_and(|at| now_ms - at >= keep_ms)
                {
                    p.remove()?;
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }
}

/// One session's directory.
#[derive(Debug, Clone)]
pub struct SessionDir {
    dir: PathBuf,
    pub meta: SessionMeta,
}

impl SessionDir {
    pub fn path(&self) -> &Path {
        &self.dir
    }

    pub fn end(&mut self, reason: EndReason, at_ms: i64) -> io::Result<()> {
        self.meta.ended_at_ms = Some(at_ms);
        self.meta.end_reason = Some(reason);
        write_json(&self.dir.join(SESSION_FILE), &self.meta)
    }

    /// Every piece of every stream, unordered.
    pub fn pieces(&self) -> io::Result<Vec<Piece>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.dir)?.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            for file in fs::read_dir(entry.path())?.flatten() {
                let path = file.path();
                if path.extension().is_some_and(|e| e == "json") {
                    match read_json::<PieceMeta>(&path) {
                        Ok(meta) => out.push(Piece {
                            base: path.with_extension(""),
                            session: self.meta.clone(),
                            meta,
                        }),
                        Err(e) => log::warn!("skipping {}: {e}", path.display()),
                    }
                }
            }
        }
        Ok(out)
    }

    /// Starts a piece of `stream` at `start_ms` from the session start.
    pub fn open_piece(
        &self,
        stream: &str,
        start_ms: i64,
        pre_skip: u16,
    ) -> io::Result<PieceWriter> {
        let dir = self.dir.join(stream);
        fs::create_dir_all(&dir)?;
        let mut start_ms = start_ms.max(0);
        // Names are start times; never reuse one.
        while dir.join(format!("{start_ms:010}.json")).exists() {
            start_ms += 1;
        }
        let base = dir.join(format!("{start_ms:010}"));
        let meta = PieceMeta {
            stream: stream.to_owned(),
            start_ms,
            duration_ms: 0,
            state: PieceState::Open,
            accepted_at_ms: None,
            chunk_id: None,
        };
        write_json(&base.with_extension("json"), &meta)?;
        let file = File::create(base.with_extension("opus"))?;
        let writer = OggOpusWriter::new(BufWriter::new(file), ogg::new_serial(), pre_skip)?;
        Ok(PieceWriter {
            piece: Piece {
                base,
                session: self.meta.clone(),
                meta,
            },
            writer,
        })
    }
}

/// One piece on disk.
#[derive(Debug, Clone)]
pub struct Piece {
    /// The path without extension.
    base: PathBuf,
    pub session: SessionMeta,
    pub meta: PieceMeta,
}

impl Piece {
    pub fn audio_path(&self) -> PathBuf {
        self.base.with_extension("opus")
    }

    /// A stable name for logs and the upload's `device_ref`.
    pub fn key(&self) -> String {
        format!(
            "{}/{}/{}",
            self.session.id, self.meta.stream, self.meta.start_ms
        )
    }

    /// Epoch ms of the first sample.
    pub fn capture_start_ms(&self) -> i64 {
        self.session.started_at_ms + self.meta.start_ms
    }

    pub fn read_audio(&self) -> io::Result<Vec<u8>> {
        fs::read(self.audio_path())
    }

    fn save(&self) -> io::Result<()> {
        write_json(&self.base.with_extension("json"), &self.meta)
    }

    pub fn set_state(&mut self, state: PieceState) -> io::Result<()> {
        self.meta.state = state;
        self.save()
    }

    pub fn mark_accepted(&mut self, chunk_id: Option<String>, now_ms: i64) -> io::Result<()> {
        self.meta.state = PieceState::Accepted;
        self.meta.accepted_at_ms = Some(now_ms);
        self.meta.chunk_id = chunk_id;
        self.save()
    }

    /// Rewrites the file from its whole packets, with end of stream, and sets
    /// the duration from them. Removes the piece and returns false when no
    /// packet survived.
    pub fn reseal(&mut self) -> io::Result<bool> {
        let read = match self.read_audio().and_then(|b| ogg::read_packets(&b)) {
            Ok(r) => r,
            Err(e)
                if e.kind() == io::ErrorKind::InvalidData
                    || e.kind() == io::ErrorKind::NotFound =>
            {
                log::warn!(
                    "piece {} has no readable audio, removing it: {e}",
                    self.key()
                );
                self.remove()?;
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        if read.packets.is_empty() {
            self.remove()?;
            return Ok(false);
        }
        write_atomic(&self.audio_path(), &ogg::mux(&read.packets, read.pre_skip))?;
        self.meta.duration_ms = read.duration_ms() as i64;
        self.save()?;
        Ok(true)
    }

    /// Splits off audio the runtime already stored: everything before
    /// `stored_ms` (from the session start) becomes its own accepted piece,
    /// and this piece keeps the rest. Splits fall on 20 ms packet edges, and a
    /// packet that straddles `stored_ms` stays here, so nothing is lost.
    /// Returns false when the whole piece was stored.
    pub fn split_stored(&mut self, stored_ms: i64, now_ms: i64) -> io::Result<bool> {
        let frame = crate::audio::FRAME_MS as i64;
        let stored = ((stored_ms - self.meta.start_ms) / frame).max(0) as usize;
        if stored == 0 {
            return Ok(true);
        }
        let read = ogg::read_packets(&self.read_audio()?)?;
        if stored >= read.packets.len() {
            self.mark_accepted(None, now_ms)?;
            return Ok(false);
        }
        let (head, tail) = read.packets.split_at(stored);
        let dir = self
            .base
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let head_meta = PieceMeta {
            stream: self.meta.stream.clone(),
            start_ms: self.meta.start_ms,
            duration_ms: head.len() as i64 * frame,
            state: PieceState::Accepted,
            accepted_at_ms: Some(now_ms),
            chunk_id: None,
        };
        let tail_start = self.meta.start_ms + head_meta.duration_ms;
        let tail_base = dir.join(format!("{tail_start:010}"));
        // Tail first, then the head takes over this piece's name: a crash in
        // between leaves the audio twice, never missing.
        write_atomic(
            &tail_base.with_extension("opus"),
            &ogg::mux(tail, read.pre_skip),
        )?;
        let tail_meta = PieceMeta {
            start_ms: tail_start,
            duration_ms: tail.len() as i64 * frame,
            ..self.meta.clone()
        };
        write_json(&tail_base.with_extension("json"), &tail_meta)?;
        write_atomic(&self.audio_path(), &ogg::mux(head, read.pre_skip))?;
        write_json(&self.base.with_extension("json"), &head_meta)?;
        self.base = tail_base;
        self.meta = tail_meta;
        Ok(true)
    }

    pub fn remove(&self) -> io::Result<()> {
        for ext in ["opus", "json"] {
            match fs::remove_file(self.base.with_extension(ext)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("opus.tmp");
    {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)
}

/// A piece being written.
pub struct PieceWriter {
    piece: Piece,
    writer: OggOpusWriter<BufWriter<File>>,
}

impl PieceWriter {
    pub fn piece(&self) -> &Piece {
        &self.piece
    }

    /// Adds a 20 ms packet. Whole pages reach the file as they fill.
    pub fn write(&mut self, packet: Vec<u8>) -> io::Result<()> {
        if self.writer.write(packet)? {
            self.writer.get_mut().flush()?;
        }
        Ok(())
    }

    pub fn duration_ms(&self) -> i64 {
        self.writer.duration_ms() as i64
    }

    /// Ends the file and moves the piece to `state`. A piece with no audio is
    /// removed and `None` comes back.
    pub fn finish(self, state: PieceState) -> io::Result<Option<Piece>> {
        let PieceWriter { mut piece, writer } = self;
        let duration = writer.duration_ms() as i64;
        let mut file = writer.finish()?;
        file.flush()?;
        file.get_ref().sync_data()?;
        drop(file);
        if duration == 0 {
            piece.remove()?;
            return Ok(None);
        }
        piece.meta.duration_ms = duration;
        piece.meta.state = state;
        piece.save()?;
        Ok(Some(piece))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::audio::encode::Encoder;
    use crate::audio::{FRAME_SAMPLES, SAMPLE_RATE};

    pub(crate) fn temp_spool(name: &str) -> Spool {
        let dir =
            std::env::temp_dir().join(format!("oz-desktop-spool-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Spool::new(dir)
    }

    fn packets(n: usize) -> (u16, Vec<Vec<u8>>) {
        let mut enc = Encoder::new().unwrap();
        let samples: Vec<f32> = (0..n * FRAME_SAMPLES)
            .map(|i| (i as f32 * 300.0 * std::f32::consts::TAU / SAMPLE_RATE as f32).sin() * 0.2)
            .collect();
        let mut out = Vec::new();
        enc.push(&samples, |p| out.push(p)).unwrap();
        (enc.pre_skip(), out)
    }

    fn write_piece(s: &SessionDir, stream: &str, start: i64, n: usize, state: PieceState) -> Piece {
        let (pre_skip, ps) = packets(n);
        let mut w = s.open_piece(stream, start, pre_skip).unwrap();
        for p in ps {
            w.write(p).unwrap();
        }
        w.finish(state).unwrap().unwrap()
    }

    #[test]
    fn queue_is_pending_pieces_in_time_order() {
        let spool = temp_spool("queue");
        let s = spool
            .create_session("s1", 1_000, Some("Etc/UTC".into()))
            .unwrap();
        write_piece(&s, "system", 1_000, 50, PieceState::Pending);
        write_piece(&s, "mic", 0, 50, PieceState::Pending);
        write_piece(&s, "mic", 1_000, 50, PieceState::Streaming);
        let q = spool.queue().unwrap();
        let keys: Vec<String> = q.iter().map(Piece::key).collect();
        assert_eq!(keys, ["s1/mic/0", "s1/system/1000"]);
        assert_eq!(q[0].meta.duration_ms, 1_000);
        assert_eq!(q[1].capture_start_ms(), 2_000);
        let audio = ogg::read_packets(&q[0].read_audio().unwrap()).unwrap();
        assert_eq!(audio.packets.len(), 50);
    }

    #[test]
    fn recover_ends_open_sessions_and_keeps_torn_audio() {
        let spool = temp_spool("recover");
        let s = spool.create_session("crashed", 10_000, None).unwrap();
        write_piece(&s, "mic", 0, 60, PieceState::Pending);
        // A piece mid-write: a few pages out, the rest lost with the process.
        let (pre_skip, ps) = packets(60);
        let mut w = s.open_piece("mic", 1_200, pre_skip).unwrap();
        for p in ps {
            w.write(p).unwrap();
        }
        drop(w);
        // An open piece with no audio at all.
        drop(s.open_piece("system", 0, pre_skip).unwrap());

        let report = spool.recover(99_000).unwrap();
        assert_eq!(report.sessions, ["crashed"]);
        let s = spool.session("crashed").unwrap();
        assert_eq!(s.meta.end_reason, Some(EndReason::Recovered));
        let pieces = spool.queue().unwrap();
        assert_eq!(pieces.len(), 2);
        let torn = &pieces[1];
        assert_eq!(torn.meta.start_ms, 1_200);
        // Whole pages only: 50 of the 60 packets reached the file.
        assert_eq!(torn.meta.duration_ms, 1_000);
        assert_eq!(s.meta.ended_at_ms, Some(10_000 + 2_200));
        assert!(s.pieces().unwrap().iter().all(|p| p.meta.stream == "mic"));

        // A second recover changes nothing.
        assert_eq!(spool.recover(99_000).unwrap(), Recovered::default());
    }

    #[test]
    fn prune_keeps_unaccepted_audio() {
        let spool = temp_spool("prune");
        let s = spool.create_session("old", 0, None).unwrap();
        let mut a = write_piece(&s, "mic", 0, 10, PieceState::Pending);
        write_piece(&s, "mic", 200, 10, PieceState::Pending);
        a.mark_accepted(Some("chunk-1".into()), 1_000).unwrap();
        let day = 24 * 3600 * 1000;
        assert_eq!(spool.prune(1_000 + day, RETENTION).unwrap(), 0);
        assert_eq!(spool.prune(1_000 + 2 * day, RETENTION).unwrap(), 1);
        assert!(!a.audio_path().exists());
        assert_eq!(spool.queue().unwrap().len(), 1);
        // Years later the unsent piece is still there.
        assert_eq!(spool.prune(1_000 + 999 * day, RETENTION).unwrap(), 0);
        assert_eq!(spool.queue().unwrap().len(), 1);
    }

    #[test]
    fn split_keeps_the_unstored_tail() {
        let spool = temp_spool("split");
        let s = spool.create_session("s", 0, None).unwrap();
        let mut p = write_piece(&s, "mic", 1_000, 50, PieceState::Streaming);
        // Stored through 1.31 s: 15 whole packets; the straddling one stays.
        assert!(p.split_stored(1_310, 5).unwrap());
        assert_eq!(p.meta.start_ms, 1_300);
        assert_eq!(p.meta.duration_ms, 700);
        assert_eq!(p.meta.state, PieceState::Streaming);
        let all = s.pieces().unwrap();
        let head = all.iter().find(|x| x.meta.start_ms == 1_000).unwrap();
        assert_eq!(head.meta.state, PieceState::Accepted);
        assert_eq!(head.meta.duration_ms, 300);
        let tail = ogg::read_packets(&p.read_audio().unwrap()).unwrap();
        assert_eq!(tail.packets.len(), 35);
        // Stored past the end: the whole piece is accepted.
        assert!(!p.split_stored(9_000, 6).unwrap());
        assert_eq!(p.meta.state, PieceState::Accepted);
        // Stored before the start: nothing changes.
        let mut q = write_piece(&s, "system", 0, 5, PieceState::Pending);
        assert!(q.split_stored(-50, 7).unwrap());
        assert_eq!(q.meta.duration_ms, 100);
    }
}
