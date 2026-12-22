//! Attachment text read by Rave itself: PDF text layers, OOXML (docx,
//! xlsx, pptx), Excel binary workbooks (xlsb), OpenDocument, RTF, the legacy
//! binary Office files (doc, xls, ppt, best effort), plain text, CSV, HTML
//! and attached messages. See `search::extract` for who reads what, and
//! docs/search.md.
//!
//! Every file is untrusted. The limits:
//! - size: `EXTRACT_MAX_BYTES` (default 20 MB);
//! - time: `EXTRACT_TIMEOUT_SECS` (default 30 s), checked as the parsers go,
//!   and the caller stops waiting then whatever the parser does;
//! - output: the caller's limit (`MAX_TEXT_PER_MESSAGE`); parsers stop once
//!   they have enough;
//! - zip: at most `zipxml::MAX_ENTRIES` entries, and a cap on the bytes
//!   inflated per entry and in all (zip bombs); the xlsb reader gets the same
//!   caps (`craft::xlsb`);
//! - XML: streamed (quick-xml), no DTDs, no entity expansion beyond the five
//!   predefined ones and character references, no recursion;
//! - at most `SLOTS` files at a time, each in a blocking thread; a panic in
//!   a parser is caught and the file counted as unreadable;
//! - the worker process, `ocr-worker --kind pdf-text|doc-text|ppt-text`
//!   ([`Worker`]), with the OCR worker's limits (`OCR_MEMORY_MB` of address
//!   space, CPU time, no files written), killed when its time is up: PDFs
//!   (hayro, the PDF interpreter, has no limit of its own on the bytes it
//!   inflates or the operators a page runs), and the Word and PowerPoint
//!   files Rave's own doc/ppt readers give up on, read again with
//!   craft-libs (`craft::doc`, `craft::ppt`: Word 6/95 among them), which
//!   cannot be told about a deadline. None of these run in the server.
//!   Without the worker (no `/proc/self/exe`) Rave reads no PDF text layers
//!   (the built-in OCR still reads scanned pages) and has no second try at
//!   doc/ppt. Inside attached e-mails, PDFs are not read and doc/ppt get no
//!   second try.

mod craft;
mod ole;
mod pdf;
mod probe;
mod rtf;
mod text;
mod zipxml;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Semaphore;

use crate::config::AppConfig;

/// Bump when the extractors read more than before: attachments that gave no
/// text are then read again (see `Extractor::extractor_key`). 2: xlsb, Word
/// 6/95 and the doc/ppt files Rave's readers gave up on (craft-libs).
pub const VERSION: u32 = 2;

/// Files read at the same time, at most (each in a blocking thread).
const SLOTS: usize = 2;

/// Attached messages inside attached messages are read this deep.
const MAX_DEPTH: u8 = 2;

/// What a file is, for the built-in extractors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Pdf,
    Docx,
    Xlsx,
    /// Excel binary workbook.
    Xlsb,
    Pptx,
    /// Any OpenDocument file (odt, ods, odp, odg and their templates).
    Odf,
    Rtf,
    Doc,
    Xls,
    Ppt,
    Text,
    Html,
    /// An attached e-mail (.eml).
    Message,
}

/// The kind of a file of this (effective) content type, when Rave reads it.
pub fn kind_of(content_type: &str) -> Option<Kind> {
    let ct = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let kind = match ct.as_str() {
        "application/pdf" | "application/x-pdf" => Kind::Pdf,
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        | "application/vnd.openxmlformats-officedocument.wordprocessingml.template"
        | "application/vnd.ms-word.document.macroenabled.12"
        | "application/vnd.ms-word.template.macroenabled.12" => Kind::Docx,
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        | "application/vnd.openxmlformats-officedocument.spreadsheetml.template"
        | "application/vnd.ms-excel.sheet.macroenabled.12"
        | "application/vnd.ms-excel.template.macroenabled.12" => Kind::Xlsx,
        "application/vnd.openxmlformats-officedocument.presentationml.presentation"
        | "application/vnd.openxmlformats-officedocument.presentationml.slideshow"
        | "application/vnd.openxmlformats-officedocument.presentationml.template"
        | "application/vnd.ms-powerpoint.presentation.macroenabled.12"
        | "application/vnd.ms-powerpoint.slideshow.macroenabled.12"
        | "application/vnd.ms-powerpoint.template.macroenabled.12" => Kind::Pptx,
        "application/vnd.ms-excel.sheet.binary.macroenabled.12" => Kind::Xlsb,
        "application/rtf" | "text/rtf" | "application/x-rtf" | "text/richtext" => Kind::Rtf,
        "application/msword" => Kind::Doc,
        "application/vnd.ms-excel" | "application/msexcel" | "application/x-msexcel" => Kind::Xls,
        "application/vnd.ms-powerpoint" | "application/mspowerpoint" => Kind::Ppt,
        "text/plain" | "text/csv" | "text/tab-separated-values" | "text/calendar" | "text/vcard" | "text/x-vcard" | "text/markdown" => {
            Kind::Text
        }
        "text/html" | "application/xhtml+xml" => Kind::Html,
        "message/rfc822" => Kind::Message,
        _ if ct.starts_with("application/vnd.oasis.opendocument.") && !ct.ends_with("-flat-xml") => Kind::Odf,
        _ => return None,
    };
    Some(kind)
}

