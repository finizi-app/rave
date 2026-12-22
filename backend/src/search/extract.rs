//! Where attachment text comes from: Rave's own readers
//! (`search::builtin`) and the built-in OCR (`crate::ocr`). What each reads:
//!
//! - PDF, OOXML (docx, xlsx, pptx), xlsb, OpenDocument, RTF, the legacy
//!   binary Office files (Word 6/95 and later, Excel 5/95 and later,
//!   PowerPoint), plain text, CSV, HTML and attached messages: Rave itself.
//! - PDFs: Rave reads the text layer, the built-in OCR the pages that have
//!   none (scans).
//! - Images (JPEG, PNG, WebP, TIFF, JPEG 2000, HEIC): the built-in OCR when
//!   it is on.
//!
//! Apache Tika was an optional extra reader up to 0.21; Rave no longer uses
//! it (`TIKA_*` settings are ignored, with a note in the log).

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::config::AppConfig;
use crate::ocr::{Ocr, OcrError};
use crate::search::builtin::{Builtin, BuiltinError};

/// Why an attachment's text could not be extracted.
#[derive(Debug, PartialEq, Eq)]
pub enum ExtractError {
    Timeout,
    /// The file cannot be read (encrypted, damaged, unknown): trying again
    /// will not help.
    Unreadable(String),
    /// Worth another try later.
    Failed(String),
    /// No reader slot (Rave's readers or the built-in OCR) came free before
    /// the deadline: the file was not tried, so this is no failure of the
    /// message.
    Busy,
    /// The deadline passed while reading.
    OutOfTime,
}

impl std::fmt::Display for ExtractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExtractError::Timeout => write!(f, "text extraction timed out"),
            ExtractError::Unreadable(e) => write!(f, "the file cannot be read ({e})"),
            ExtractError::Failed(e) => write!(f, "text extraction failed: {e}"),
            ExtractError::Busy => write!(f, "the readers are busy with other files"),
            ExtractError::OutOfTime => write!(f, "out of time"),
        }
    }
}

impl From<BuiltinError> for ExtractError {
    fn from(e: BuiltinError) -> Self {
        match e {
            BuiltinError::Unreadable(e) => ExtractError::Unreadable(e),
            BuiltinError::Timeout => ExtractError::Timeout,
            BuiltinError::OutOfTime => ExtractError::OutOfTime,
            BuiltinError::Busy => ExtractError::Busy,
            BuiltinError::Failed(e) => ExtractError::Failed(e),
        }
    }
}

impl From<OcrError> for ExtractError {
    fn from(e: OcrError) -> Self {
        match e {
            OcrError::Unreadable(e) => ExtractError::Unreadable(format!("OCR: {e}")),
            OcrError::Timeout => ExtractError::Timeout,
            OcrError::Failed(e) => ExtractError::Failed(format!("OCR: {e}")),
            OcrError::Busy => ExtractError::Busy,
        }
    }
}

impl ExtractError {
    /// Worth another try (not `Unreadable`).
    fn retryable(&self) -> bool {
        !matches!(self, ExtractError::Unreadable(_))
    }
}

/// The configured sources of attachment text.
pub struct Extractor {
    /// Rave's own readers; always there outside tests.
    pub builtin: Option<Arc<Builtin>>,
    pub ocr: Option<Arc<Ocr>>,
}

static GLOBAL: OnceLock<Arc<Extractor>> = OnceLock::new();

/// The longest the backfill waits for one attachment: well inside a sync
/// cycle (`SYNC_CYCLE_TIMEOUT_SECS`, 120 s), which would otherwise be cut
/// off before the attachment is recorded as failed, and so be tried again
/// at once, every cycle.
pub const MAX_TIMEOUT: Duration = Duration::from_secs(90);

/// The extractor key of a Rave from before OCR support without Tika: a
/// database that never recorded a key was read with that.
const LEGACY_KEY: &str = "tika=off";

/// Set up Rave's own readers and the built-in OCR from the config.
pub fn init(config: &AppConfig) {
    if let Some(note) = retired_tika_note(std::env::vars()) {
        tracing::warn!("{note}");
    }
    let ocr = crate::ocr::init(config);
    let builtin = Builtin::from_config(config);
    tracing::info!(max_bytes = builtin.max_bytes, timeout_secs = builtin.timeout.as_secs(), "Attachment text read by Rave (PDF, Office, OpenDocument, RTF, text)");
    let _ = GLOBAL.set(Arc::new(Extractor::new(Some(Arc::new(builtin)), ocr)));
}

