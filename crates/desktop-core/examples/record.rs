//! Records the mic and system audio with this platform's capture, without the
//! app, and prints where the pieces went.
//!
//! ```sh
//! OZ_DESKTOP_DATA_DIR=/tmp/oz-rec cargo run -p desktop-core --example record -- 30
//! ```
//!
//! The argument is the length in seconds (default 10). `--tone` records two
//! test tones instead of real devices.

use std::time::Duration;

use desktop_core::capture::{self, Source, StreamKind, synthetic::Tone};
use desktop_core::recorder::{Options, Recorder};
use desktop_core::spool::{EndReason, Spool};

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let tone = args.iter().any(|a| a == "--tone");
    let secs: u64 = args.iter().find_map(|a| a.parse().ok()).unwrap_or(10);

    let spool = Spool::default_location().expect("a data dir");
    let recovered = spool
        .recover(desktop_core::time::unix_ms(std::time::SystemTime::now()))
        .expect("recover");
    if !recovered.sessions.is_empty() {
        println!(
            "ended {} open session(s) from an earlier run",
            recovered.sessions.len()
        );
    }
    let sources: Vec<(StreamKind, Box<dyn Source>)> = StreamKind::ALL
        .into_iter()
        .map(|k| {
            let s: Box<dyn Source> = if tone {
                Box::new(Tone::new(
                    if k == StreamKind::Mic { 300.0 } else { 500.0 },
                    48_000,
                ))
            } else {
                capture::platform_source(k)
            };
            (k, s)
        })
        .collect();
    let rec = match Recorder::start(&spool, sources, Options::default()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    println!("session {} in {}", rec.session().id, spool.root().display());
    for _ in 0..secs {
        std::thread::sleep(Duration::from_secs(1));
        let st = rec.status();
        println!(
            "{:>4}s  mic {:<20} system {:<20} {}",
            st.elapsed_ms / 1000,
            "#".repeat((st.levels[0] * 20.0) as usize),
            "#".repeat((st.levels[1] * 20.0) as usize),
            if st.paused.is_some() {
                "paused: low disk"
            } else {
                ""
            }
        );
    }
    let meta = rec.stop(EndReason::Stopped).expect("stop");
    let session = spool.session(&meta.id).expect("session");
    let mut pieces = session.pieces().expect("pieces");
    pieces.sort_by_key(|p| (p.meta.stream.clone(), p.meta.start_ms));
    for p in pieces {
        println!(
            "{} {:>6} ms +{:>6} ms {:?} {}",
            p.meta.stream,
            p.meta.start_ms,
            p.meta.duration_ms,
            p.meta.state,
            p.audio_path().display()
        );
    }
}