/// Why the built-in extractors gave no text.
#[derive(Debug, PartialEq, Eq)]
pub enum Fail {
    /// The file cannot be read (damaged, encrypted, not what its type says,
    /// over a limit): trying again will not help.
    Unreadable(String),
    /// Out of time.
    Timeout,
}

impl Fail {
    pub(crate) fn bad(why: impl Into<String>) -> Self {
        Fail::Unreadable(why.into())
    }
}

/// Where the text goes: up to a cap of raw bytes (whitespace is squeezed and
/// the text cut to the caller's limit afterwards), and the deadline.
pub(crate) struct Out {
    buf: String,
    cap: usize,
    deadline: Instant,
    ticks: u32,
}

impl Out {
    pub(crate) fn new(limit: usize, deadline: Instant) -> Self {
        // Room for the whitespace `truncate_text` squeezes out later.
        let cap = limit.saturating_mul(2).saturating_add(1024);
        Self { buf: String::with_capacity(limit.min(64 * 1024)), cap, deadline, ticks: 0 }
    }

    /// Enough text: the parsers stop.
    pub(crate) fn full(&self) -> bool {
        self.buf.len() >= self.cap
    }

    pub(crate) fn push(&mut self, s: &str) {
        let room = self.cap.saturating_sub(self.buf.len());
        if s.len() <= room {
            self.buf.push_str(s);
        } else {
            let mut cut = room;
            while cut > 0 && !s.is_char_boundary(cut) {
                cut -= 1;
            }
            self.buf.push_str(&s[..cut]);
            // Mark it full even when the cut left a byte or two.
            self.cap = self.buf.len();
        }
    }

    pub(crate) fn ch(&mut self, c: char) {
        if !self.full() {
            // Control characters other than layout ones are dropped.
            if c.is_control() && !matches!(c, '\n' | '\t') {
                self.buf.push(' ');
            } else {
                self.buf.push(c);
            }
        }
    }

    /// A line break, unless the text already ends with one.
    pub(crate) fn newline(&mut self) {
        if !self.buf.is_empty() && !self.buf.ends_with('\n') {
            self.ch('\n');
        }
    }

    /// A separator between two parts of the file.
    pub(crate) fn blank_line(&mut self) {
        if !self.buf.is_empty() && !self.buf.ends_with("\n\n") {
            self.newline();
            self.ch('\n');
        }
    }

    /// Time left? Cheap enough to call per element or per glyph.
    pub(crate) fn check(&mut self) -> Result<(), Fail> {
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks & 255 == 1 && Instant::now() >= self.deadline {
            return Err(Fail::Timeout);
        }
        Ok(())
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.buf.trim().is_empty()
    }

    pub(crate) fn text(&self) -> &str {
        &self.buf
    }

    fn into_text(self) -> String {
        self.buf
    }
}

/// What the worker process reads (`ocr-worker --kind <arg>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkerKind {
    /// A PDF's text layer.
    Pdf,
    /// A Word document through craft-doc-binary.
    Doc,
    /// A PowerPoint file through craft-ppt-binary.
    Ppt,
}

impl WorkerKind {
    pub(crate) fn arg(self) -> &'static str {
        match self {
            WorkerKind::Pdf => "pdf-text",
            WorkerKind::Doc => "doc-text",
            WorkerKind::Ppt => "ppt-text",
        }
    }

    pub(crate) fn from_arg(arg: &str) -> Option<Self> {
        [WorkerKind::Pdf, WorkerKind::Doc, WorkerKind::Ppt].into_iter().find(|k| k.arg() == arg)
    }
}

