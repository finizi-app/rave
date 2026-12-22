//! Attachment names and contents for the search index: which attachments are
//! read (by Rave itself or the built-in OCR: `search::extract`), the text
//! that comes back (capped per message), and what to record about the
//! message (indexed, try again later, or later without blame).

use std::time::Instant;

use crate::imap::types::ImapAttachment;
use crate::search::engine::{AttachmentFields, AttachmentText};
use crate::search::extract::{ExtractError, Extractor};
use crate::search::mime::effective_type;

/// Most attachment text indexed per message.
pub const MAX_TEXT_PER_MESSAGE: usize = 1024 * 1024;

/// What became of a message's attachments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Every attachment that should be read was read (or cannot be read at
    /// all): `count` of them gave text.
    Done { count: u32 },
    /// Some attachment failed in a way worth another try (timeout, a reader
    /// at its limits): retry later with backoff. Text extracted so far is indexed.
    Retry { count: u32 },
    /// Time ran out before the attachments were read: not the message's
    /// fault, nothing is recorded and it is done later.
    Deferred,
    /// The built-in OCR had no free worker in time (other files, maybe other
    /// users', were being read): nothing is recorded, not even for the
    /// message at the head of the backlog, since it was never tried.
    Waiting,
}

/// The names of the attachments worth indexing: those with a file name,
/// except images embedded in the HTML (they have a Content-ID).
pub fn attachment_names(attachments: &[ImapAttachment]) -> Vec<String> {
    attachments
        .iter()
        .filter(|a| !(a.content_id.is_some() && a.content_type.to_ascii_lowercase().starts_with("image/")))
        .filter_map(|a| a.filename.as_deref().map(str::trim).filter(|n| !n.is_empty()).map(str::to_string))
        .collect()
}

/// Whether the attachment is read (type allowed, size within limits).
pub fn wanted(x: &Extractor, content_type: &str, filename: Option<&str>, size: u64) -> bool {
    x.allows(&effective_type(content_type, filename), size)
}

/// An attachment in a message's cached list (`attachments_json`).
#[derive(serde::Deserialize)]
struct Meta {
    filename: Option<String>,
    #[serde(default)]
    content_type: String,
    #[serde(default)]
    size: u64,
}

/// The `LIKE` patterns that find HEIC/HEIF attachments in the cached lists
/// (`has_heic` decides).
pub const HEIC_LIKE: [&str; 3] = ["%heic%", "%heif%", "%.hif\"%"];

/// Whether a cached attachment list has a HEIC/HEIF picture the built-in
/// OCR reads: after an upgrade to a build that reads them, such messages are
/// read again (`crate::ocr::adds_only_heic`).
pub fn has_heic(ocr: &crate::ocr::Ocr, attachments_json: &str) -> bool {
    let Ok(list) = serde_json::from_str::<Vec<Meta>>(attachments_json) else { return false };
    list.iter().any(|m| {
        let ct = effective_type(&m.content_type, m.filename.as_deref());
        matches!(ct.as_str(), "image/heic" | "image/heif" | "image/heic-sequence" | "image/heif-sequence") && ocr.allows(&ct, m.size)
    })
}

/// Whether a message whose attachments were read before (or given up on)
/// is worth reading again with today's readers: it was given up on (the
/// timeout may be longer now), or it has more attachments they would read
/// than gave text (one gave none, or was not sent then: an image before
/// OCR). Without the attachment list, it is read again to find out.
pub fn worth_reading_again(x: &Extractor, given_up: bool, with_text: u32, attachments_json: Option<&str>) -> bool {
    if given_up {
        return true;
    }
    let Some(list) = attachments_json.and_then(|j| serde_json::from_str::<Vec<Meta>>(j).ok()) else {
        return true;
    };
    let readable = list.iter().filter(|m| x.allows(&effective_type(&m.content_type, m.filename.as_deref()), m.size)).count();
    readable > with_text as usize
}