/// The note for an upgrade from a Rave that used Tika: the `TIKA_*`
/// settings (with a value) that are now ignored. `TIKA_OCR_LANGS` has its
/// own advice (`crate::ocr::init`).
fn retired_tika_note(vars: impl Iterator<Item = (String, String)>) -> Option<String> {
    let mut set: Vec<String> = vars
        .filter(|(k, v)| k.starts_with("TIKA_") && k != "TIKA_OCR_LANGS" && !v.trim().is_empty())
        .map(|(k, _)| k)
        .collect();
    if set.is_empty() {
        return None;
    }
    set.sort();
    let mut note = format!("Tika is no longer used; you can remove it to free memory. Rave reads attachments itself; ignored: {}", set.join(", "));
    if set.iter().any(|k| k == "TIKA_MAX_BYTES") {
        note.push_str(" (EXTRACT_MAX_BYTES sets the largest attachment Rave reads)");
    }
    Some(note)
}

/// The configured extractor, when attachment text is read at all.
pub fn global() -> Option<&'static Arc<Extractor>> {
    GLOBAL.get()
}

impl Extractor {
    pub fn new(builtin: Option<Arc<Builtin>>, ocr: Option<Arc<Ocr>>) -> Self {
        Self { builtin, ocr }
    }

    fn builtin_reads(&self, content_type: &str, size: u64) -> Option<&Builtin> {
        self.builtin.as_deref().filter(|b| b.allows(content_type, size))
    }

    fn ocr_reads(&self, content_type: &str, size: u64) -> Option<&Ocr> {
        self.ocr.as_deref().filter(|o| o.allows(content_type, size))
    }

    /// Whether an attachment of this (effective) type and size is read.
    pub fn allows(&self, content_type: &str, size: u64) -> bool {
        self.builtin_reads(content_type, size).is_some() || self.ocr_reads(content_type, size).is_some()
    }

    /// How long one attachment may take: Rave's reader and the OCR's time (a
    /// PDF goes to both), within `MAX_TIMEOUT`.
    pub fn timeout(&self) -> Duration {
        let builtin = self.builtin.as_ref().map_or(Duration::ZERO, |b| b.timeout);
        let ocr = self.ocr.as_ref().map_or(Duration::ZERO, |o| o.timeout);
        (builtin + ocr).min(MAX_TIMEOUT)
    }

    /// Scanned pages and images are read (the built-in OCR).
    pub fn ocr_on(&self) -> bool {
        self.ocr.is_some()
    }

    /// What decides which attachments give text: when it changes,
    /// attachments that gave none are worth reading again (see
    /// `db::attachment_index::start_recheck`). The OCR's part stays last
    /// (`crate::ocr::adds_only_heic`).
    pub fn extractor_key(&self) -> String {
        let parts: Vec<String> = [self.builtin.as_ref().map(|b| b.key()), self.ocr.as_ref().map(|o| o.key())].into_iter().flatten().collect();
        if parts.is_empty() { "readers=off".to_string() } else { parts.join(";") }
    }

    /// The key of a Rave from before OCR support (a database that never
    /// recorded one).
    pub fn legacy_extractor_key(&self) -> String {
        LEGACY_KEY.to_string()
    }

    /// The text of one attachment, at most `limit` bytes of it. A PDF gives
    /// its text layer followed by the OCR's text of its scanned pages. With
    /// a deadline of `timeout()` from now, as `extract_by`: a reader still
    /// at it then gives `OutOfTime`, a reader slot not free by then `Busy`.
    // The chat index's (feature `matrix`); mail goes through `extract_by`.
    #[cfg_attr(not(feature = "matrix"), allow(dead_code))]
    pub async fn extract(&self, data: &[u8], content_type: &str, limit: usize) -> Result<String, ExtractError> {
        self.extract_by(data, content_type, limit, Some(std::time::Instant::now() + self.timeout()), None).await
    }