/// The process that reads PDF text layers and the doc/ppt files Rave's own
/// readers give up on: `<program> <args> ocr-worker --kind pdf-text|doc-text|ppt-text`,
/// run through `crate::ocr::run_limited`.
#[derive(Debug, Clone)]
pub struct Worker {
    program: PathBuf,
    program_args: Vec<String>,
    memory_bytes: u64,
}

impl Worker {
    pub fn new(program: PathBuf, program_args: Vec<String>, memory_bytes: u64) -> Self {
        Self { program, program_args, memory_bytes }
    }

    /// This binary (`/proc/self/exe`, which stays valid when an upgrade
    /// replaces the file), with `OCR_MEMORY_MB`. `None` where there is no
    /// such file to run.
    fn server(config: &AppConfig) -> Option<Self> {
        let exe = PathBuf::from("/proc/self/exe");
        exe.exists().then(|| Self::new(exe, Vec::new(), config.ocr_memory_mb.max(128) << 20))
    }

    /// The text of the file `data`, at most `limit` bytes, by `until`: the
    /// worker gets until then to read and is killed a moment after.
    async fn read(&self, kind: WorkerKind, data: &[u8], limit: usize, until: Instant) -> Result<String, WorkerFail> {
        use crate::ocr::{OcrError, WorkerLimits};
        let budget = until.saturating_duration_since(Instant::now());
        if budget.is_zero() {
            return Err(WorkerFail::Late);
        }
        let mut args: Vec<std::ffi::OsString> = self.program_args.iter().map(Into::into).collect();
        args.extend(["ocr-worker", "--kind", kind.arg()].map(Into::into));
        args.extend(["--limit".into(), limit.to_string().into(), "--budget-ms".into(), budget.as_millis().to_string().into()]);
        let limits = WorkerLimits { memory_bytes: self.memory_bytes, timeout: budget + Duration::from_millis(250) };
        let run = match crate::ocr::run_limited(&self.program, &args, data, &limits, limit).await {
            Ok(run) => run,
            // Killed at its wall time.
            Err(OcrError::Timeout) => return Err(WorkerFail::Late),
            Err(e) => return Err(WorkerFail::Limit(e.to_string())),
        };
        if run.code() == Some(crate::ocr::worker::EXIT_TIMEOUT) {
            return Err(WorkerFail::Late);
        }
        match run.outcome(limit) {
            Ok(()) => Ok(crate::search::mime::truncate_text(&String::from_utf8_lossy(&run.out), limit)),
            Err(OcrError::Unreadable(e)) => Err(WorkerFail::Unreadable(if e.is_empty() { "not readable".into() } else { e })),
            // Killed at its memory or CPU limit, or crashed.
            Err(e) => Err(WorkerFail::Limit(e.to_string())),
        }
    }
}

/// Why the worker gave no text.
enum WorkerFail {
    Unreadable(String),
    /// Out of time (stopped itself at the deadline, or killed).
    Late,
    /// Over its memory or CPU limit, or failed otherwise.
    Limit(String),
}

/// The built-in extractors and their limits.
pub struct Builtin {
    pub max_bytes: u64,
    pub timeout: Duration,
    slots: Arc<Semaphore>,
    /// Reads PDF text layers and gives doc/ppt a second try; `None`: no PDF
    /// text layers, no second try.
    worker: Option<Worker>,
}

impl Builtin {
    /// Without a worker: PDFs are not read (see [`Builtin::with_worker`]).
    pub fn new(max_bytes: u64, timeout: Duration) -> Self {
        Self { max_bytes, timeout, slots: Arc::new(Semaphore::new(SLOTS)), worker: None }
    }

    pub fn with_worker(mut self, worker: Option<Worker>) -> Self {
        self.worker = worker;
        self
    }

    pub fn from_config(config: &AppConfig) -> Self {
        let worker = Worker::server(config);
        if worker.is_none() {
            tracing::warn!("No /proc/self/exe to run the text reader as a worker: Rave does not read PDF text layers, nor Word 6/95 documents");
        }
        Self::new(config.extract_max_bytes(), Duration::from_secs(config.extract_timeout_secs.unwrap_or(30).max(1))).with_worker(worker)
    }

    /// Whether a file of this (effective) type and size is read here.
    pub fn allows(&self, content_type: &str, size: u64) -> bool {
        size > 0 && size <= self.max_bytes && kind_of(content_type).is_some_and(|k| k != Kind::Pdf || self.worker.is_some())
    }