/// The names of the attachments that already have text in the index: read
/// again, those are not read a second time.
pub fn names_with_text(texts: &[AttachmentText]) -> std::collections::HashSet<String> {
    texts.iter().filter(|t| !t.text.is_empty() && !t.name.is_empty()).map(|t| t.name.clone()).collect()
}

/// The texts kept from the index followed by the new ones (attachments read
/// again), within `MAX_TEXT_PER_MESSAGE`.
pub fn merge_texts(kept: Vec<AttachmentText>, new: Vec<AttachmentText>) -> Vec<AttachmentText> {
    let mut used: usize = kept.iter().map(|t| t.text.len() + 1).sum();
    let mut out = kept;
    for t in new {
        if out.iter().any(|k| k.name == t.name && k.text == t.text) {
            continue;
        }
        if used + t.text.len() + 1 > MAX_TEXT_PER_MESSAGE {
            break;
        }
        used += t.text.len() + 1;
        out.push(t);
    }
    out
}

/// What a mail says about the language of its attachments: its subject
/// and the start of its text (`crate::ocr::order` reads no further).
pub fn ocr_context(subject: Option<&str>, body: &str) -> String {
    let body = body[..body.floor_char_boundary(8 * 1024)].trim();
    match subject.map(str::trim).filter(|s| !s.is_empty()) {
        Some(subject) => format!("{subject}\n{body}"),
        None => body.to_string(),
    }
}

/// `ocr_context` from a cached body: only the start of the HTML is made
/// plain (a newsletter can be megabytes of it).
pub fn ocr_context_of(subject: &str, text_plain: Option<&str>, html: Option<&str>) -> String {
    let start = |t: &str, n: usize| t[..t.floor_char_boundary(n)].to_string();
    let body = crate::snippet::body_text(text_plain.map(|t| start(t, 8 * 1024)).as_deref(), html.map(|h| start(h, 64 * 1024)).as_deref());
    ocr_context(Some(subject), &body)
}