    /// `extract` with a deadline: Rave's reader still reading then gives
    /// `OutOfTime`, and the OCR (or Rave's reader) waits for a free worker
    /// only until then (`Busy`). Once the OCR's worker runs it has its own
    /// `OCR_TIMEOUT_SECS`, whatever the deadline: time spent queued behind
    /// other files never counts against this one.
    ///
    /// `context`: text the file came with (the mail's), whose language the
    /// OCR reads first (`crate::ocr::order`). A PDF's text layer, when it
    /// has some words, is the context of its scanned pages instead.
    pub async fn extract_by(
        &self,
        data: &[u8],
        content_type: &str,
        limit: usize,
        deadline: Option<std::time::Instant>,
        context: Option<&str>,
    ) -> Result<String, ExtractError> {
        let size = data.len() as u64;
        let builtin = self.builtin_reads(content_type, size);
        let ocr = self.ocr_reads(content_type, size);
        match (builtin, ocr) {
            (None, None) => Err(ExtractError::Unreadable(format!("type {content_type} is not read"))),
            (None, Some(o)) => Ok(o.extract_by(data, content_type, limit, deadline, context).await?),
            (Some(b), None) => Ok(b.extract(data, content_type, limit, deadline).await?),
            (Some(b), Some(o)) => {
                let layer = match b.extract(data, content_type, limit, deadline).await.map_err(ExtractError::from) {
                    Err(e @ (ExtractError::OutOfTime | ExtractError::Busy)) => return Err(e),
                    other => other,
                };
                let room = limit.saturating_sub(layer.as_ref().map_or(0, |t| t.len() + 2));
                // The PDF's own text says more than the mail's, when it has some.
                let own = layer.as_deref().ok().filter(|t| crate::ocr::order::letters(t) >= crate::ocr::order::MIN_RESULT_LETTERS);
                let context = own.or(context);
                let scanned = if room >= 64 {
                    o.extract_by(data, content_type, room, deadline, context).await.map_err(ExtractError::from)
                } else {
                    Ok(String::new())
                };
                if scanned == Err(ExtractError::Busy) {
                    // The scanned pages are still to read: not done.
                    return Err(ExtractError::Busy);
                }
                combine(layer, scanned)
            }
        }
    }
}