    /// What decides which attachments give text (see `Extractor::extractor_key`).
    pub fn key(&self) -> String {
        let key = format!("builtin_text={VERSION};text_max={}", self.max_bytes);
        if self.worker.is_some() { key } else { format!("{key};worker=off") }
    }

    /// The text of one file, at most `limit` bytes of it. Waits for a free
    /// slot until `deadline` (`Busy` after it); once reading, the file has
    /// `timeout`, cut short by the deadline (`OutOfTime`).
    pub async fn extract(&self, data: &[u8], content_type: &str, limit: usize, deadline: Option<Instant>) -> Result<String, BuiltinError> {
        let Some(kind) = kind_of(content_type) else { return Err(BuiltinError::Unreadable(format!("type {content_type}"))) };
        let permit = match deadline {
            None => self.slots.clone().acquire_owned().await,
            Some(at) => match tokio::time::timeout_at(at.into(), self.slots.clone().acquire_owned()).await {
                Ok(p) => p,
                Err(_) => return Err(BuiltinError::Busy),
            },
        }
        .map_err(|_| BuiltinError::Unreadable("shutting down".into()))?;
        let own = Instant::now() + self.timeout;
        let (until, cut_by_deadline) = match deadline {
            Some(at) if at < own => (at, true),
            _ => (own, false),
        };
        let late = || if cut_by_deadline { BuiltinError::OutOfTime } else { BuiltinError::Timeout };
        if kind == Kind::Pdf {
            // In the worker process; the slot is held until it has ended
            // (or been killed).
            let _permit = permit;
            let Some(worker) = &self.worker else { return Err(BuiltinError::Unreadable("PDFs are not read here".into())) };
            return match worker.read(WorkerKind::Pdf, data, limit, until).await {
                Ok(text) => Ok(text),
                Err(WorkerFail::Unreadable(e)) => Err(BuiltinError::Unreadable(e)),
                Err(WorkerFail::Late) => {
                    tracing::info!(size = data.len(), "PDF text reader: out of time, stopped");
                    Err(late())
                }
                Err(WorkerFail::Limit(e)) => {
                    tracing::info!(size = data.len(), error = %e, "PDF text reader: stopped at its limits");
                    Err(BuiltinError::Failed(e))
                }
            };
        }
        let owned = data.to_vec();
        let job = tokio::task::spawn_blocking(move || {
            // The permit goes with the thread: a parser that runs past the
            // timeout still holds its slot until it notices.
            let _permit = permit;
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(kind, &owned, limit, until, 0)))
        });
        let first = match tokio::time::timeout_at((until + Duration::from_millis(250)).into(), job).await {
            Err(_) => return Err(late()),
            Ok(Err(e)) => Err(BuiltinError::Unreadable(format!("the reader stopped: {e}"))),
            Ok(Ok(Err(_panic))) => Err(BuiltinError::Unreadable("the reader failed on this file".into())),
            Ok(Ok(Ok(Err(Fail::Timeout)))) => return Err(late()),
            Ok(Ok(Ok(Err(Fail::Unreadable(e))))) => Err(BuiltinError::Unreadable(e)),
            Ok(Ok(Ok(Ok(text)))) => Ok(text),
        };
        // Word and PowerPoint files Rave's readers gave up on (Word 6/95,
        // variants they do not know) or found no text in: craft-libs reads
        // them again, in the worker process.
        let second = match kind {
            Kind::Doc => WorkerKind::Doc,
            Kind::Ppt => WorkerKind::Ppt,
            _ => return first,
        };
        let worth = match &first {
            Ok(text) => text.trim().is_empty(),
            Err(BuiltinError::Unreadable(e)) => e != "encrypted",
            Err(_) => false,
        };
        let Some(worker) = self.worker.as_ref().filter(|_| worth) else { return first };
        let _slot = match deadline {
            None => self.slots.clone().acquire_owned().await,
            Some(at) => match tokio::time::timeout_at(at.into(), self.slots.clone().acquire_owned()).await {
                Ok(p) => p,
                Err(_) => return Err(BuiltinError::Busy),
            },
        };
        match worker.read(second, data, limit, until).await {
            Ok(text) if !text.trim().is_empty() => Ok(text),
            Ok(_) | Err(WorkerFail::Unreadable(_)) => first,
            Err(WorkerFail::Late) if cut_by_deadline => Err(BuiltinError::OutOfTime),
            Err(WorkerFail::Late) => {
                tracing::info!(size = data.len(), kind = second.arg(), "Office reader (second try): out of time, stopped");
                first
            }
            Err(WorkerFail::Limit(e)) => {
                tracing::info!(size = data.len(), kind = second.arg(), error = %e, "Office reader (second try): stopped at its limits");
                first
            }
        }
    }
}

