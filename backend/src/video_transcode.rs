//! Videos a browser cannot play, as H.264 it can: phones record HEVC (Main
//! 10, often HDR in HLG or PQ), which Chrome and Firefox on Linux do not
//! decode. When the web app's player fails on the original (a chat video, a
//! video in Files or a mail attachment), it asks for this instead. Nothing is
//! converted ahead of time.
//!
//! **What is done** ([`plan`], from ffprobe): an H.264 video in 8-bit 4:2:0,
//! not HDR and at most [`MAX_LONG`]×[`MAX_SHORT`] is only put in a new MP4
//! (copied, fast); anything else (another codec, 10-bit or 4:2:2, HDR
//! transfer `smpte2084` or `arib-std-b67`, larger) is encoded with x264
//! (`veryfast`, CRF 23, at most 8 Mbit/s, a keyframe every 2 s), at most
//! 1920×1080 (1080×1920 upright), 8-bit 4:2:0, HDR tone mapped to SDR BT.709
//! (`zscale` to linear light, `tonemap=hable`, back with `zscale`). Audio that
//! is AAC or MP3 is copied, other audio becomes AAC stereo.
//!
//! **Streaming.** ffmpeg writes a fragmented MP4 (`frag_keyframe+empty_moov`)
//! to its stdout; the server appends it to `<key>.part` in the user's cache
//! as it comes, and every request for that video while it runs reads the
//! growing file from the start, waiting at its end for more ([`Job`]): the
//! first picture plays within seconds, and a second request (another device,
//! a reload) does not start a second ffmpeg. Only when ffmpeg ends well is
//! the file renamed to `<key>.mp4` (the only name ever served as finished,
//! with ranges); a failed, stopped or refused conversion removes the
//! `.part`, and the readers' responses end in an error.
//!
//! **Only for someone watching.** One conversion runs at a time on the
//! server; the others wait their turn ([`Queue`]), which goes round the users
//! waiting (one user's videos keep another's waiting for at most one of
//! them), each with at most [`MAX_QUEUED_PER_USER`] waiting (more: busy). A
//! conversion still waiting is given up as soon as nobody follows it (the
//! viewer went away); a running one when nobody has followed it for
//! [`Watch::unwatched`]. The web app asks for a conversion only when Play
//! fails on the original.
//!
//! **Limits.** ffmpeg is a separate program run under the OCR worker's limits
//! (`crate::ocr::spawn_limited`: `OCR_MEMORY_MB` of address space, 1 GB by
//! default, which [`THREADS`] keeps it in; CPU time, no
//! files written, no environment, no network namespace where the kernel
//! allows it). It is judged by its progress ([`Watch`], from ffmpeg's
//! `-progress` and the output's growth), not by a time from the video's
//! length: stopped when it neither writes nor progresses for two minutes,
//! when it is slower than a tenth of real time, or after [`MAX_WALL`]. Its
//! output may not pass the user's cache (`VIDEO_TRANSCODE_CACHE_MB`) nor half
//! the free disk ([`room`]): what would ([`estimate`]: the original's size
//! when copied, 9 Mbit/s over its length when encoded) is refused before it
//! starts, and one that grows past it is stopped. A video whose conversion
//! failed (unreadable, too long or large, ffmpeg failed or was killed by the
//! memory limit, stopped) is not tried again for [`FAILED_FOR`]. ffmpeg reads
//! the video only through the `file` protocol and only with the
//! MP4/QuickTime and Matroska/WebM demuxers (as the thumbnails,
//! `crate::ocr::video`); no argument comes from the user. One video per user
//! at a time is written out for ffmpeg and probed.
//!
//! **Cache.** `DATA_DIR/<user>/video-transcode/<sha256 of the
//! video>-<SETTINGS>.mp4`: the same video in chat, Files and mail is
//! converted once; a change of [`SETTINGS`] leaves the old files to age out.
//! At most `VIDEO_TRANSCODE_CACHE_MB` per user (the least recently viewed
//! go first), none kept longer than [`MAX_AGE`] after it was last viewed
//! ([`maintain`], from the per-user maintenance loop of `crate::body_cache`;
//! the files of conversions waiting or running stay). Where a chat video or
//! mail attachment came from is noted beside it ([`Source`], `<id>.ref`), so
//! a later view finds the conversion without fetching the original.
//! Left out of exports; goes with the user's directory.
//!
//! Available ([`available`], capability `video_transcode`) only where ffmpeg
//! and ffprobe are installed with x264 and the `zscale` and `tonemap`
//! filters: the Rave and all-in-one images build such an ffmpeg
//! (deploy/ffmpeg/build.sh); Debian's own ffmpeg package has them too.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use axum::body::{Body, Bytes};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::sync::{oneshot, watch};

use crate::config::AppConfig;
use crate::files::mail_thumbs::UserGate;
use crate::ocr::{self, OcrError, video};

/// The cache directory's name under the user's data directory.
pub const DIR: &str = "video-transcode";
/// What the conversion makes, in the cache files' names: changed when the
/// encoder settings change, so older files are not served (they age out).
pub const SETTINGS: &str = "v1";
/// The long side of the picture at most, pixels.
pub const MAX_LONG: u32 = 1920;
/// The short side at most.
pub const MAX_SHORT: u32 = 1080;
/// Longest video converted.
pub const MAX_SECONDS: f64 = 4.0 * 3600.0;
/// Largest output, bytes, whatever the cache and the disk allow (at most
/// 8 Mbit/s: four hours are about 14 GB, but a video that long rarely comes
/// from a phone).
const MAX_OUTPUT: u64 = 16 << 30;
/// What an encoded video comes to at most per second of it, bytes: x264's
/// 8 Mbit/s cap, the audio and the container, with a margin (the cap is kept
/// over a 16 Mbit buffer, not each second).
const MAX_BYTES_PER_SEC: f64 = 9_000_000.0 / 8.0;
/// The share of the free disk one conversion may fill.
const DISK_SHARE: f64 = 0.5;
/// Cached videos not viewed for this long are removed.
pub const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
/// A `.part` or `.src` file this old that belongs to no conversion the
/// server knows of (left by a server that stopped) is removed by
/// [`maintain`]; so is a source's note ([`Source`]) this old whose video is
/// gone.
const STALE: Duration = Duration::from_secs(6 * 3600);
/// The longest a conversion may run, however well it goes.
pub const MAX_WALL: Duration = Duration::from_secs(8 * 3600);
/// Conversions one user may have waiting for their turn; more are refused
/// as busy (the web app shows the download).
pub const MAX_QUEUED_PER_USER: usize = 2;
/// How long a video whose conversion failed (unreadable, too long or large,
/// ffmpeg failed, stalled, out of memory) is not tried again: views in that
/// time get the error at once, without the original being fetched.
pub const FAILED_FOR: Duration = Duration::from_secs(3600);
/// Failures remembered at most (the oldest go first).
const MAX_FAILED: usize = 10_000;
/// Threads for ffmpeg's decoder, filters and encoder each. Every thread
/// costs address space (its stack, a malloc arena, x264's frame buffers),
/// and the worker's limit is on address space: with two each, a 4K HEVC
/// Main 10 HLG video tone mapped to 1080p peaks at about 870 MB of it (520 MB
/// resident) and converts at about 1.6× its speed on a modern CPU; three or
/// four make x264 fail to allocate under the default 1 GB `OCR_MEMORY_MB`.
pub const THREADS: usize = 2;
/// What a reader reads at a time.
const CHUNK: usize = 64 * 1024;

/// HDR transfer functions: PQ (HDR10, Dolby Vision) and HLG.
const HDR_TRANSFERS: &[&str] = &["smpte2084", "arib-std-b67"];
/// Audio an MP4 carries that every browser plays.
const COPIED_AUDIO: &[&str] = &["aac", "mp3"];

/// ffmpeg and ffprobe with what the conversion needs.
#[derive(Clone, Debug)]
pub struct Tools {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
}

impl Tools {
    /// These two, if ffmpeg has x264 and the `zscale` and `tonemap` filters.
    pub fn check(ffmpeg: &Path, ffprobe: &Path) -> Option<Self> {
        let list = |what: &str| {
            std::process::Command::new(ffmpeg)
                .args(["-hide_banner", what])
                .env_clear()
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default()
        };
        let has = |text: &str, name: &str| text.lines().any(|l| l.split_whitespace().nth(1) == Some(name));
        let (encoders, filters) = (list("-encoders"), list("-filters"));
        (has(&encoders, "libx264") && has(&filters, "zscale") && has(&filters, "tonemap"))
            .then(|| Self { ffmpeg: ffmpeg.to_path_buf(), ffprobe: ffprobe.to_path_buf() })
    }
}

static TOOLS: LazyLock<Option<Tools>> = LazyLock::new(|| {
    let (ffmpeg, ffprobe) = video::tools()?;
    Tools::check(ffmpeg, ffprobe?)
});

/// Whether this server converts videos (capability `video_transcode`).
pub fn available() -> bool {
    TOOLS.is_some()
}

// ---------------------------------------------------------------------------
// What ffprobe says, and what is done with it
// ---------------------------------------------------------------------------

/// A video's first video and audio streams, as ffprobe gives them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Probe {
    pub video: Option<VideoStream>,
    pub audio: Option<AudioStream>,
    /// Seconds, when known.
    pub duration: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VideoStream {
    pub index: u32,
    pub codec: String,
    pub pix_fmt: String,
    pub width: u32,
    pub height: u32,
    /// `color_transfer`, `color_primaries`, `color_space` (empty: unknown).
    pub transfer: String,
    pub primaries: String,
    pub matrix: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AudioStream {
    pub index: u32,
    pub codec: String,
}

impl VideoStream {
    /// HDR: PQ or HLG.
    pub fn hdr(&self) -> bool {
        HDR_TRANSFERS.contains(&self.transfer.as_str())
    }

    /// 8-bit 4:2:0, what every browser decodes.
    pub fn eight_bit_420(&self) -> bool {
        matches!(self.pix_fmt.as_str(), "yuv420p" | "yuvj420p")
    }

    /// Within [`MAX_LONG`]×[`MAX_SHORT`], either way up.
    pub fn within_cap(&self) -> bool {
        self.width.max(self.height) <= MAX_LONG && self.width.min(self.height) <= MAX_SHORT
    }

    /// Whether browsers play this video stream as it is: H.264, VP8, VP9 or
    /// AV1, 8-bit 4:2:0, not HDR (the web app tries the original first; this
    /// is what the server reports along).
    pub fn browsers_play(&self) -> bool {
        matches!(self.codec.as_str(), "h264" | "vp8" | "vp9" | "av1") && self.eight_bit_420() && !self.hdr()
    }
}

/// ffprobe's JSON (`-print_format json -show_entries ...`) as a [`Probe`].
pub fn parse_probe(json: &[u8]) -> Option<Probe> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let s = |x: &serde_json::Value| x.as_str().unwrap_or("").to_ascii_lowercase();
    let n = |x: &serde_json::Value| x.as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
    let mut probe = Probe {
        duration: v["format"]["duration"].as_str().and_then(|d| d.parse::<f64>().ok()).filter(|d| d.is_finite() && *d > 0.0),
        ..Default::default()
    };
    for st in v["streams"].as_array()? {
        let index = n(&st["index"]);
        match st["codec_type"].as_str() {
            // A cover picture is not the video.
            Some("video") if probe.video.is_none() && st["disposition"]["attached_pic"].as_u64() != Some(1) => {
                probe.video = Some(VideoStream {
                    index,
                    codec: s(&st["codec_name"]),
                    pix_fmt: s(&st["pix_fmt"]),
                    width: n(&st["width"]),
                    height: n(&st["height"]),
                    transfer: s(&st["color_transfer"]),
                    primaries: s(&st["color_primaries"]),
                    matrix: s(&st["color_space"]),
                });
            }
            Some("audio") if probe.audio.is_none() => probe.audio = Some(AudioStream { index, codec: s(&st["codec_name"]) }),
            _ => {}
        }
    }
    Some(probe)
}