/// The text layer and the OCR's text: what there is, or (neither gave any) the
/// error worth retrying.
fn combine(layer: Result<String, ExtractError>, scanned: Result<String, ExtractError>) -> Result<String, ExtractError> {
    match (layer, scanned) {
        (Ok(a), Ok(b)) => Ok([a.trim(), b.trim()].iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join("\n\n")),
        (Ok(a), Err(e)) | (Err(e), Ok(a)) => {
            if a.trim().is_empty() && e.retryable() { Err(e) } else { Ok(a) }
        }
        (Err(a), Err(b)) => Err(if a.retryable() { a } else { b }),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A built-in OCR whose worker echoes "ocr: <input>".
    pub(crate) fn fake_ocr() -> Arc<Ocr> {
        script_ocr("printf 'ocr: '; cat", 1)
    }

    /// A built-in OCR whose worker is the shell script `script` (the file on
    /// stdin), reading images of at least `min_image_bytes`.
    pub(crate) fn script_ocr(script: &str, min_image_bytes: u64) -> Arc<Ocr> {
        let config: AppConfig = figment::Figment::new().merge(("ocr_min_image_bytes", min_image_bytes)).merge(("ocr_timeout_secs", 5)).extract().unwrap();
        Arc::new(Ocr::new("/bin/sh".into(), vec!["-c".into(), script.into(), "sh".into()], "/x".into(), "swe".into(), &config))
    }

    /// How a [`FakeReader`]'s worker answers.
    pub(crate) enum Fake {
        /// "ocr: <input>".
        Echo,
        /// Fails (exit 1): worth another try.
        Fail,
        /// Cannot read the file (`EXIT_UNREADABLE`).
        Unreadable,
    }

    /// An extractor that reads PDFs and images through a fake OCR worker
    /// (and nothing else), counting the files it was given: for the tests of
    /// what is read when, as the fake Tika server was before.
    pub(crate) struct FakeReader {
        pub x: Extractor,
        dir: tempfile::TempDir,
    }

    impl FakeReader {
        /// Images of at least `min_image_bytes` are read.
        pub(crate) fn new(fake: Fake, min_image_bytes: u64) -> Self {
            let dir = tempfile::TempDir::new().unwrap();
            // The worker may write no file (RLIMIT_FSIZE 0), but it may
            // make a directory: one per file read.
            let hits = dir.path().join("hits");
            std::fs::create_dir(&hits).unwrap();
            let count = format!("mkdir \"{}/$$\";", hits.display());
            let script = match fake {
                Fake::Echo => format!("{count} printf 'ocr: '; cat"),
                Fake::Fail => format!("{count} cat > /dev/null; exit 1"),
                Fake::Unreadable => format!("{count} cat > /dev/null; exit {}", crate::ocr::worker::EXIT_UNREADABLE),
            };
            Self { x: Extractor::new(None, Some(script_ocr(&script, min_image_bytes))), dir }
        }

        /// The files given to the worker so far.
        pub(crate) fn hits(&self) -> usize {
            std::fs::read_dir(self.dir.path().join("hits")).map_or(0, |d| d.count())
        }
    }

    #[tokio::test]
    async fn who_reads_what() {
        // The built-in OCR alone: images and PDFs, nothing else.
        let ocr = Extractor::new(None, Some(fake_ocr()));
        assert_eq!(ocr.extract(b"scan", "image/jpeg", 1000).await.unwrap(), "ocr: scan");
        assert_eq!(ocr.extract(b"doc", "application/pdf", 1000).await.unwrap(), "ocr: doc");
        assert!(!ocr.allows("application/msword", 10) && ocr.allows("image/tiff", 10));
        assert!(matches!(ocr.extract(b"x", "application/msword", 100).await, Err(ExtractError::Unreadable(_))));
        assert!(ocr.ocr_on());
        // Rave's readers and the OCR: Office files are Rave's, images the OCR's.
        let both = Extractor::new(Some(builtin()), Some(fake_ocr()));
        assert_eq!(both.extract(&docx("from Rave"), DOCX, 1000).await.unwrap(), "from Rave");
        assert_eq!(both.extract(b"scan", "image/png", 1000).await.unwrap(), "ocr: scan");
        // Nothing at all: nothing is read.
        let none = Extractor::new(None, None);
        assert!(!none.allows(DOCX, 10) && !none.ocr_on());
    }

    #[tokio::test]
    async fn fake_reader_counts_and_fails() {
        let r = FakeReader::new(Fake::Echo, 10);
        assert_eq!(r.x.extract(b"quote", "application/pdf", 100).await.unwrap(), "ocr: quote");
        assert!(!r.x.allows("image/jpeg", 4), "under the image floor");
        assert_eq!(r.hits(), 1);
        let f = FakeReader::new(Fake::Fail, 10);
        assert!(matches!(f.x.extract(b"quote", "application/pdf", 100).await, Err(ExtractError::Failed(_))));
        assert_eq!(f.hits(), 1);
    }

    #[test]
    fn keys() {
        let ocr = Extractor::new(None, Some(fake_ocr()));
        assert_eq!(ocr.extractor_key(), fake_ocr().key());
        assert_ne!(ocr.extractor_key(), ocr.legacy_extractor_key(), "a database from before OCR support is read again");
        assert_eq!(Extractor::new(None, None).extractor_key(), "readers=off");
    }

    #[test]
    fn retired_tika_settings_are_named_once() {
        let vars = |v: &[(&str, &str)]| v.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>().into_iter();
        assert_eq!(retired_tika_note(vars(&[("DATA_DIR", "/data"), ("TIKA_URL", " ")])), None, "empty: nothing to say");
        let note = retired_tika_note(vars(&[("TIKA_URL", "http://tika:9998"), ("TIKA_OCR", "true"), ("TIKA_OCR_LANGS", "swe")])).unwrap();
        assert!(note.starts_with("Tika is no longer used; you can remove it to free memory."), "{note}");
        assert!(note.ends_with("ignored: TIKA_OCR, TIKA_URL"), "{note}");
        let note = retired_tika_note(vars(&[("TIKA_MAX_BYTES", "50000000")])).unwrap();
        assert!(note.contains("EXTRACT_MAX_BYTES"), "{note}");
    }

    /// Rave's own readers with the shell script `script` as the worker (it
    /// gets the file on stdin) and a timeout of `secs`.
    pub(crate) fn sh_builtin(script: &str, secs: u64) -> Builtin {
        let worker = crate::search::builtin::Worker::new("/bin/sh".into(), vec!["-c".into(), script.into(), "sh".into()], 256 << 20);
        Builtin::new(1 << 20, Duration::from_secs(secs)).with_worker(Some(worker))
    }

    /// Rave's own readers, PDFs read by the real worker (the server binary)
    /// when there is one; for tests that read no PDFs.
    pub(crate) fn builtin() -> Arc<Builtin> {
        Arc::new(Builtin::new(1 << 20, Duration::from_secs(5)).with_worker(crate::search::builtin::tests::pdf_worker(1024 << 20)))
    }

    /// Rave's own readers, for tests that need PDF text: without the server
    /// binary as the worker they fail and say why, rather than find no text.
    pub(crate) fn builtin_reading_pdfs() -> Arc<Builtin> {
        Arc::new(Builtin::new(1 << 20, Duration::from_secs(5)).with_worker(Some(crate::search::builtin::tests::require_pdf_worker(1024 << 20))))
    }

    const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";

    fn docx(text: &str) -> Vec<u8> {
        crate::search::builtin::tests::docx_with(&format!("<w:p><w:r><w:t>{text}</w:t></w:r></w:p>"))
    }

    #[tokio::test]
    async fn rave_alone() {
        let alone = Extractor::new(Some(builtin()), None);
        assert!(alone.allows(DOCX, 10) && alone.allows("application/vnd.ms-excel.sheet.binary.macroenabled.12", 10) && alone.allows("message/rfc822", 10));
        assert!(!alone.allows("image/jpeg", 100_000) && !alone.ocr_on());
        assert_eq!(alone.extract(&docx("alone"), DOCX, 1000).await.unwrap(), "alone");
        assert!(matches!(alone.extract(b"broken", DOCX, 1000).await, Err(ExtractError::Unreadable(_))));
    }

    #[tokio::test]
    async fn pdfs_text_layer_and_scans() {
        let pdf = std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/extract/standard-font.pdf")).unwrap();
        // The built-in OCR: Rave reads the text layer, the OCR the scans.
        let x = Extractor::new(Some(builtin_reading_pdfs()), Some(fake_ocr()));
        let text = x.extract(&pdf, "application/pdf", 10_000).await.unwrap();
        assert!(text.starts_with("Invoice number 4711 for Example") && text.contains("\n\nocr: %PDF"), "{text}");
        // Rave alone, no OCR: the text layer.
        let alone = Extractor::new(Some(builtin_reading_pdfs()), None);
        assert!(alone.extract(&pdf, "application/pdf", 10_000).await.unwrap().starts_with("Invoice number"));
    }

    #[test]
    fn rave_readers_in_the_key() {
        let without = Extractor::new(None, Some(fake_ocr()));
        let with = Extractor::new(Some(builtin()), Some(fake_ocr()));
        assert_ne!(with.extractor_key(), without.extractor_key(), "attachments that gave no text are read again");
        assert_ne!(with.extractor_key(), with.legacy_extractor_key());
        assert!(with.extractor_key().contains(&format!("builtin_text={}", crate::search::builtin::VERSION)));
        // The OCR's part stays last, so an upgrade that only adds HEIC
        // (`ocr::HEIC_KEY`) is still seen as one.
        assert!(with.extractor_key().ends_with(&fake_ocr().key()));
        let heic_known = with.extractor_key().strip_suffix(crate::ocr::HEIC_KEY).map(str::to_string);
        if let Some(known) = heic_known {
            assert!(crate::ocr::adds_only_heic(&known, &with.extractor_key()));
        }
        // The same setup again: no re-check.
        assert!(crate::ocr::drops_only_languages(&with.extractor_key(), &Extractor::new(Some(builtin()), Some(fake_ocr())).extractor_key()));
    }

    #[test]
    fn combined_results() {
        let ok = |s: &str| Ok::<_, ExtractError>(s.to_string());
        assert_eq!(combine(ok("a"), ok("")), ok("a"));
        assert_eq!(combine(ok(""), Err(ExtractError::Timeout)), Err(ExtractError::Timeout), "nothing yet: try again");
        assert_eq!(combine(ok("layer"), Err(ExtractError::Timeout)), ok("layer"));
        assert_eq!(combine(Err(ExtractError::Unreadable("x".into())), ok("scan")), ok("scan"));
        assert_eq!(combine(Err(ExtractError::Unreadable("x".into())), Err(ExtractError::Timeout)), Err(ExtractError::Timeout));
    }
}