/// Why the built-in extractors gave no text (see `ExtractError`).
#[derive(Debug, PartialEq, Eq)]
pub enum BuiltinError {
    Unreadable(String),
    Timeout,
    /// The deadline passed while reading.
    OutOfTime,
    /// No free slot before the deadline.
    Busy,
    /// The worker hit its memory or CPU limit, or failed: worth another
    /// try, up to the callers' attempts, then given up on.
    Failed(String),
}

/// Read one file in this thread: the text, whitespace squeezed, at most
/// `limit` bytes. `depth`: how deep inside attached messages.
/// PDFs are not read here, only in the worker process (`worker_text`): one
/// attached to an attached e-mail gives no text.
pub(crate) fn read(kind: Kind, data: &[u8], limit: usize, deadline: Instant, depth: u8) -> Result<String, Fail> {
    let mut out = Out::new(limit, deadline);
    let result = match kind {
        Kind::Pdf => Err(Fail::bad("PDFs are read in the worker process")),
        Kind::Docx => zipxml::docx(data, &mut out),
        Kind::Xlsx => zipxml::xlsx(data, &mut out),
        Kind::Xlsb => craft::xlsb(data, &mut out),
        Kind::Pptx => zipxml::pptx(data, &mut out),
        Kind::Odf => zipxml::odf(data, &mut out),
        Kind::Rtf => rtf::read(data, &mut out),
        Kind::Doc => ole::doc(data, &mut out),
        Kind::Xls => ole::xls(data, &mut out),
        Kind::Ppt => ole::ppt(data, &mut out),
        Kind::Text => text::plain(data, &mut out),
        Kind::Html => text::html(data, &mut out),
        Kind::Message => text::message(data, &mut out, depth),
    };
    finish(out, result, limit)
}

/// What the worker process (`ocr-worker --kind pdf-text|doc-text|ppt-text`)
/// reads, at most `limit` bytes; only the worker, the probe command and
/// tests call it. The PDF interpreter is stopped at `deadline` (a panic,
/// caught here, like any other panic of the readers); craft's doc and ppt
/// readers cannot be stopped, the worker is killed instead.
pub(crate) fn worker_text(kind: WorkerKind, data: &[u8], limit: usize, deadline: Instant) -> Result<String, Fail> {
    let mut out = Out::new(limit, deadline);
    let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match kind {
        WorkerKind::Pdf => pdf::read(data, &mut out),
        WorkerKind::Doc => craft::doc(data, &mut out),
        WorkerKind::Ppt => craft::ppt(data, &mut out),
    })) {
        Ok(r) => r,
        Err(p) if p.is::<pdf::DeadlinePassed>() => Err(Fail::Timeout),
        Err(_) => Err(Fail::bad("the reader failed on this file")),
    };
    finish(out, result, limit)
}

/// The text layer of a PDF (`worker_text` for a PDF).
#[cfg(test)]
pub(crate) fn pdf_text(data: &[u8], limit: usize, deadline: Instant) -> Result<String, Fail> {
    worker_text(WorkerKind::Pdf, data, limit, deadline)
}

/// Whether `payload` is the PDF reader stopping at its deadline (the
/// worker's panic hook keeps quiet about those).
pub(crate) fn is_deadline_panic(payload: &(dyn std::any::Any + Send)) -> bool {
    payload.is::<pdf::DeadlinePassed>()
}

pub use probe::run as probe;

fn finish(out: Out, result: Result<(), Fail>, limit: usize) -> Result<String, Fail> {
    match result {
        Ok(()) => {}
        // Ran out of time with text in hand: keep it (the rest of a long
        // file is lost).
        Err(Fail::Timeout) if !out.is_empty() => {}
        // A damaged end after real text: keep what was read.
        Err(Fail::Unreadable(_)) if out.text().trim().len() >= 64 => {}
        Err(e) => return Err(e),
    }
    Ok(crate::search::mime::truncate_text(&out.into_text(), limit))
}

#[cfg(test)]
pub(crate) mod tests;