/// How the video stream is made.
#[derive(Debug, Clone, PartialEq)]
pub enum VideoPlan {
    /// Into the new MP4 as it is.
    Copy,
    /// Through this filter graph and x264; `hdr`: tone mapped, tagged BT.709.
    Encode { filter: String, hdr: bool },
}

/// How the audio stream is made.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AudioPlan {
    None,
    Copy,
    Aac,
}

/// What ffmpeg is asked to do with a video.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub video_index: u32,
    pub video: VideoPlan,
    pub audio_index: Option<u32>,
    pub audio: AudioPlan,
    /// The video's length in seconds, when known.
    pub duration: Option<f64>,
    /// Whether browsers play the original's video as it is.
    pub browsers_play: bool,
}

/// Why a video is not converted.
#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    /// No video stream ffmpeg reads.
    NoVideo,
    /// Longer than [`MAX_SECONDS`].
    TooLong,
}

/// The scaling filter: at most [`MAX_LONG`]×[`MAX_SHORT`] (upright videos the
/// other way round), never larger than it is, even sides (4:2:0).
fn scale_filter() -> String {
    format!(
        "scale=w='min(iw,if(gte(iw,ih),{MAX_LONG},{MAX_SHORT}))':h='min(ih,if(gte(iw,ih),{MAX_SHORT},{MAX_LONG}))':force_original_aspect_ratio=decrease:force_divisible_by=2"
    )
}

/// A colour value ffprobe gave, if it is one zscale knows (else `default`).
fn zscale_value<'a>(value: &'a str, known: &[&str], default: &'a str) -> &'a str {
    if known.contains(&value) { value } else { default }
}

/// The filter graph for `v`: scaled, and HDR tone mapped to SDR BT.709.
fn encode_filter(v: &VideoStream) -> String {
    let scale = scale_filter();
    if !v.hdr() {
        return format!("{scale},format=yuv420p");
    }
    let tin = v.transfer.as_str();
    let pin = zscale_value(&v.primaries, &["bt2020", "bt709", "smpte432", "smpte431"], "bt2020");
    let min = zscale_value(&v.matrix, &["bt2020nc", "bt2020c", "bt709"], "bt2020nc");
    format!(
        "{scale},zscale=tin={tin}:pin={pin}:min={min}:t=linear:npl=100:p={pin},format=gbrpf32le,zscale=p=bt709,\
         tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p"
    )
}

/// What to do with the video `p` describes.
pub fn plan(p: &Probe) -> Result<Plan, Refusal> {
    let v = p.video.as_ref().filter(|v| v.width > 0 && v.height > 0 && !v.codec.is_empty()).ok_or(Refusal::NoVideo)?;
    if p.duration.is_some_and(|d| d > MAX_SECONDS) {
        return Err(Refusal::TooLong);
    }
    let video = if v.codec == "h264" && v.eight_bit_420() && !v.hdr() && v.within_cap() {
        VideoPlan::Copy
    } else {
        VideoPlan::Encode { filter: encode_filter(v), hdr: v.hdr() }
    };
    let (audio_index, audio) = match &p.audio {
        None => (None, AudioPlan::None),
        Some(a) if COPIED_AUDIO.contains(&a.codec.as_str()) => (Some(a.index), AudioPlan::Copy),
        Some(a) => (Some(a.index), AudioPlan::Aac),
    };
    Ok(Plan { video_index: v.index, video, audio_index, audio, duration: p.duration, browsers_play: v.browsers_play() })
}

/// [`THREADS`], or one on a single CPU.
fn threads() -> usize {
    std::thread::available_parallelism().map_or(THREADS, |n| n.get()).clamp(1, THREADS)
}

/// ffmpeg's arguments for `plan` on `input`: a fragmented MP4 to stdout.
pub fn ffmpeg_args(input: &Path, plan: &Plan, threads: usize) -> Vec<OsString> {
    let t = threads.to_string();
    // Progress (`out_time_us=`) to stderr with the errors: how the watch
    // judges a conversion ([`Watch`]).
    let mut args: Vec<OsString> =
        ["-nostdin", "-hide_banner", "-nostats", "-loglevel", "error", "-progress", "pipe:2", "-threads", &t, "-filter_threads", &t].map(Into::into).to_vec();
    args.extend(video::input_args());
    args.extend(["-i".into(), video::file_url(input)]);
    args.extend(["-map".into(), format!("0:{}", plan.video_index).into()]);
    if let Some(a) = plan.audio_index {
        args.extend(["-map".into(), format!("0:{a}").into()]);
    }
    args.extend(["-sn", "-dn", "-map_metadata", "-1", "-map_chapters", "-1"].map(Into::into));
    match &plan.video {
        VideoPlan::Copy => args.extend(["-c:v", "copy"].map(Into::into)),
        VideoPlan::Encode { filter, hdr } => {
            args.extend(["-vf".into(), filter.into()]);
            args.extend(
                [
                    "-c:v",
                    "libx264",
                    "-threads",
                    &t,
                    "-preset",
                    "veryfast",
                    "-crf",
                    "23",
                    "-maxrate",
                    "8M",
                    "-bufsize",
                    "16M",
                    "-profile:v",
                    "high",
                    // A fragment starts at each keyframe: one every 2 s, so
                    // the first plays soon and the stream keeps coming.
                    "-force_key_frames",
                    "expr:gte(t,n_forced*2)",
                ]
                .map(Into::into),
            );
            if *hdr {
                args.extend(["-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709"].map(Into::into));
            }
        }
    }
    match plan.audio {
        AudioPlan::None => args.push("-an".into()),
        AudioPlan::Copy => args.extend(["-c:a", "copy"].map(Into::into)),
        AudioPlan::Aac => args.extend(["-c:a", "aac", "-b:a", "160k", "-ac", "2"].map(Into::into)),
    }
    args.extend(["-movflags", "frag_keyframe+empty_moov+default_base_moof", "-f", "mp4", "pipe:1"].map(Into::into));
    args
}

/// ffprobe on `input`, under the worker's limits.
pub async fn probe(ffprobe: &Path, input: &Path) -> Result<Probe, OcrError> {
    let mut args: Vec<OsString> = ["-v", "error", "-print_format", "json"].map(Into::into).to_vec();
    args.extend(video::input_args());
    args.extend(
        [
            "-show_entries",
            "stream=index,codec_type,codec_name,pix_fmt,width,height,color_transfer,color_primaries,color_space:stream_disposition=attached_pic:format=duration",
        ]
        .map(Into::into),
    );
    args.push(video::file_url(input));
    let run = ocr::run_limited(ffprobe, &args, &[], &ocr::render::worker_limits(), 256 * 1024).await?;
    match run.code() {
        Some(0) => parse_probe(&run.out).ok_or_else(|| OcrError::Unreadable("ffprobe gave no streams".into())),
        Some(_) => Err(OcrError::Unreadable(format!("ffprobe: {}", run.diag().lines().next().unwrap_or("")))),
        None => Err(OcrError::Failed("ffprobe killed by a signal".into())),
    }
}

// ---------------------------------------------------------------------------
// Watching a conversion
// ---------------------------------------------------------------------------

/// The video time ffmpeg's `-progress` line `line` reports, in seconds
/// (`out_time_us=`; `N/A` before the first packet).
pub fn progress_time(line: &str) -> Option<f64> {
    let us = line.trim().strip_prefix("out_time_us=")?.parse::<i64>().ok()?;
    (us >= 0).then(|| us as f64 / 1e6)
}

/// A line of ffmpeg's `-progress` (`key=value`), not an error message.
fn is_progress_line(line: &str) -> bool {
    line.split_once('=').is_some_and(|(k, _)| !k.is_empty() && k.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
}

/// How a conversion is watched while it runs: judged by what it does, not
/// by a time set from the video's length (a slow CPU is not a failure as
/// long as the video comes).
#[derive(Debug, Clone, Copy)]
pub struct Watch {
    /// How often it is looked at.
    pub poll: Duration,
    /// Nobody has followed it for this long: stopped (a viewer who went away
    /// and did not come back). Waiting for its turn, it is given up as soon as
    /// nobody follows it.
    pub unwatched: Duration,
    /// Neither output nor progress for this long: stopped.
    pub stall: Duration,
    /// From this long after the start ...
    pub pace_grace: Duration,
    /// ... slower than this share of real time over the time since: stopped.
    pub min_pace: f64,
    /// Never longer than this.
    pub max_wall: Duration,
}

impl Default for Watch {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(2),
            unwatched: Duration::from_secs(30),
            stall: Duration::from_secs(120),
            pace_grace: Duration::from_secs(120),
            min_pace: 0.1,
            max_wall: MAX_WALL,
        }
    }
}

/// Why a running conversion was stopped.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stop {
    /// Nobody followed it for [`Watch::unwatched`].
    Unwatched,
    /// No output or progress for [`Watch::stall`].
    Stalled,
    /// Slower than [`Watch::min_pace`].
    TooSlow,
    /// Longer than [`Watch::max_wall`].
    TooLong,
}

impl Stop {
    fn why(self) -> &'static str {
        match self {
            Stop::Unwatched => "nobody is watching",
            Stop::Stalled => "no progress",
            Stop::TooSlow => "slower than a tenth of real time",
            Stop::TooLong => "took too long",
        }
    }
}

