//! `rav-email-server text-probe ...`: a hidden command for checking the
//! readers against a corpus of files, run when the craft-libs `rev` is bumped
//! or a reader changes (docs/development.md). Not for production use: it
//! reads in this process, without the worker's limits.
//!
//! - `text-probe <own|craft|full> <doc|xls|ppt|xlsb> <file>`: the text of one
//!   file on stdout and, on stderr, one JSON line with the time, the peak
//!   memory and the outcome. `own`: Rave's own reader; `craft`: the craft-libs
//!   reader alone; `full`: what Rave does with the file (its own reader, then
//!   craft-libs for a doc/ppt it gives up on or finds no text in).
//! - `text-probe fuzz <own|craft|full> <kind> <iterations> <seed> <files...>`:
//!   random mutations of the files (byte flips, boundary values, truncation,
//!   a copied chunk), each read once; a JSON summary and any panics on stdout.

use std::time::{Duration, Instant};

use super::{Fail, Kind, Out, craft, finish, read};

const LIMIT: usize = 1 << 20;

fn kind(k: &str) -> Option<Kind> {
    Some(match k {
        "doc" => Kind::Doc,
        "xls" => Kind::Xls,
        "ppt" => Kind::Ppt,
        "xlsb" => Kind::Xlsb,
        _ => return None,
    })
}

/// One file through `reader`, as `Builtin::extract` would (minus the worker).
fn probe_read(reader: &str, kind: Kind, data: &[u8], deadline: Instant) -> Result<String, Fail> {
    let craft_read = || {
        let mut out = Out::new(LIMIT, deadline);
        let r = match kind {
            Kind::Doc => craft::doc(data, &mut out),
            Kind::Ppt => craft::ppt(data, &mut out),
            Kind::Xlsb => craft::xlsb(data, &mut out),
            _ => Err(Fail::bad("no craft reader for this kind")),
        };
        finish(out, r, LIMIT)
    };
    match reader {
        "craft" => craft_read(),
        "own" => read(kind, data, LIMIT, deadline, 0),
        _ => {
            let first = read(kind, data, LIMIT, deadline, 0);
            let worth = matches!(kind, Kind::Doc | Kind::Ppt)
                && match &first {
                    Ok(t) => t.trim().is_empty(),
                    Err(Fail::Unreadable(e)) => e != "encrypted",
                    Err(Fail::Timeout) => false,
                };
            if !worth {
                return first;
            }
            match craft_read() {
                Ok(t) if !t.trim().is_empty() => Ok(t),
                _ => first,
            }
        }
    }
}

fn peak_rss_kb() -> i64 {
    // SAFETY: getrusage writes into the struct it is given.
    unsafe {
        let mut u: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut u);
        u.ru_maxrss
    }
}

/// The `text-probe` command. Returns the exit status.
pub fn run(args: &[String]) -> i32 {
    if args.first().map(String::as_str) == Some("fuzz") {
        return fuzz(&args[1..]);
    }
    let (Some(reader), Some(kind), Some(path)) = (args.first(), args.get(1).and_then(|k| kind(k)), args.get(2)) else {
        eprintln!("usage: text-probe <own|craft|full> <doc|xls|ppt|xlsb> <file>");
        return 2;
    };
    let Ok(data) = std::fs::read(path) else { return 2 };
    let start = Instant::now();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| probe_read(reader, kind, &data, start + Duration::from_secs(30))));
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    let status = match &result {
        Ok(Ok(_)) => "ok".to_string(),
        Ok(Err(Fail::Timeout)) => "timeout".to_string(),
        Ok(Err(Fail::Unreadable(e))) => format!("unreadable: {e}"),
        Err(_) => "PANIC".to_string(),
    };
    eprintln!("{{\"ms\":{ms:.2},\"rss_kb\":{},\"status\":{status:?}}}", peak_rss_kb());
    if let Ok(Ok(text)) = result {
        println!("{text}");
    }
    0
}

fn fuzz(args: &[String]) -> i32 {
    let (Some(reader), Some(kind), Some(n), Some(seed)) = (args.first(), args.get(1).and_then(|k| kind(k)), args.get(2).and_then(|n| n.parse::<u64>().ok()), args.get(3).and_then(|n| n.parse::<u64>().ok())) else {
        eprintln!("usage: text-probe fuzz <own|craft|full> <kind> <iterations> <seed> <files...>");
        return 2;
    };
    let files: Vec<Vec<u8>> = args[4..].iter().filter_map(|p| std::fs::read(p).ok()).filter(|d| !d.is_empty()).collect();
    if files.is_empty() {
        return 2;
    }
    std::panic::set_hook(Box::new(|_| {}));
    let mut x = seed | 1;
    let mut rnd = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let (mut ok, mut bad, mut late, mut panics) = (0u64, 0u64, 0u64, 0u64);
    let mut slowest = Duration::ZERO;
    let mut panic_msgs: std::collections::BTreeMap<String, u32> = Default::default();
    for _ in 0..n {
        let mut data = files[(rnd() % files.len() as u64) as usize].clone();
        let len = data.len() as u64;
        match rnd() % 4 {
            0 => {
                for _ in 0..1 + rnd() % 16 {
                    let at = (rnd() % len) as usize;
                    data[at] ^= 1 << (rnd() % 8);
                }
            }
            1 => {
                for _ in 0..1 + rnd() % 8 {
                    let at = (rnd() % len.saturating_sub(4).max(1)) as usize;
                    let v: [u8; 4] = match rnd() % 4 {
                        0 => [0xFF; 4],
                        1 => [0; 4],
                        2 => [0xFF, 0xFF, 0xFF, 0x7F],
                        _ => [0x00, 0x00, 0x00, 0x80],
                    };
                    let end = (at + 4).min(data.len());
                    data[at..end].copy_from_slice(&v[..end - at]);
                }
            }
            2 => data.truncate((rnd() % len) as usize),
            _ => {
                let from = (rnd() % len) as usize;
                let size = ((rnd() % 4096) as usize).min(data.len() - from);
                let chunk = data[from..from + size].to_vec();
                let to = (rnd() % len) as usize;
                data.splice(to..to, chunk);
            }
        }
        let start = Instant::now();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| probe_read(reader, kind, &data, start + Duration::from_secs(30))));
        slowest = slowest.max(start.elapsed());
        match r {
            Ok(Ok(_)) => ok += 1,
            Ok(Err(Fail::Timeout)) => late += 1,
            Ok(Err(_)) => bad += 1,
            Err(p) => {
                panics += 1;
                let m = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                *panic_msgs.entry(m.chars().take(120).collect()).or_default() += 1;
            }
        }
    }
    println!("{{\"ok\":{ok},\"unreadable\":{bad},\"timeout\":{late},\"panics\":{panics},\"slowest_ms\":{},\"rss_kb\":{}}}", slowest.as_millis(), peak_rss_kb());
    for (m, c) in panic_msgs {
        println!("panic x{c}: {m}");
    }
    0
}
