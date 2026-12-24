//! Records the mic and system audio with this platform's capture, without the
//! app, and prints where the pieces went.
//!
//! ```sh
//! OZ_DESKTOP_DATA_DIR=/tmp/oz-rec cargo run -p desktop-core --example record -- 30
//! ```
//!
//! The argument is the length in seconds (default 10). `--tone` records two
//! test tones instead of real devices. `--server <runtime URL>` also uploads
//! the pieces through `POST /v1/audio` as they finish, for example to the
//! `mock_server` example, with the device token in `OZ_DEVICE_TOKEN`. Add
//! `--stream` to send each stream over `/v1/audio/stream` as well, with
//! `/v1/audio` for whatever the sockets did not store.

use std::sync::Arc;
use std::time::Duration;

use desktop_core::upload::{self, UploadEvent, UploadOptions};

use desktop_core::capture::{self, Source, StreamKind, synthetic::Tone};
use desktop_core::recorder::{Options, Recorder};
use desktop_core::spool::{EndReason, Spool};
use desktop_core::stream::{self, StreamEvent};

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let tone = args.iter().any(|a| a == "--tone");
    let streaming = args.iter().any(|a| a == "--stream");
    let secs: u64 = args.iter().find_map(|a| a.parse().ok()).unwrap_or(10);
    let server = args
        .iter()
        .position(|a| a == "--server")
        .and_then(|i| args.get(i + 1))
        .cloned();
    let rt = tokio::runtime::Runtime::new().expect("tokio");
    let wake = Arc::new(tokio::sync::Notify::new());
    let (events_tx, mut events) = tokio::sync::mpsc::unbounded_channel();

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
    let token = std::env::var("OZ_DEVICE_TOKEN")
        .unwrap_or_else(|_| "ozd_MOCKDEVICETOKENFORLOCALTESTSONLY".into());
    if let Some(url) = &server {
        let client = upload::Target {
            http: desktop_core::http::client(),
            base_url: url.clone(),
            token: token.clone(),
        };
        rt.spawn(upload::run(
            spool.clone(),
            client,
            wake.clone(),
            events_tx.clone(),
            UploadOptions::default(),
        ));
    }
    let hook = wake.clone();
    let (taps, ends) = stream::taps(if streaming && server.is_some() {
        &StreamKind::ALL
    } else {
        &[]
    });
    let opts = Options {
        on_piece: Some(Arc::new(move |_| hook.notify_one())),
        taps,
        ..Options::default()
    };
    let rec = match Recorder::start(&spool, sources, opts) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    println!("session {} in {}", rec.session().id, spool.root().display());
    let (stream_tx, mut stream_events) = tokio::sync::mpsc::unbounded_channel();
    let sockets = match &server {
        Some(url) => ends.spawn(rt.handle(), &rec, url, &token, &spool, &wake, &stream_tx),
        None => Vec::new(),
    };
    drop(stream_tx);
    rt.spawn(async move {
        while let Some(e) = stream_events.recv().await {
            match e {
                StreamEvent::Draft(d) => println!("draft {}: {}", d.kind.label(), d.text),
                StreamEvent::Stored { .. } => {}
                other => println!("stream: {other:?}"),
            }
        }
    });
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
    rt.block_on(async {
        for s in sockets {
            let _ = s.await;
        }
    });
    if server.is_some() {
        rt.block_on(async {
            let until = tokio::time::Instant::now() + Duration::from_secs(60);
            while !spool.queue().expect("queue").is_empty() && tokio::time::Instant::now() < until {
                match tokio::time::timeout(Duration::from_secs(1), events.recv()).await {
                    Ok(Some(UploadEvent::Uploaded {
                        key,
                        chunk_id,
                        duplicate,
                    })) => {
                        println!(
                            "uploaded {key} as {chunk_id}{}",
                            if duplicate { " (duplicate)" } else { "" }
                        )
                    }
                    Ok(Some(other)) => println!("upload: {other:?}"),
                    _ => {}
                }
            }
        });
        println!(
            "{} piece(s) still waiting",
            spool.queue().expect("queue").len()
        );
    }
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