/// What the watch keeps of one conversion.
#[derive(Debug, Clone)]
struct Watcher {
    started: Instant,
    /// Last time someone followed it.
    seen: Instant,
    /// Last time it wrote or progressed.
    moved: Instant,
    written: u64,
    media: f64,
}

impl Watcher {
    fn new(now: Instant) -> Self {
        Self { started: now, seen: now, moved: now, written: 0, media: 0.0 }
    }

    /// The verdict at `now` with `readers` following, `written` bytes out
    /// and `media` seconds of the video done.
    fn check(&mut self, w: &Watch, now: Instant, readers: usize, written: u64, media: f64) -> Option<Stop> {
        if readers > 0 {
            self.seen = now;
        }
        if written > self.written || media > self.media {
            self.moved = now;
            self.written = self.written.max(written);
            self.media = self.media.max(media);
        }
        let ran = now.saturating_duration_since(self.started);
        if ran >= w.max_wall {
            Some(Stop::TooLong)
        } else if now.saturating_duration_since(self.seen) >= w.unwatched {
            Some(Stop::Unwatched)
        } else if now.saturating_duration_since(self.moved) >= w.stall {
            Some(Stop::Stalled)
        } else if ran > w.pace_grace && self.media < (ran - w.pace_grace).as_secs_f64() * w.min_pace {
            Some(Stop::TooSlow)
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// The queue: one conversion at a time, users in turn
// ---------------------------------------------------------------------------

#[derive(Default)]
struct QueueState {
    /// A conversion holds the turn.
    busy: bool,
    next_id: u64,
    /// Users with conversions waiting, in the order they get the turn.
    turns: VecDeque<String>,
    /// Each user's waiting conversions, oldest first.
    waiting: HashMap<String, VecDeque<(u64, oneshot::Sender<Turn>)>>,
}

impl QueueState {
    /// The next user's oldest waiting conversion; that user goes to the back.
    fn pop_next(&mut self) -> Option<oneshot::Sender<Turn>> {
        while let Some(user) = self.turns.pop_front() {
            let Some(list) = self.waiting.get_mut(&user) else { continue };
            let Some((_, tx)) = list.pop_front() else {
                self.waiting.remove(&user);
                continue;
            };
            if list.is_empty() {
                self.waiting.remove(&user);
            } else {
                self.turns.push_back(user);
            }
            return Some(tx);
        }
        None
    }

    fn remove(&mut self, user: &str, id: u64) {
        if let Some(list) = self.waiting.get_mut(user) {
            list.retain(|(i, _)| *i != id);
            if list.is_empty() {
                self.waiting.remove(user);
                self.turns.retain(|u| u != user);
            }
        }
    }
}

/// The server's conversions in line: one runs, the others wait; whose
/// turn is next goes round the users waiting (one user's many videos never
/// keep another's waiting for more than one of them), and a user waits
/// with at most [`MAX_QUEUED_PER_USER`].
#[derive(Clone, Default)]
struct Queue(Arc<Mutex<QueueState>>);

/// The turn to convert, given on to the next in line when dropped.
struct Turn(Option<Queue>);

impl Drop for Turn {
    fn drop(&mut self) {
        if let Some(q) = self.0.take() {
            q.release();
        }
    }
}

/// A place in the line: [`Ticket::wait`] for the turn; dropped, the place
/// is given up.
struct Ticket {
    queue: Queue,
    ready: Option<Turn>,
    waiting: Option<(String, u64, oneshot::Receiver<Turn>)>,
}

/// The user has [`MAX_QUEUED_PER_USER`] conversions waiting.
#[derive(Debug)]
struct Full;

impl Queue {
    fn lock(&self) -> std::sync::MutexGuard<'_, QueueState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Conversions `user` has waiting.
    fn queued(&self, user: &str) -> usize {
        self.lock().waiting.get(user).map_or(0, VecDeque::len)
    }

    /// A place in the line for `user` (the turn at once when nobody holds it).
    fn enqueue(&self, user: &str) -> Result<Ticket, Full> {
        let mut s = self.lock();
        if !s.busy {
            s.busy = true;
            return Ok(Ticket { queue: self.clone(), ready: Some(Turn(Some(self.clone()))), waiting: None });
        }
        if s.waiting.get(user).map_or(0, VecDeque::len) >= MAX_QUEUED_PER_USER {
            return Err(Full);
        }
        let id = s.next_id;
        s.next_id += 1;
        let (tx, rx) = oneshot::channel();
        s.waiting.entry(user.to_string()).or_default().push_back((id, tx));
        if !s.turns.iter().any(|u| u == user) {
            s.turns.push_back(user.to_string());
        }
        Ok(Ticket { queue: self.clone(), ready: None, waiting: Some((user.to_string(), id, rx)) })
    }

    /// The turn to the next one waiting, else free.
    fn release(&self) {
        loop {
            let next = {
                let mut s = self.lock();
                match s.pop_next() {
                    Some(tx) => tx,
                    None => {
                        s.busy = false;
                        return;
                    }
                }
            };
            match next.send(Turn(Some(self.clone()))) {
                Ok(()) => return,
                // That one gave up meanwhile: the one after.
                Err(mut turn) => {
                    turn.0 = None;
                }
            }
        }
    }
}

impl Ticket {
    /// The turn; `None` if the line went away (never while the server runs).
    async fn wait(&mut self) -> Option<Turn> {
        if let Some(t) = self.ready.take() {
            return Some(t);
        }
        let (_, _, rx) = self.waiting.as_mut()?;
        let turn = rx.await.ok();
        // Taken off the line by the one who gave the turn.
        self.waiting = None;
        turn
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if let Some((user, id, _)) = self.waiting.take() {
            self.queue.lock().remove(&user, id);
        }
    }
}

// ---------------------------------------------------------------------------
// Conversions and the cache
// ---------------------------------------------------------------------------

/// What a conversion writes as it goes.
#[derive(Debug, Clone, Default)]
struct Progress {
    /// Bytes in the `.part` file.
    written: u64,
    /// How it ended; `None` while it runs.
    end: Option<Result<(), String>>,
}

/// A conversion waiting or running: its `.part` file, the source Rave wrote
/// for it, its progress.
struct Job {
    part: PathBuf,
    source: Option<PathBuf>,
    progress: watch::Receiver<Progress>,
}

/// Where a video comes from.
pub enum Input {
    /// A file Rave keeps (a Files blob): read where it is.
    File(PathBuf),
    /// Bytes (a chat file, a mail attachment): written to the cache
    /// directory for ffmpeg (MP4 keeps its index at the end, which a pipe
    /// cannot seek to), removed after.
    Bytes(Vec<u8>),
}

/// What [`Transcoder::open`] gives.
pub enum Output {
    /// The finished MP4, to serve with ranges.
    Cached(PathBuf),
    /// The MP4 as it is being made: a body that follows the conversion to
    /// its end (or ends in an error when the conversion fails).
    Live(Body),
}

#[derive(Debug, Clone)]
pub enum TranscodeError {
    /// Not a video ffmpeg reads (or no picture in it).
    Unreadable,
    /// Longer than [`MAX_SECONDS`].
    TooLong,
    /// Its conversion would be larger than the user's cache or the free disk allows.
    TooLarge,
    /// The user has [`MAX_QUEUED_PER_USER`] conversions waiting already.
    Busy,
    /// Anything else (a disk error, ffprobe or ffmpeg failed).
    Failed(String),
}

/// Where a video given as bytes came from (a chat message's file, a mail
/// attachment): noted in the cache with the video's key and name
/// (`<id>.ref`), so a later view finds the conversion, or its recent
/// failure, without fetching the original again.
#[derive(Debug, Clone, PartialEq)]
pub struct Source(String);

impl Source {
    fn of(kind: &str, parts: &[&str]) -> Self {
        let mut h = Sha256::new();
        h.update(b"video-source-v1\0");
        h.update(kind.as_bytes());
        for p in parts {
            h.update(b"\0");
            h.update(p.as_bytes());
        }
        Self(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }

    /// A chat message's file: room, event, the file's `mxc://` (a media
    /// edit's new file is another source).
    #[cfg_attr(not(feature = "matrix"), allow(dead_code))]
    pub fn chat(room: &str, event_id: &str, mxc: &str) -> Self {
        Self::of("chat", &[room, event_id, mxc])
    }

    /// Part `part` of message `uid` in `folder` under `uid_validity` (known,
    /// not 0): the same for as long as that message exists.
    pub fn mail(folder: &str, uid_validity: u32, uid: u32, part: usize) -> Self {
        Self::of("mail", &[folder, &uid_validity.to_string(), &uid.to_string(), &part.to_string()])
    }

    fn file(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.ref", self.0))
    }
}

/// The server's video conversions.
pub struct Transcoder {
    tools: Tools,
    /// What each user's cache may hold.
    cache_bytes: u64,
    /// Conversions waiting or running, by their final path.
    jobs: Mutex<HashMap<PathBuf, Arc<Job>>>,
    /// One conversion at a time, users in turn.
    queue: Queue,
    /// Recent failures by final path: when, and what.
    failed: Mutex<HashMap<PathBuf, (Instant, TranscodeError)>>,
    /// One video read and probed at a time per user (the original written
    /// for ffmpeg, ffprobe run).
    probes: UserGate,
    watch: Watch,
}

/// `VIDEO_TRANSCODE_CACHE_MB` in bytes, from [`init`].
static CACHE_BYTES: OnceLock<u64> = OnceLock::new();

static GLOBAL: LazyLock<Option<Transcoder>> =
    LazyLock::new(|| TOOLS.clone().map(|tools| Transcoder::new(tools, CACHE_BYTES.get().copied().unwrap_or(2000 << 20))));

/// The cache's size from the config (`VIDEO_TRANSCODE_CACHE_MB`), before
/// the first conversion.
pub fn init(config: &AppConfig) {
    let _ = CACHE_BYTES.set(config.video_transcode_cache_mb.saturating_mul(1 << 20));
}

/// The server's transcoder; `None` without ffmpeg.
pub fn global() -> Option<&'static Transcoder> {
    GLOBAL.as_ref()
}

/// The hex SHA-256 of `data`: the cache key of a video given as bytes (the
/// same as a Files blob's name, so a video in chat and in Files is one).
pub fn content_key(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// A cache key: 64 lower-case hex digits.
fn valid_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Mark `path` as viewed now (the cache goes by modification time).
fn touch(path: &Path) {
    if let Ok(f) = std::fs::OpenOptions::new().append(true).open(path) {
        let _ = f.set_modified(SystemTime::now());
    }
}

/// The most a video's conversion may come to, when it can be told before:
/// about the original's size when its video is copied, the bitrate cap over
/// its length when it is encoded.
pub fn estimate(plan: &Plan, source_len: u64) -> Option<u64> {
    match plan.video {
        VideoPlan::Copy => Some(source_len),
        VideoPlan::Encode { .. } => plan.duration.map(|d| (d * MAX_BYTES_PER_SEC).ceil() as u64),
    }
}

/// Room for one conversion: the user's whole cache (a larger one would only
/// push everything out and be removed itself; with a cache of 0 nothing is
/// kept, and only the disk counts), [`DISK_SHARE`] of the free disk, and
/// [`MAX_OUTPUT`].
pub fn room(cache_bytes: u64, free_disk: Option<u64>) -> u64 {
    let mut room = MAX_OUTPUT;
    if cache_bytes > 0 {
        room = room.min(cache_bytes);
    }
    if let Some(free) = free_disk {
        room = room.min((free as f64 * DISK_SHARE) as u64);
    }
    room
}

impl Transcoder {
    pub fn new(tools: Tools, cache_bytes: u64) -> Self {
        Self::with_watch(tools, cache_bytes, Watch::default())
    }

    pub fn with_watch(tools: Tools, cache_bytes: u64, watch: Watch) -> Self {
        Self {
            tools,
            cache_bytes,
            jobs: Mutex::default(),
            queue: Queue::default(),
            failed: Mutex::default(),
            probes: UserGate::new(1),
            watch,
        }
    }

    fn lock_jobs(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Arc<Job>>> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The key and name of the video last seen from `source`, if noted.
    pub fn recall(&self, data_dir: &Path, user_hash: &str, source: &Source) -> Option<(String, String)> {
        let dir = user_dir(data_dir, user_hash)?;
        let file = source.file(&dir);
        let text = std::fs::read_to_string(&file).ok()?;
        let (key, name) = text.split_once('\n').unwrap_or((text.as_str(), ""));
        if !valid_key(key) {
            return None;
        }
        touch(&file);
        Some((key.to_string(), name.to_string()))
    }

    /// Note that `source` is the video `key`, named `name`.
    fn remember(dir: &Path, source: &Source, key: &str, name: &str) {
        let file = source.file(dir);
        let name: String = name.chars().filter(|c| !c.is_control()).take(255).collect();
        let tmp = dir.join(format!("{}.{:08x}.tmp", source.0, rand::random::<u32>()));
        if std::fs::write(&tmp, format!("{key}\n{name}")).is_ok() && std::fs::rename(&tmp, &file).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    /// What is known of the video `key` without having it: its finished
    /// conversion, the one running, or its recent failure. `None`: it has to
    /// be converted ([`Transcoder::open`]).
    pub fn ready(&self, data_dir: &Path, user_hash: &str, key: &str) -> Option<Result<Output, TranscodeError>> {
        if !valid_key(key) {
            return None;
        }
        let done = user_dir(data_dir, user_hash)?.join(format!("{key}-{SETTINGS}.mp4"));
        if let Some(e) = self.failure(&done) {
            return Some(Err(e));
        }
        self.existing(&done).map(Ok)
    }

    /// The finished file of `key`, if there is one (for `If-None-Match`).
    pub fn finished(&self, data_dir: &Path, user_hash: &str, key: &str) -> bool {
        valid_key(key)
            && user_dir(data_dir, user_hash)
                .map(|d| d.join(format!("{key}-{SETTINGS}.mp4")))
                .is_some_and(|done| std::fs::metadata(done).is_ok_and(|m| m.is_file() && m.len() > 0))
    }

    /// The recent failure of `done`, if any.
    fn failure(&self, done: &Path) -> Option<TranscodeError> {
        let mut failed = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        match failed.get(done) {
            Some((at, e)) if at.elapsed() < FAILED_FOR => Some(e.clone()),
            Some(_) => {
                failed.remove(done);
                None
            }
            None => None,
        }
    }

    /// Remember that `done` failed with `e`.
    fn fail(&self, done: &Path, e: &TranscodeError) {
        let mut failed = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        if failed.len() >= MAX_FAILED {
            failed.retain(|_, (at, _)| at.elapsed() < FAILED_FOR);
            if failed.len() >= MAX_FAILED
                && let Some(oldest) = failed.iter().min_by_key(|(_, (at, _))| *at).map(|(p, _)| p.clone())
            {
                failed.remove(&oldest);
            }
        }
        failed.insert(done.to_path_buf(), (Instant::now(), e.clone()));
    }

    /// The video `input` (whose content hash is `key`) of `user_hash` (under
    /// `data_dir`) as an MP4 browsers play: the cached one, the one being
    /// made, or a new conversion started now (or waiting for its turn).
    /// `seen`: where the bytes came from and what the video is called, noted
    /// for [`Transcoder::recall`].
    pub async fn open(&'static self, data_dir: &Path, user_hash: &str, key: &str, input: Input, seen: Option<(&Source, &str)>) -> Result<Output, TranscodeError> {
        if !valid_key(key) {
            return Err(TranscodeError::Failed("bad content key".into()));
        }
        let dir = user_dir(data_dir, user_hash).ok_or_else(|| TranscodeError::Failed("no such user".into()))?;
        let done = dir.join(format!("{key}-{SETTINGS}.mp4"));
        tokio::fs::create_dir_all(&dir).await.map_err(|e| TranscodeError::Failed(e.to_string()))?;
        if let Some((source, name)) = seen {
            Self::remember(&dir, source, key, name);
        }
        if let Some(e) = self.failure(&done) {
            return Err(e);
        }
        if let Some(out) = self.existing(&done) {
            return Ok(out);
        }
        if self.queue.queued(user_hash) >= MAX_QUEUED_PER_USER {
            return Err(TranscodeError::Busy);
        }
        // One at a time per user from here: the original written, ffprobe.
        let _probing = self.probes.slot(user_hash).await;
        // Started (or failed) by another request while this one waited.
        if let Some(e) = self.failure(&done) {
            return Err(e);
        }
        if let Some(out) = self.existing(&done) {
            return Ok(out);
        }
        let (source, ours) = match input {
            Input::File(p) => (p, false),
            Input::Bytes(data) => {
                let p = dir.join(format!("{key}.{:08x}.src", rand::random::<u32>()));
                tokio::fs::write(&p, &data).await.map_err(|e| TranscodeError::Failed(e.to_string()))?;
                (p, true)
            }
        };
        let source = SourceFile { path: source, ours };
        let refused = |e: TranscodeError| {
            self.fail(&done, &e);
            Err(e)
        };
        let plan = match probe(&self.tools.ffprobe, &source.path).await {
            Ok(p) => match plan(&p) {
                Ok(plan) => plan,
                Err(Refusal::NoVideo) => return refused(TranscodeError::Unreadable),
                Err(Refusal::TooLong) => return refused(TranscodeError::TooLong),
            },
            Err(OcrError::Unreadable(_)) => return refused(TranscodeError::Unreadable),
            Err(e) => return Err(TranscodeError::Failed(e.to_string())),
        };
        let source_len = tokio::fs::metadata(&source.path).await.map(|m| m.len()).unwrap_or(0);
        let limit = room(self.cache_bytes, crate::body_cache::free_bytes(&dir));
        if estimate(&plan, source_len).is_some_and(|e| e > limit) {
            return refused(TranscodeError::TooLarge);
        }
        self.start(done, user_hash, source, plan, limit)
    }

    /// A conversion of `source` by `plan` into `done`, in line for its turn,
    /// with `limit` bytes of room; or the one already there.
    fn start(&'static self, done: PathBuf, user_hash: &str, source: SourceFile, plan: Plan, limit: u64) -> Result<Output, TranscodeError> {
        let mut jobs = self.lock_jobs();
        if let Some(job) = jobs.get(&done) {
            return attach(job).map_err(|e| TranscodeError::Failed(e.to_string()));
        }
        let ticket = self.queue.enqueue(user_hash).map_err(|Full| TranscodeError::Busy)?;
        let stem = done.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let part = done.with_file_name(format!("{stem}.{:08x}.part", rand::random::<u32>()));
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&part).map_err(|e| TranscodeError::Failed(e.to_string()))?;
        let (tx, rx) = watch::channel(Progress::default());
        let job = Arc::new(Job { part: part.clone(), source: source.ours.then(|| source.path.clone()), progress: rx });
        jobs.insert(done.clone(), Arc::clone(&job));
        let out = attach(&job).map_err(|e| TranscodeError::Failed(e.to_string()));
        drop(jobs);
        let run = Run { transcoder: self, done, part, tx, finished: false };
        tokio::spawn(run.go(tokio::fs::File::from_std(file), source, plan, ticket, limit));
        out
    }

    /// The finished file, or the conversion running for it.
    fn existing(&self, done: &Path) -> Option<Output> {
        let jobs = self.lock_jobs();
        if let Some(job) = jobs.get(done) {
            return attach(job).ok();
        }
        drop(jobs);
        if std::fs::metadata(done).is_ok_and(|m| m.is_file() && m.len() > 0) {
            touch(done);
            return Some(Output::Cached(done.to_path_buf()));
        }
        None
    }

    /// Remove the user's cached videos not viewed for [`MAX_AGE`], leftovers
    /// of conversions the server does not know of, notes of sources whose
    /// video is gone, then the least recently viewed over the size limit;
    /// `keep` (just made) stays.
    fn trim(&self, dir: &Path, keep: Option<&Path>) {
        let known: Vec<PathBuf> = {
            let jobs = self.lock_jobs();
            jobs.values().flat_map(|j| std::iter::once(j.part.clone()).chain(j.source.clone())).collect()
        };
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        let now = SystemTime::now();
        let age = |m: &std::fs::Metadata| now.duration_since(m.modified().unwrap_or(now)).unwrap_or_default();
        let mut kept: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        let mut refs: Vec<(PathBuf, std::fs::Metadata)> = Vec::new();
        for e in entries.flatten() {
            let (path, Ok(meta)) = (e.path(), e.metadata()) else { continue };
            if !meta.is_file() || keep == Some(path.as_path()) {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name.ends_with(".ref") {
                refs.push((path, meta));
                continue;
            }
            let finished = name.ends_with(".mp4");
            let stale = if finished { age(&meta) > MAX_AGE } else { !known.contains(&path) && age(&meta) > STALE };
            if stale {
                let _ = std::fs::remove_file(&path);
            } else if finished {
                kept.push((meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len(), path));
            }
        }
        let keep_len = keep.and_then(|k| std::fs::metadata(k).ok()).map_or(0, |m| m.len());
        let mut total: u64 = kept.iter().map(|(_, len, _)| len).sum::<u64>() + keep_len;
        kept.sort();
        for (_, len, path) in kept {
            if total <= self.cache_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
            }
        }
        // A source's note: kept while its video is (or a failure of it may
        // still be remembered), else for [`STALE`].
        for (path, meta) in refs {
            let video = std::fs::read_to_string(&path)
                .ok()
                .and_then(|t| t.split('\n').next().filter(|k| valid_key(k)).map(|k| dir.join(format!("{k}-{SETTINGS}.mp4"))));
            let alive = video.is_some_and(|v| v.is_file());
            if age(&meta) > MAX_AGE || (!alive && age(&meta) > STALE) {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

/// The user's cache directory; `None` for a user hash that is not one or a
/// user without a directory (being deleted).
fn user_dir(data_dir: &Path, user_hash: &str) -> Option<PathBuf> {
    if !crate::db::pool::valid_user_hash(user_hash) {
        return None;
    }
    let user = data_dir.join(user_hash);
    user.is_dir().then(|| user.join(DIR))
}

/// A reader of a running conversion: its `.part` file from the start.
fn attach(job: &Job) -> std::io::Result<Output> {
    let file = std::fs::File::open(&job.part)?;
    Ok(Output::Live(follow(tokio::fs::File::from_std(file), job.progress.clone())))
}

/// The body that reads `file` as the conversion writes it, to its end.
fn follow(file: tokio::fs::File, progress: watch::Receiver<Progress>) -> Body {
    struct Reader {
        file: tokio::fs::File,
        progress: watch::Receiver<Progress>,
        buf: Vec<u8>,
        over: bool,
    }
    let start = Reader { file, progress, buf: vec![0; CHUNK], over: false };
    let stream = futures::stream::unfold(start, |mut r| async move {
        if r.over {
            return None;
        }
        loop {
            // How it stands before reading: a conversion that has ended
            // wrote all it will before saying so.
            let end = r.progress.borrow_and_update().end.clone();
            match r.file.read(&mut r.buf).await {
                Ok(0) => {}
                Ok(n) => {
                    let chunk = Bytes::copy_from_slice(&r.buf[..n]);
                    return Some((Ok(chunk), r));
                }
                Err(e) => {
                    r.over = true;
                    return Some((Err(e), r));
                }
            }
            match end {
                Some(Ok(())) => return None,
                Some(Err(e)) => {
                    r.over = true;
                    return Some((Err(std::io::Error::other(e)), r));
                }
                None => {
                    if r.progress.changed().await.is_err() {
                        r.over = true;
                        return Some((Err(std::io::Error::other("the conversion stopped")), r));
                    }
                }
            }
        }
    });
    Body::from_stream(stream)
}

/// The file ffmpeg reads; removed after when Rave wrote it.
struct SourceFile {
    path: PathBuf,
    ours: bool,
}

impl Drop for SourceFile {
    fn drop(&mut self) {
        if self.ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// How a conversion ended badly.
enum Halt {
    /// Writing the `.part` failed (the disk, not the video).
    Io(std::io::Error),
    /// The output passed the room it had ([`room`]).
    OverLimit,
    Stopped(Stop),
}

/// A conversion in its task. Dropped without having finished (given up,
/// failed, stopped, panicked): the `.part` is removed, the job forgotten
/// and the readers told.
struct Run {
    transcoder: &'static Transcoder,
    done: PathBuf,
    part: PathBuf,
    tx: watch::Sender<Progress>,
    finished: bool,
}

impl Drop for Run {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let mut jobs = self.transcoder.lock_jobs();
        // Only this one (a new conversion of the same video may have begun).
        if jobs.get(&self.done).is_some_and(|j| j.part == self.part) {
            jobs.remove(&self.done);
        }
        let _ = std::fs::remove_file(&self.part);
        drop(jobs);
        self.tx.send_modify(|p| {
            if p.end.is_none() {
                p.end = Some(Err("the conversion failed".into()));
            }
        });
    }
}

impl Run {
    /// Readers following the conversion (the job keeps one receiver itself).
    fn readers(&self) -> usize {
        self.tx.receiver_count().saturating_sub(1)
    }

    /// Given up if nobody follows it, checked with the jobs locked (a new
    /// reader attaches under that lock): forgotten then.
    fn give_up_if_unwatched(&self) -> bool {
        let mut jobs = self.transcoder.lock_jobs();
        if self.readers() > 0 {
            return false;
        }
        if jobs.get(&self.done).is_some_and(|j| j.part == self.part) {
            jobs.remove(&self.done);
        }
        true
    }

    /// Wait for the turn; `None` when nobody follows the conversion any more
    /// (or the line went away).
    async fn turn(&self, ticket: &mut Ticket) -> Option<Turn> {
        let poll = self.transcoder.watch.poll.min(Duration::from_secs(1));
        loop {
            tokio::select! {
                turn = ticket.wait() => return turn,
                () = tokio::time::sleep(poll) => {
                    if self.give_up_if_unwatched() {
                        tracing::debug!("Video conversion given up before its turn: nobody waits for it");
                        return None;
                    }
                }
            }
        }
    }

    async fn go(mut self, mut out: tokio::fs::File, source: SourceFile, plan: Plan, mut ticket: Ticket, limit: u64) {
        let t = self.transcoder;
        let Some(turn) = self.turn(&mut ticket).await else { return };
        drop(ticket);
        let started = Instant::now();
        let threads = threads();
        let args = ffmpeg_args(&source.path, &plan, threads);
        let memory = ocr::render::worker_limits().memory_bytes;
        // CPU time over all threads (the decoder's, the filters' and the
        // encoder's): a backstop; the watch decides before.
        let cpu = t.watch.max_wall.as_secs().saturating_mul(3 * threads as u64) + 5;
        let mut child = match ocr::spawn_limited(&t.tools.ffmpeg, &args, memory, cpu) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "Video conversion could not start");
                return;
            }
        };
        let mut stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        // The video time done, in microseconds, from `-progress`.
        let media_us = Arc::new(AtomicU64::new(0));
        let diag = {
            let media_us = Arc::clone(&media_us);
            tokio::spawn(async move {
                let mut lines = tokio::io::BufReader::new(stderr).lines();
                let mut diag = String::new();
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Some(secs) = progress_time(&line) {
                        media_us.store((secs * 1e6) as u64, Ordering::Relaxed);
                    } else if !is_progress_line(&line) && diag.len() < 4096 {
                        diag.push_str(line.trim());
                        diag.push('\n');
                    }
                }
                diag.trim().to_string()
            })
        };
        let result = {
            let tx = self.tx.clone();
            let copy = async {
                let mut buf = vec![0u8; CHUNK];
                let mut written = 0u64;
                loop {
                    let n = stdout.read(&mut buf).await.map_err(Halt::Io)?;
                    if n == 0 {
                        break;
                    }
                    written += n as u64;
                    if written > limit {
                        return Err(Halt::OverLimit);
                    }
                    out.write_all(&buf[..n]).await.map_err(Halt::Io)?;
                    tx.send_modify(|p| p.written = written);
                }
                out.flush().await.map_err(Halt::Io)?;
                Ok::<_, Halt>(written)
            };
            tokio::pin!(copy);
            let mut watcher = Watcher::new(Instant::now());
            let mut tick = tokio::time::interval(t.watch.poll);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    r = &mut copy => break r,
                    _ = tick.tick() => {
                        let written = self.tx.borrow().written;
                        let media = media_us.load(Ordering::Relaxed) as f64 / 1e6;
                        let now = Instant::now();
                        match watcher.check(&t.watch, now, self.readers(), written, media) {
                            // Someone came after all (checked as readers attach).
                            Some(Stop::Unwatched) if !self.give_up_if_unwatched() => watcher.seen = now,
                            Some(stop) => break Err(Halt::Stopped(stop)),
                            None => {}
                        }
                    }
                }
            }
        };
        let (written, halt) = match result {
            Ok(w) => (w, None),
            Err(h) => (0, Some(h)),
        };
        if halt.is_some() {
            let _ = child.start_kill();
        }
        let status = child.wait().await;
        let diag = tokio::time::timeout(Duration::from_secs(1), diag).await.ok().and_then(Result::ok).unwrap_or_default();
        let ok = halt.is_none() && written > 0 && status.as_ref().is_ok_and(|s| s.success());
        if !ok {
            // What to tell the next view for a while (nothing for what was
            // not the video's fault).
            let (why, remember) = match &halt {
                Some(Halt::Io(e)) => (e.to_string(), None),
                Some(Halt::OverLimit) => ("the video is over the size limit".to_string(), Some(TranscodeError::TooLarge)),
                Some(Halt::Stopped(Stop::Unwatched)) => (Stop::Unwatched.why().to_string(), None),
                Some(Halt::Stopped(stop)) => (stop.why().to_string(), Some(TranscodeError::Failed(stop.why().to_string()))),
                None => {
                    let why = match &status {
                        Ok(s) if s.code().is_none() => "ffmpeg killed by a signal (memory or CPU limit, or a crash)".to_string(),
                        Ok(s) => format!("ffmpeg exit {}: {}", s.code().unwrap_or(-1), diag.lines().next().unwrap_or("")),
                        Err(e) => e.to_string(),
                    };
                    let remember = status.is_ok().then(|| TranscodeError::Failed(why.clone()));
                    (why, remember)
                }
            };
            if let Some(e) = remember {
                t.fail(&self.done, &e);
            }
            if matches!(halt, Some(Halt::Stopped(Stop::Unwatched))) {
                tracing::debug!(secs = started.elapsed().as_secs(), "Video conversion stopped: nobody is watching");
            } else {
                tracing::warn!(error = %why, secs = started.elapsed().as_secs(), "Video conversion failed");
            }
            self.tx.send_modify(|p| p.end = Some(Err(why)));
            return;
        }
        if let Err(e) = out.sync_all().await {
            tracing::warn!(error = %e, "Video conversion could not be saved");
            return;
        }
        drop(out);
        // Renamed while no new reader can look for the job: one finds
        // either the job (and its .part) or the finished file.
        {
            let mut jobs = t.lock_jobs();
            if let Err(e) = std::fs::rename(&self.part, &self.done) {
                drop(jobs);
                tracing::warn!(error = %e, "Video conversion could not be saved");
                return;
            }
            jobs.remove(&self.done);
        }
        self.finished = true;
        self.tx.send_modify(|p| p.end = Some(Ok(())));
        tracing::info!(
            secs = started.elapsed().as_secs_f32(),
            bytes = written,
            copied = matches!(plan.video, VideoPlan::Copy),
            original_plays = plan.browsers_play,
            "Video converted for the browser"
        );
        drop(turn);
        drop(source);
        // Within the user's limit (nothing kept with a limit of 0).
        let done = self.done.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if t.cache_bytes == 0 {
                let _ = std::fs::remove_file(&done);
            } else if let Some(dir) = done.parent() {
                t.trim(dir, Some(&done));
            }
        })
        .await;
    }
}

/// The per-user maintenance (`crate::body_cache`'s loop): old videos,
/// leftovers of conversions, the size limit.
pub async fn maintain(data_dir: &Path, user_hash: &str) {
    let Some(t) = global() else { return };
    let Some(dir) = user_dir(data_dir, user_hash).filter(|d| d.is_dir()) else { return };
    let _ = tokio::task::spawn_blocking(move || t.trim(&dir, None)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(codec: &str, pix: &str, w: u32, h: u32, trc: &str) -> VideoStream {
        VideoStream { index: 0, codec: codec.into(), pix_fmt: pix.into(), width: w, height: h, transfer: trc.into(), ..Default::default() }
    }

    fn probe_of(v: VideoStream, audio: Option<&str>, duration: Option<f64>) -> Probe {
        Probe { video: Some(v), audio: audio.map(|c| AudioStream { index: 1, codec: c.into() }), duration }
    }

    #[test]
    fn ffmpeg_stays_within_the_worker_memory_on_two_threads() {
        // Three or four threads made x264 fail to allocate under 1 GB.
        assert!((1..=2).contains(&threads()));
    }

    #[test]
    fn ffprobe_json_is_read() {
        let json = br#"{"programs":[],"streams":[
            {"index":0,"codec_name":"mjpeg","codec_type":"video","width":64,"height":64,"pix_fmt":"yuvj420p","disposition":{"attached_pic":1}},
            {"index":1,"codec_name":"hevc","codec_type":"video","width":1920,"height":1080,"pix_fmt":"yuv420p10le","color_space":"bt2020nc","color_transfer":"arib-std-b67","color_primaries":"bt2020","disposition":{"attached_pic":0}},
            {"index":2,"codec_name":"aac","codec_type":"audio"}],
            "format":{"duration":"12.500000"}}"#;
        let p = parse_probe(json).unwrap();
        let v = p.video.as_ref().unwrap();
        assert_eq!((v.index, v.codec.as_str(), v.width, v.transfer.as_str(), v.matrix.as_str()), (1, "hevc", 1920, "arib-std-b67", "bt2020nc"));
        assert_eq!(p.audio, Some(AudioStream { index: 2, codec: "aac".into() }));
        assert_eq!(p.duration, Some(12.5));
        assert!(v.hdr() && !v.eight_bit_420() && !v.browsers_play());
        assert!(parse_probe(b"not json").is_none());
    }

    #[test]
    fn what_browsers_play_is_copied_and_the_rest_encoded() {
        // H.264 8-bit SDR 1080p with AAC: copied whole.
        let p = plan(&probe_of(stream("h264", "yuv420p", 1920, 1080, "bt709"), Some("aac"), Some(10.0))).unwrap();
        assert_eq!((p.video.clone(), p.audio, p.browsers_play), (VideoPlan::Copy, AudioPlan::Copy, true));
        // Upright 1080x1920 too.
        assert_eq!(plan(&probe_of(stream("h264", "yuvj420p", 1080, 1920, ""), None, None)).unwrap().video, VideoPlan::Copy);
        // HEVC Main 10 HLG: encoded and tone mapped; Opus becomes AAC.
        let p = plan(&probe_of(stream("hevc", "yuv420p10le", 3840, 2160, "arib-std-b67"), Some("opus"), Some(10.0))).unwrap();
        let VideoPlan::Encode { filter, hdr } = &p.video else { panic!("encoded") };
        assert!(*hdr && filter.contains("tin=arib-std-b67") && filter.contains("tonemap=tonemap=hable") && filter.ends_with("format=yuv420p"));
        assert_eq!((p.audio, p.browsers_play), (AudioPlan::Aac, false));
        // PQ, 10-bit H.264, 4K H.264, HEVC 8-bit SDR: encoded; only PQ tone mapped.
        for (v, tone) in [
            (stream("hevc", "yuv420p10le", 1920, 1080, "smpte2084"), true),
            (stream("h264", "yuv420p10le", 1920, 1080, "bt709"), false),
            (stream("h264", "yuv420p", 3840, 2160, "bt709"), false),
            (stream("hevc", "yuv420p", 1280, 720, ""), false),
            (stream("h264", "yuv422p", 1280, 720, ""), false),
        ] {
            let VideoPlan::Encode { hdr, .. } = plan(&probe_of(v.clone(), None, None)).unwrap().video else { panic!("{v:?} encoded") };
            assert_eq!(hdr, tone, "{v:?}");
        }
        // VP9 8-bit plays in browsers, but goes into the MP4 as H.264.
        let p = plan(&probe_of(stream("vp9", "yuv420p", 1280, 720, ""), None, None)).unwrap();
        assert!(p.browsers_play && matches!(p.video, VideoPlan::Encode { .. }));
    }

    #[test]
    fn no_picture_and_too_long_are_refused() {
        assert_eq!(plan(&Probe::default()), Err(Refusal::NoVideo));
        assert_eq!(plan(&probe_of(stream("h264", "yuv420p", 0, 0, ""), None, None)), Err(Refusal::NoVideo));
        assert_eq!(plan(&probe_of(stream("h264", "yuv420p", 640, 480, ""), None, Some(MAX_SECONDS + 1.0))), Err(Refusal::TooLong));
    }

    #[test]
    fn ffmpeg_reads_only_the_file_and_writes_a_fragmented_mp4_to_stdout() {
        let p = plan(&probe_of(stream("hevc", "yuv420p10le", 1920, 1080, "smpte2084"), Some("aac"), Some(5.0))).unwrap();
        let args: Vec<String> = ffmpeg_args(Path::new("/data/u/clip.mov"), &p, 2).iter().map(|a| a.to_string_lossy().into_owned()).collect();
        let joined = args.join(" ");
        assert!(joined.contains("-protocol_whitelist file -format_whitelist mov,matroska -i file:/data/u/clip.mov"), "{joined}");
        assert!(joined.contains("-c:v libx264") && joined.contains("-color_trc bt709") && joined.contains("-c:a copy"));
        assert!(joined.ends_with("-movflags frag_keyframe+empty_moov+default_base_moof -f mp4 pipe:1"));
    }

    #[test]
    fn keys_are_hex_digests() {
        let k = content_key(b"video");
        assert!(valid_key(&k));
        assert!(!valid_key("../../etc") && !valid_key(&k.to_uppercase()) && !valid_key(&k[1..]));
    }

    /// The tools on this machine with what the conversion needs, if any.
    fn local_tools() -> Option<Tools> {
        let ffmpeg = video::on_path("ffmpeg")?;
        let ffprobe = video::on_path("ffprobe")?;
        let t = Tools::check(&ffmpeg, &ffprobe);
        if t.is_none() {
            eprintln!("skipped: this ffmpeg has no libx264 or zscale");
        }
        t
    }

    /// A 10-bit HEVC clip tagged HLG if this ffmpeg has x265, else a 10-bit
    /// H.264 one tagged HLG (both need encoding and tone mapping).
    fn hdr_clip(dir: &Path, seconds: u32) -> Option<PathBuf> {
        let ffmpeg = video::on_path("ffmpeg")?;
        let path = dir.join("hdr.mov");
        let tags = ["-color_primaries", "bt2020", "-color_trc", "arib-std-b67", "-colorspace", "bt2020nc"];
        let make = |codec: &[&str]| {
            std::process::Command::new(&ffmpeg)
                .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i", &format!("testsrc2=d={seconds}:s=640x360:r=25"), "-f", "lavfi", "-i", &format!("sine=d={seconds}")])
                .args(codec)
                .args(tags)
                .args(["-c:a", "aac", "-shortest"])
                .arg(&path)
                .status()
                .is_ok_and(|s| s.success())
        };
        (make(&["-c:v", "libx265", "-pix_fmt", "yuv420p10le", "-x265-params", "log-level=error"])
            || make(&["-c:v", "libx264", "-pix_fmt", "yuv420p10le", "-profile:v", "high10"]))
        .then_some(path)
    }

    async fn collect(body: Body) -> Result<Vec<u8>, String> {
        use http_body_util::BodyExt;
        body.collect().await.map(|b| b.to_bytes().to_vec()).map_err(|e| e.to_string())
    }

    fn leak(t: Transcoder) -> &'static Transcoder {
        Box::leak(Box::new(t))
    }