/// Read the attachments worth reading. `deadline`: no new attachment is
/// started after it, and one still being read then is abandoned
/// (`Deferred`). An attachment for the built-in OCR waits for a worker until
/// then (`Waiting` if none came free) and, once started, runs to the OCR's
/// own timeout. `context`: the mail's subject and text, whose language the
/// OCR reads first (`crate::ocr::order`).
pub async fn extract(x: &Extractor, attachments: &[ImapAttachment], deadline: Instant, context: Option<&str>) -> (AttachmentFields, Outcome) {
    let names = attachment_names(attachments);
    let mut texts: Vec<AttachmentText> = Vec::new();
    let mut used = 0usize;
    let mut retry = false;
    for (i, a) in attachments.iter().enumerate() {
        let ct = effective_type(&a.content_type, a.filename.as_deref());
        if !x.allows(&ct, a.data.len() as u64) {
            continue;
        }
        let room = MAX_TEXT_PER_MESSAGE.saturating_sub(used);
        if room < 64 {
            break;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return (AttachmentFields { names, texts: None }, Outcome::Deferred);
        }
        let name = a.filename.clone().unwrap_or_else(|| format!("attachment-{}", i + 1));
        match x.extract_by(&a.data, &ct, room, Some(deadline), context).await {
            Ok(text) => {
                if !text.is_empty() {
                    used += text.len() + 1;
                    texts.push(AttachmentText { name, text });
                }
            }
            Err(ExtractError::Busy) => return (AttachmentFields { names, texts: None }, Outcome::Waiting),
            Err(ExtractError::OutOfTime) => return (AttachmentFields { names, texts: None }, Outcome::Deferred),
            Err(e @ ExtractError::Unreadable(_)) => {
                tracing::debug!(attachment = %name, error = %e, "Attachment skipped");
            }
            Err(e) => {
                tracing::info!(attachment = %name, error = %e, "Attachment text extraction failed; will retry");
                retry = true;
            }
        }
    }
    let count = texts.len() as u32;
    let outcome = if retry { Outcome::Retry { count } } else { Outcome::Done { count } };
    (AttachmentFields { names, texts: Some(texts) }, outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::extract::tests::{Fake, FakeReader, builtin, fake_ocr, sh_builtin};
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn heic_attachments_are_found_in_the_cached_lists() {
        let ocr = fake_ocr();
        let heic = r#"[{"filename":"IMG_0042.HEIC","content_type":"application/octet-stream","size":2000000},{"filename":"a.pdf","content_type":"application/pdf","size":10}]"#;
        let heif = r#"[{"filename":"photo","content_type":"image/heif","size":2000000}]"#;
        assert_eq!(has_heic(&ocr, heic), cfg!(feature = "heic"));
        assert_eq!(has_heic(&ocr, heif), cfg!(feature = "heic"));
        assert!(!has_heic(&ocr, r#"[{"filename":"a.jpg","content_type":"image/jpeg","size":2000000}]"#));
        assert!(!has_heic(&ocr, r#"[{"filename":"big.heic","content_type":"image/heic","size":999000000}]"#), "over OCR_MAX_BYTES");
        assert!(!has_heic(&ocr, "not json"));
    }

    #[tokio::test]
    async fn the_built_in_ocr_reads_images_and_scans() {
        // Rave's PDF reader is a worker that echoes, the OCR another.
        let both = Extractor::new(Some(Arc::new(sh_builtin("printf 'layer: '; cat", 5))), Some(fake_ocr()));
        let attachments = vec![
            att("scan.jpg", "image/jpeg", b"photo"),
            att("Fax.TIF", "application/octet-stream", b"fax"),
            att("offert.pdf", "application/pdf", b"pdf"),
            att("anim.gif", "image/gif", b"gif"),
        ];
        let (fields, outcome) = extract(&both, &attachments, later(), None).await;
        assert_eq!(outcome, Outcome::Done { count: 3 });
        let texts: Vec<_> = fields.texts.unwrap().into_iter().map(|t| t.text).collect();
        assert_eq!(texts, ["ocr: photo", "ocr: fax", "layer: pdf\n\nocr: pdf"]);
    }

    #[test]
    fn the_mail_text_for_the_ocr() {
        assert_eq!(ocr_context(Some(" Faktura "), "Hej!"), "Faktura\nHej!");
        assert_eq!(ocr_context(Some(""), "Hej!"), "Hej!");
        let long = "å".repeat(10_000);
        assert_eq!(ocr_context(None, &long).len(), 8 * 1024, "cut on a character");
        assert_eq!(ocr_context_of("Kvitto", None, Some("<p>Hej <b>Alice</b></p><p>Här är kvittot.</p>")), "Kvitto\nHej Alice\nHär är kvittot.");
        assert_eq!(ocr_context_of("Kvitto", Some("Hej"), Some("<p>other</p>")), "Kvitto\nHej");
        let html = format!("<p>{}</p>", "x".repeat(200_000));
        assert!(ocr_context_of("", None, Some(&html)).len() <= 64 * 1024);
    }

    pub(crate) fn att(name: &str, ct: &str, data: &[u8]) -> ImapAttachment {
        ImapAttachment { filename: Some(name.to_string()), content_type: ct.to_string(), size: data.len(), data: data.to_vec(), content_id: None }
    }

    #[tokio::test]
    async fn with_ocr_large_images_are_read_and_small_ones_skipped() {
        let r = FakeReader::new(Fake::Echo, 1000);
        let attachments = vec![
            att("scan.jpg", "image/jpeg", &[b'k'; 1500]),
            att("logo.png", "image/png", &[b'l'; 999]),
            att("Skanning.TIF", "application/octet-stream", &[b't'; 1000]),
            att("anim.gif", "image/gif", &[b'g'; 5000]),
        ];
        let (fields, outcome) = extract(&r.x, &attachments, later(), None).await;
        assert_eq!(outcome, Outcome::Done { count: 2 });
        assert_eq!(r.hits(), 2, "the small logo and the GIF are not read");
        let names: Vec<_> = fields.texts.unwrap().into_iter().map(|t| t.name).collect();
        assert_eq!(names, ["scan.jpg", "Skanning.TIF"]);
        // Without OCR no image is read, however large.
        let plain = Extractor::new(Some(builtin()), None);
        assert!(!wanted(&plain, "image/jpeg", Some("scan.jpg"), 1_000_000));
        assert!(wanted(&r.x, "image/jpeg", Some("scan.jpg"), 1000));
    }

    #[test]
    fn which_messages_are_worth_reading_again() {
        let plain = Extractor::new(Some(builtin()), None);
        let ocr = FakeReader::new(Fake::Echo, 1000);
        let json = |items: &[(&str, &str, u64)]| {
            serde_json::to_string(&items.iter().map(|(n, ct, size)| serde_json::json!({"id": "0", "filename": n, "content_type": ct, "size": size, "content_id": null})).collect::<Vec<_>>()).unwrap()
        };
        let doc_and_photo = json(&[("a.docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document", 500), ("photo.jpg", "image/jpeg", 50_000)]);
        // Without OCR the photo does not count: the document gave text, nothing to gain.
        assert!(!worth_reading_again(&plain, false, 1, Some(&doc_and_photo)));
        // With OCR the photo was never read.
        let pdf_and_photo = json(&[("a.pdf", "application/pdf", 500), ("photo.jpg", "image/jpeg", 50_000)]);
        assert!(worth_reading_again(&ocr.x, false, 1, Some(&pdf_and_photo)));
        assert!(!worth_reading_again(&ocr.x, false, 2, Some(&pdf_and_photo)), "both gave text");
        // A document that gave nothing (an xlsb before 0.20).
        let xlsb = json(&[("old.xlsb", "application/octet-stream", 500)]);
        assert!(worth_reading_again(&plain, false, 0, Some(&xlsb)));
        assert!(!worth_reading_again(&plain, false, 1, Some(&xlsb)));
        // A logo below the floor and a zip do not count.
        let small = json(&[("logo.png", "image/png", 999), ("a.zip", "application/zip", 5000)]);
        assert!(!worth_reading_again(&ocr.x, false, 0, Some(&small)));
        // Given up on, or no list: read again.
        assert!(worth_reading_again(&plain, true, 1, Some(&xlsb)));
        assert!(worth_reading_again(&plain, false, 1, None));
        assert!(worth_reading_again(&plain, false, 1, Some("not json")));
    }

    #[test]
    fn merged_texts_keep_the_old_and_add_the_new() {
        let text = |n: &str, t: &str| AttachmentText { name: n.into(), text: t.into() };
        let kept = vec![text("a.pdf", "invoice")];
        assert_eq!(names_with_text(&kept).into_iter().collect::<Vec<_>>(), ["a.pdf"]);
        let merged = merge_texts(kept.clone(), vec![text("scan.jpg", "receipt"), text("a.pdf", "invoice")]);
        assert_eq!(merged, [text("a.pdf", "invoice"), text("scan.jpg", "receipt")]);
        let huge = "x".repeat(MAX_TEXT_PER_MESSAGE);
        assert_eq!(merge_texts(kept, vec![text("big.pdf", &huge)]).len(), 1, "within the cap");
    }

    fn later() -> Instant {
        Instant::now() + Duration::from_secs(10)
    }

    #[tokio::test]
    async fn only_allowed_types_and_sizes_are_read() {
        let x = Extractor::new(Some(Arc::new(crate::search::builtin::Builtin::new(100, Duration::from_secs(5)))), None);
        let docx = crate::search::builtin::tests::docx_with("<w:p><w:r><w:t>garden budget</w:t></w:r></w:p>");
        let attachments = vec![
            att("plan.docx", "application/octet-stream", &docx[..]),
            att("photo.jpg", "image/jpeg", b"jpeg"),
            att("notes.txt", "text/plain", b"notes words"),
            att("big.txt", "text/plain", &[b'a'; 200]),
            ImapAttachment { filename: Some("logo.png".into()), content_type: "image/png".into(), size: 3, data: b"png".to_vec(), content_id: Some("logo".into()) },
        ];
        let (fields, outcome) = extract(&x, &attachments, later(), None).await;
        assert_eq!(fields.names, ["plan.docx", "photo.jpg", "notes.txt", "big.txt"], "embedded images are not listed");
        let texts = fields.texts.unwrap();
        // The docx is over 100 bytes too.
        assert_eq!(outcome, Outcome::Done { count: 1 });
        assert_eq!((texts[0].name.as_str(), texts[0].text.as_str()), ("notes.txt", "notes words"));
        // With room for the docx, its text is read.
        let roomy = Extractor::new(Some(builtin()), None);
        let (fields, _) = extract(&roomy, &attachments[..1], later(), None).await;
        assert_eq!(fields.texts.unwrap()[0].text, "garden budget");
    }

    #[tokio::test]
    async fn failures_decide_retry_or_deferral() {
        let attachments = vec![att("a.pdf", "application/pdf", b"x")];
        let unreadable = FakeReader::new(Fake::Unreadable, 1);
        assert_eq!(extract(&unreadable.x, &attachments, later(), None).await.1, Outcome::Done { count: 0 });
        let failing = FakeReader::new(Fake::Fail, 1);
        assert_eq!(extract(&failing.x, &attachments, later(), None).await.1, Outcome::Retry { count: 0 });
        // Rave's reader over its own timeout: worth another try.
        let slow = Extractor::new(Some(Arc::new(sh_builtin("sleep 5", 1))), None);
        assert_eq!(extract(&slow, &attachments, later(), None).await.1, Outcome::Retry { count: 0 });
        // Past the deadline the attachment is left for later, not counted as a failure.
        let slow = Extractor::new(Some(Arc::new(sh_builtin("sleep 5", 20))), None);
        let deadline = Instant::now() + Duration::from_millis(300);
        let (fields, outcome) = extract(&slow, &attachments, deadline, None).await;
        assert_eq!(outcome, Outcome::Deferred);
        assert!(fields.texts.is_none(), "existing text is kept");
        assert_eq!(fields.names, ["a.pdf"], "names are indexed anyway");
    }

    #[tokio::test]
    async fn queued_behind_other_files_for_the_ocr_is_waiting() {
        let config: crate::config::AppConfig = figment::Figment::new().merge(("ocr_min_image_bytes", 1)).merge(("ocr_concurrency", 1)).extract().unwrap();
        // The busy job outlasts the wait by far, and the wait starts when the
        // second file comes (a deadline set before the sleep had passed
        // already when a loaded machine woke the test late: Deferred).
        let ocr = std::sync::Arc::new(crate::ocr::Ocr::new("/bin/sh".into(), vec!["-c".into(), "sleep 2; echo ok".into(), "sh".into()], "/x".into(), "eng".into(), &config));
        let x = Extractor::new(None, Some(ocr.clone()));
        let attachments = vec![att("scan.jpg", "image/jpeg", b"photo")];
        let (busy, (fields, outcome)) = tokio::join!(ocr.extract(b"", "image/png", 10), async {
            // The first poll of the busy job took the only slot already.
            tokio::time::sleep(Duration::from_millis(50)).await;
            extract(&x, &attachments, Instant::now() + Duration::from_millis(300), None).await
        });
        assert_eq!(busy.unwrap(), "ok");
        assert_eq!(outcome, Outcome::Waiting, "never tried: no failed attempt");
        assert!(fields.texts.is_none());
    }
}