    #[tokio::test]
    async fn a_video_is_streamed_while_converted_then_served_from_the_cache() {
        let Some(tools) = local_tools() else { return };
        let data = tempfile::TempDir::new().unwrap();
        let user = "a1b2c3d4e5f60718";
        std::fs::create_dir_all(data.path().join(user)).unwrap();
        let Some(clip) = hdr_clip(data.path(), 4) else {
            eprintln!("skipped: no 10-bit encoder");
            return;
        };
        let bytes = std::fs::read(&clip).unwrap();
        let key = content_key(&bytes);
        let t = leak(Transcoder::new(tools.clone(), 100 << 20));
        // Two at once: one conversion, two readers of it.
        let first = t.open(data.path(), user, &key, Input::Bytes(bytes.clone()), None).await.unwrap();
        let second = t.open(data.path(), user, &key, Input::File(clip.clone()), None).await.unwrap();
        let (Output::Live(a), Output::Live(b)) = (first, second) else { panic!("both live") };
        let (a, b) = tokio::join!(collect(a), collect(b));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a, b);
        assert_eq!(&a[4..8], b"ftyp");
        // Finished: the cache file, the same bytes; no .part or .src left.
        let Output::Cached(path) = t.open(data.path(), user, &key, Input::Bytes(bytes), None).await.unwrap() else { panic!("cached") };
        assert_eq!(std::fs::read(&path).unwrap(), a);
        let names: Vec<String> = std::fs::read_dir(path.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, [format!("{key}-{SETTINGS}.mp4")]);
        // What it is: H.264 8-bit 4:2:0, BT.709.
        let out = probe(&tools.ffprobe, &path).await.unwrap();
        let v = out.video.unwrap();
        assert_eq!((v.codec.as_str(), v.pix_fmt.as_str(), v.transfer.as_str()), ("h264", "yuv420p", "bt709"));
        assert_eq!(out.audio.map(|a| a.codec), Some("aac".to_string()));
    }

    #[tokio::test]
    async fn what_is_no_video_is_refused_and_nothing_is_left() {
        let Some(tools) = local_tools() else { return };
        let data = tempfile::TempDir::new().unwrap();
        let user = "0123456789abcdef";
        std::fs::create_dir_all(data.path().join(user)).unwrap();
        let t = leak(Transcoder::new(tools, 100 << 20));
        let junk = b"not a video at all".to_vec();
        assert!(matches!(t.open(data.path(), user, &content_key(&junk), Input::Bytes(junk), None).await, Err(TranscodeError::Unreadable)));
        // A playlist named .mp4 pointing at another file: not followed.
        let list = data.path().join("list.mp4");
        std::fs::write(&list, "#EXTM3U\n#EXTINF:1,\n/etc/passwd\n#EXT-X-ENDLIST\n").unwrap();
        assert!(matches!(t.open(data.path(), user, &content_key(b"list"), Input::File(list), None).await, Err(TranscodeError::Unreadable)));
        let left: Vec<_> = std::fs::read_dir(data.path().join(user).join(DIR)).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
        // Not a user, or a bad key: refused before anything is written.
        assert!(matches!(t.open(data.path(), "../x", &content_key(b"x"), Input::Bytes(vec![]), None).await, Err(TranscodeError::Failed(_))));
        assert!(matches!(t.open(data.path(), user, "abc", Input::Bytes(vec![]), None).await, Err(TranscodeError::Failed(_))));
    }

    #[tokio::test]
    async fn a_failed_conversion_leaves_no_file_marked_finished() {
        let Some(tools) = local_tools() else { return };
        let data = tempfile::TempDir::new().unwrap();
        let user = "fedcba9876543210";
        std::fs::create_dir_all(data.path().join(user)).unwrap();
        let Some(clip) = hdr_clip(data.path(), 2) else { return };
        // Half the file: ffprobe still reads its header (MP4 index first
        // with faststart is not given, so cut a Matroska instead).
        let mkv = data.path().join("clip.mkv");
        let ok = std::process::Command::new(video::on_path("ffmpeg").unwrap())
            .args(["-nostdin", "-v", "error", "-y", "-i"])
            .arg(&clip)
            .args(["-c", "copy"])
            .arg(&mkv)
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok);
        let mut bytes = std::fs::read(&mkv).unwrap();
        // Garbage after the first quarter: decoding fails part way (or
        // gives up early); either way no finished file unless ffmpeg ended well.
        let cut = bytes.len() / 4;
        for b in &mut bytes[cut..] {
            *b = 0x5a;
        }
        let t = leak(Transcoder::new(tools, 100 << 20));
        let key = content_key(&bytes);
        match t.open(data.path(), user, &key, Input::Bytes(bytes), None).await {
            Ok(Output::Live(body)) => {
                let _ = collect(body).await;
            }
            Ok(Output::Cached(_)) => panic!("nothing was cached"),
            Err(_) => {}
        }
        // Nothing half-made left, whatever ffmpeg made of it.
        let dir = data.path().join(user).join(DIR);
        for e in std::fs::read_dir(&dir).unwrap() {
            let name = e.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!name.ends_with(".part") && !name.ends_with(".src"), "{name}");
        }
    }

    #[test]
    fn the_cache_keeps_to_its_limit_and_removes_leftovers() {
        let data = tempfile::TempDir::new().unwrap();
        let user = "00112233445566ff";
        let dir = data.path().join(user).join(DIR);
        std::fs::create_dir_all(&dir).unwrap();
        let t = Transcoder::new(Tools { ffmpeg: "/x".into(), ffprobe: "/y".into() }, 25);
        let old = SystemTime::now() - Duration::from_secs(3600);
        let write = |name: &str, len: usize, at: SystemTime| {
            let p = dir.join(name);
            std::fs::write(&p, vec![0u8; len]).unwrap();
            std::fs::File::options().append(true).open(&p).unwrap().set_modified(at).unwrap();
            p
        };
        let a = write("a-v1.mp4", 10, old);
        let b = write("b-v1.mp4", 10, SystemTime::now());
        let c = write("c-v1.mp4", 10, SystemTime::now());
        let ancient = write("d-v1.mp4", 1, SystemTime::now() - MAX_AGE - Duration::from_secs(60));
        let stale = write("e-v1.1234.part", 5, SystemTime::now() - STALE - Duration::from_secs(60));
        let fresh = write("f-v1.1234.part", 5, SystemTime::now());
        t.trim(&dir, Some(&c));
        assert!(!a.exists() && b.exists() && c.exists(), "the least recently viewed went");
        assert!(!ancient.exists() && !stale.exists() && fresh.exists());
    }

    fn fake_tools() -> Tools {
        Tools { ffmpeg: "/nonexistent/ffmpeg".into(), ffprobe: "/nonexistent/ffprobe".into() }
    }

    /// A user directory under a new data directory.
    fn user_data(user: &str) -> (tempfile::TempDir, PathBuf) {
        let data = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(data.path().join(user)).unwrap();
        let dir = data.path().join(user).join(DIR);
        std::fs::create_dir_all(&dir).unwrap();
        (data, dir)
    }

    fn copy_plan() -> Plan {
        Plan { video_index: 0, video: VideoPlan::Copy, audio_index: None, audio: AudioPlan::None, duration: Some(60.0), browsers_play: true }
    }

    fn files_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn progress_lines_are_told_from_errors() {
        assert_eq!(progress_time("out_time_us=1500000"), Some(1.5));
        assert_eq!(progress_time("out_time_us=N/A"), None);
        assert_eq!(progress_time("frame=12"), None);
        assert!(is_progress_line("out_time_us=N/A") && is_progress_line("stream_0_0_q=23.0") && is_progress_line("progress=end"));
        assert!(!is_progress_line("[hevc @ 0x55] Invalid NAL unit size") && !is_progress_line("Error while decoding: x=1"));
    }

    #[test]
    fn a_conversion_is_judged_by_what_it_does() {
        let w = Watch::default();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        // Watched and moving at a quarter of real time on a slow CPU: kept for hours.
        let mut c = Watcher::new(t0);
        for s in (2..4 * 3600).step_by(2) {
            assert_eq!(c.check(&w, at(s), 1, s * 1000, s as f64 * 0.25), None, "{s}");
        }
        // Over the cap: stopped however it goes.
        assert_eq!(Watcher::new(t0).check(&w, at(w.max_wall.as_secs()), 1, 1, 1.0), Some(Stop::TooLong));
        // Nobody following: kept for 30 s, then stopped; a reader in between resets it.
        let mut c = Watcher::new(t0);
        assert_eq!(c.check(&w, at(20), 0, 10, 2.0), None);
        assert_eq!(c.check(&w, at(29), 1, 20, 3.0), None);
        assert_eq!(c.check(&w, at(58), 0, 30, 6.0), None);
        assert_eq!(c.check(&w, at(60), 0, 40, 7.0), Some(Stop::Unwatched));
        // No output and no progress for two minutes: stopped even if watched.
        let mut c = Watcher::new(t0);
        assert_eq!(c.check(&w, at(10), 1, 100, 1.0), None);
        assert_eq!(c.check(&w, at(129), 1, 100, 1.0), None);
        assert_eq!(c.check(&w, at(130), 1, 100, 1.0), Some(Stop::Stalled));
        // Moving, but slower than a tenth of real time after the start's grace.
        let mut c = Watcher::new(t0);
        assert_eq!(c.check(&w, at(200), 1, 500, 9.0), None);
        assert_eq!(c.check(&w, at(400), 1, 900, 20.0), Some(Stop::TooSlow));
    }

    #[test]
    fn the_queue_takes_users_in_turn_and_caps_each() {
        use futures::FutureExt;
        let q = Queue::default();
        let mut first = q.enqueue("a").unwrap();
        let running = first.wait().now_or_never().flatten().expect("the turn at once");
        // a has two more waiting, the third is refused; b waits behind them.
        let mut a1 = q.enqueue("a").unwrap();
        let mut a2 = q.enqueue("a").unwrap();
        assert!(matches!(q.enqueue("a"), Err(Full)));
        let mut b1 = q.enqueue("b").unwrap();
        assert_eq!((q.queued("a"), q.queued("b")), (2, 1));
        // a's first, then b's (not a's second), then a's second.
        drop(running);
        let t = a1.wait().now_or_never().flatten().expect("a1's turn");
        assert!(b1.wait().now_or_never().is_none() && a2.wait().now_or_never().is_none());
        drop(t);
        let t = b1.wait().now_or_never().flatten().expect("b1's turn");
        assert!(a2.wait().now_or_never().is_none());
        drop(t);
        let t = a2.wait().now_or_never().flatten().expect("a2's turn");
        drop(t);
        assert!(!q.lock().busy);
        // A place given up leaves the line; a turn given to one who left goes on.
        let held = q.enqueue("a").unwrap().wait().now_or_never().flatten().unwrap();
        let gone = q.enqueue("a").unwrap();
        let mut next = q.enqueue("c").unwrap();
        assert_eq!(q.queued("a"), 1);
        drop(gone);
        assert_eq!(q.queued("a"), 0);
        drop(held);
        let t = next.wait().now_or_never().flatten().expect("c's turn");
        drop(t);
        assert!(!q.lock().busy && q.lock().turns.is_empty());
    }

    #[tokio::test]
    async fn a_user_with_conversions_waiting_is_told_busy_before_anything_is_read() {
        let user = "a1a2a3a4a5a6a7a8";
        let (data, dir) = user_data(user);
        let t = leak(Transcoder::new(fake_tools(), 100 << 20));
        let _running = t.queue.enqueue("someone").unwrap();
        let _w1 = t.queue.enqueue(user).unwrap();
        let _w2 = t.queue.enqueue(user).unwrap();
        let r = t.open(data.path(), user, &content_key(b"v"), Input::Bytes(b"v".to_vec()), None).await;
        assert!(matches!(r, Err(TranscodeError::Busy)), "{:?}", r.err());
        assert!(files_in(&dir).is_empty(), "nothing written");
    }

    #[tokio::test]
    async fn a_failure_is_remembered_for_a_while_without_reading_the_video() {
        let user = "b1b2b3b4b5b6b7b8";
        let (data, dir) = user_data(user);
        let t = leak(Transcoder::new(fake_tools(), 100 << 20));
        let key = content_key(b"bad video");
        let done = dir.join(format!("{key}-{SETTINGS}.mp4"));
        assert!(t.ready(data.path(), user, &key).is_none());
        t.fail(&done, &TranscodeError::Unreadable);
        assert!(matches!(t.ready(data.path(), user, &key), Some(Err(TranscodeError::Unreadable))));
        // open answers with it at once (the fake ffprobe would fail otherwise).
        let r = t.open(data.path(), user, &key, Input::Bytes(b"bad video".to_vec()), None).await;
        assert!(matches!(r, Err(TranscodeError::Unreadable)), "{:?}", r.err());
        assert!(files_in(&dir).is_empty());
        // After [`FAILED_FOR`] it is tried again.
        t.failed.lock().unwrap().insert(done.clone(), (Instant::now() - FAILED_FOR - Duration::from_secs(1), TranscodeError::Unreadable));
        assert!(t.ready(data.path(), user, &key).is_none());
        assert!(t.failed.lock().unwrap().is_empty());
    }

    #[test]
    fn what_cannot_fit_is_refused_before_it_is_converted() {
        let mut encode = copy_plan();
        encode.video = VideoPlan::Encode { filter: String::new(), hdr: false };
        // Copied: the original's size; encoded: 9 Mbit/s over its length; unknown length: not told.
        assert_eq!(estimate(&copy_plan(), 123), Some(123));
        assert_eq!(estimate(&encode, 0), Some(67_500_000));
        encode.duration = None;
        assert_eq!(estimate(&encode, 0), None);
        // Room: the user's cache, half the free disk, and the hard cap.
        assert_eq!(room(2000 << 20, None), 2000 << 20);
        assert_eq!(room(2000 << 20, Some(1000 << 20)), 500 << 20);
        assert_eq!(room(0, Some(10 << 20)), 5 << 20);
        assert_eq!(room(0, None), MAX_OUTPUT);
        assert_eq!(room(u64::MAX, None), MAX_OUTPUT);
    }

    #[test]
    fn a_source_finds_its_video_without_the_video() {
        let user = "c1c2c3c4c5c6c7c8";
        let (data, dir) = user_data(user);
        let t = Transcoder::new(fake_tools(), 100 << 20);
        let chat = Source::chat("!room:x", "$event", "mxc://x/abc");
        assert_ne!(chat, Source::chat("!room:x", "$event", "mxc://x/edited"));
        assert_ne!(Source::mail("INBOX", 7, 42, 0), Source::mail("INBOX", 7, 42, 1));
        assert!(t.recall(data.path(), user, &chat).is_none());
        let key = content_key(b"clip");
        Transcoder::remember(&dir, &chat, &key, "IMG_0001.MOV\n");
        assert_eq!(t.recall(data.path(), user, &chat), Some((key.clone(), "IMG_0001.MOV".to_string())));
        // Not converted yet: it has to be fetched.
        assert!(t.ready(data.path(), user, &key).is_none());
        // Converted: served from the key alone.
        let done = dir.join(format!("{key}-{SETTINGS}.mp4"));
        std::fs::write(&done, b"mp4").unwrap();
        assert!(t.finished(data.path(), user, &key));
        assert!(matches!(t.ready(data.path(), user, &key), Some(Ok(Output::Cached(p))) if p == done));
        // A note is kept while its video is, and goes a while after it.
        let note = chat.file(&dir);
        let old = SystemTime::now() - STALE - Duration::from_secs(60);
        std::fs::File::options().append(true).open(&note).unwrap().set_modified(old).unwrap();
        t.trim(&dir, None);
        assert!(note.exists());
        std::fs::remove_file(&done).unwrap();
        t.trim(&dir, None);
        assert!(!note.exists());
        // Another user's note is not this one's.
        assert!(t.recall(data.path(), "d1d2d3d4d5d6d7d8", &chat).is_none());
    }

    #[test]
    fn maintenance_leaves_the_files_of_waiting_conversions() {
        let user = "e1e2e3e4e5e6e7e8";
        let (_data, dir) = user_data(user);
        let t = Transcoder::new(fake_tools(), 100 << 20);
        let old = SystemTime::now() - STALE - Duration::from_secs(60);
        let make = |name: &str| {
            let p = dir.join(name);
            std::fs::write(&p, b"x").unwrap();
            std::fs::File::options().append(true).open(&p).unwrap().set_modified(old).unwrap();
            p
        };
        let (src, part) = (make("k.0001.src"), make("k-v1.0001.part"));
        let (orphan_src, orphan_part) = (make("o.0002.src"), make("o-v1.0002.part"));
        let (_tx, rx) = watch::channel(Progress::default());
        t.lock_jobs().insert(dir.join("k-v1.mp4"), Arc::new(Job { part: part.clone(), source: Some(src.clone()), progress: rx }));
        t.trim(&dir, None);
        assert!(src.exists() && part.exists(), "a waiting conversion's files stay");
        assert!(!orphan_src.exists() && !orphan_part.exists());
    }

    /// A FIFO nothing is written to (held open so ffmpeg waits on it): a
    /// conversion that never moves.
    fn silent_fifo(dir: &Path) -> (PathBuf, std::fs::File) {
        let path = dir.join("silent.mkv");
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let hold = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        (path, hold)
    }

    fn quick_watch() -> Watch {
        Watch { poll: Duration::from_millis(50), unwatched: Duration::from_millis(300), stall: Duration::from_secs(60), ..Watch::default() }
    }

    async fn until(what: impl Fn() -> bool) -> bool {
        for _ in 0..100 {
            if what() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    #[tokio::test]
    async fn a_waiting_conversion_nobody_follows_is_given_up() {
        let user = "f1f2f3f4f5f6f7f8";
        let (data, dir) = user_data(user);
        let t = leak(Transcoder::with_watch(fake_tools(), 100 << 20, quick_watch()));
        let running = t.queue.enqueue("someone").unwrap();
        let src = dir.join("k.0001.src");
        std::fs::write(&src, b"video").unwrap();
        let done = dir.join(format!("{}-{SETTINGS}.mp4", content_key(b"video")));
        let out = t.start(done.clone(), user, SourceFile { path: src.clone(), ours: true }, copy_plan(), 1 << 20).unwrap();
        assert_eq!(t.queue.queued(user), 1);
        // Followed: it waits.
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(t.lock_jobs().contains_key(&done) && src.exists());
        // Nobody follows it any more: off the line, its files gone, no failure noted.
        drop(out);
        assert!(until(|| !t.lock_jobs().contains_key(&done)).await);
        assert!(until(|| files_in(&dir).is_empty()).await, "{:?}", files_in(&dir));
        assert_eq!(t.queue.queued(user), 0);
        assert!(t.ready(data.path(), user, &content_key(b"video")).is_none());
        drop(running);
        assert!(!t.queue.lock().busy);
    }

    #[tokio::test]
    async fn a_running_conversion_stops_when_nobody_watches_and_not_before() {
        let Some(ffmpeg) = video::on_path("ffmpeg") else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let user = "0a0b0c0d0e0f0a0b";
        let (data, dir) = user_data(user);
        let tools = Tools { ffmpeg, ffprobe: "/nonexistent/ffprobe".into() };
        let t = leak(Transcoder::with_watch(tools, 100 << 20, quick_watch()));
        let (fifo, _hold) = silent_fifo(data.path());
        let key = content_key(b"silent");
        let done = dir.join(format!("{key}-{SETTINGS}.mp4"));
        let out = t.start(done.clone(), user, SourceFile { path: fifo, ours: false }, copy_plan(), 1 << 20).unwrap();
        // Watched: it runs on (it is waiting on its input).
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(t.lock_jobs().contains_key(&done));
        // Nobody watching: stopped, nothing kept, nothing remembered as failed.
        drop(out);
        assert!(until(|| !t.lock_jobs().contains_key(&done)).await);
        assert!(until(|| files_in(&dir).is_empty()).await, "{:?}", files_in(&dir));
        assert!(t.ready(data.path(), user, &key).is_none());
        assert!(until(|| !t.queue.lock().busy).await);
    }

    #[tokio::test]
    async fn a_stalled_conversion_is_stopped_and_remembered() {
        let Some(ffmpeg) = video::on_path("ffmpeg") else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let user = "1a1b1c1d1e1f1a1b";
        let (data, dir) = user_data(user);
        let tools = Tools { ffmpeg, ffprobe: "/nonexistent/ffprobe".into() };
        let watch = Watch { stall: Duration::from_millis(500), unwatched: Duration::from_secs(60), ..quick_watch() };
        let t = leak(Transcoder::with_watch(tools, 100 << 20, watch));
        let (fifo, _hold) = silent_fifo(data.path());
        let key = content_key(b"stalled");
        let done = dir.join(format!("{key}-{SETTINGS}.mp4"));
        let Output::Live(body) = t.start(done.clone(), user, SourceFile { path: fifo, ours: false }, copy_plan(), 1 << 20).unwrap() else { panic!("live") };
        let r = tokio::time::timeout(Duration::from_secs(10), collect(body)).await.expect("ended");
        assert!(r.is_err(), "the reader is told");
        assert!(files_in(&dir).is_empty(), "{:?}", files_in(&dir));
        assert!(matches!(t.ready(data.path(), user, &key), Some(Err(TranscodeError::Failed(why))) if why == "no progress"));
    }

    #[tokio::test]
    async fn a_video_too_large_for_the_cache_is_refused_and_remembered() {
        let Some(tools) = local_tools() else { return };
        let user = "2a2b2c2d2e2f2a2b";
        let (data, dir) = user_data(user);
        let Some(clip) = hdr_clip(data.path(), 2) else { return };
        let bytes = std::fs::read(&clip).unwrap();
        let key = content_key(&bytes);
        // 2 s at 9 Mbit/s is about 2.2 MB: over a 1 MB cache.
        let t = leak(Transcoder::new(tools, 1 << 20));
        let src = Source::mail("INBOX", 1, 2, 0);
        let r = t.open(data.path(), user, &key, Input::Bytes(bytes), Some((&src, "clip.mov"))).await;
        assert!(matches!(r, Err(TranscodeError::TooLarge)), "{:?}", r.err());
        // Nothing half-made; the next view knows without the video.
        let names = files_in(&dir);
        assert_eq!(names.len(), 1, "{names:?}");
        assert!(names[0].ends_with(".ref"));
        let (k, _) = t.recall(data.path(), user, &src).unwrap();
        assert!(matches!(t.ready(data.path(), user, &k), Some(Err(TranscodeError::TooLarge))));
    }

    #[tokio::test]
    async fn an_unreadable_video_is_not_probed_again() {
        let Some(tools) = local_tools() else { return };
        let user = "3a3b3c3d3e3f3a3b";
        let (data, dir) = user_data(user);
        let t = leak(Transcoder::new(tools, 100 << 20));
        let junk = b"not a video at all".to_vec();
        let key = content_key(&junk);
        assert!(matches!(t.open(data.path(), user, &key, Input::Bytes(junk.clone()), None).await, Err(TranscodeError::Unreadable)));
        assert!(matches!(t.ready(data.path(), user, &key), Some(Err(TranscodeError::Unreadable))));
        assert!(files_in(&dir).is_empty());
    }
}
