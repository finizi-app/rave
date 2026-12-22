//! Attachment types and text: the type a file is read as
//! (`effective_type`), and the cap and layout every reader's text gets
//! (`truncate_text`).

/// `text` cut to at most `limit` bytes, at a character boundary, with runs
/// of blank lines and spaces (the readers' layout) squeezed.
pub fn truncate_text(text: &str, limit: usize) -> String {
    let mut out = String::with_capacity(text.len().min(limit));
    let mut blank = false;
    for line in text.lines() {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            blank = true;
            continue;
        }
        let sep = if out.is_empty() { "" } else if blank { "\n\n" } else { "\n" };
        blank = false;
        if out.len() + sep.len() + line.len() > limit {
            let room = limit.saturating_sub(out.len() + sep.len());
            let mut cut = room.min(line.len());
            while cut > 0 && !line.is_char_boundary(cut) {
                cut -= 1;
            }
            if cut > 0 {
                out.push_str(sep);
                out.push_str(&line[..cut]);
            }
            break;
        }
        out.push_str(sep);
        out.push_str(&line);
    }
    out
}

/// The type to treat an attachment as: its declared type, or for the
/// `application/octet-stream` many mail programs send, the type its file name
/// suggests.
pub fn effective_type(content_type: &str, filename: Option<&str>) -> String {
    let ct = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if !ct.is_empty() && ct != "application/octet-stream" && ct != "application/x-download" && ct != "application/force-download" {
        return ct;
    }
    let ext = filename
        .and_then(|n| n.rsplit_once('.'))
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let guessed = match ext.as_str() {
        "pdf" => "application/pdf",
        "doc" => "application/msword",
        "xls" => "application/vnd.ms-excel",
        "ppt" => "application/vnd.ms-powerpoint",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "odp" => "application/vnd.oasis.opendocument.presentation",
        "odg" => "application/vnd.oasis.opendocument.graphics",
        "docm" => "application/vnd.ms-word.document.macroenabled.12",
        "dotx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.template",
        "xlsm" => "application/vnd.ms-excel.sheet.macroenabled.12",
        "xltx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.template",
        "xlsb" => "application/vnd.ms-excel.sheet.binary.macroenabled.12",
        "pptm" => "application/vnd.ms-powerpoint.presentation.macroenabled.12",
        "ppsx" => "application/vnd.openxmlformats-officedocument.presentationml.slideshow",
        "potx" => "application/vnd.openxmlformats-officedocument.presentationml.template",
        "tsv" => "text/tab-separated-values",
        "ics" => "text/calendar",
        "vcf" => "text/vcard",
        "rtf" => "application/rtf",
        "txt" => "text/plain",
        "csv" => "text/csv",
        "htm" | "html" => "text/html",
        "eml" => "message/rfc822",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "tif" | "tiff" => "image/tiff",
        "heic" => "image/heic",
        "heif" | "hif" => "image/heif",
        "jp2" | "jpf" | "jpx" => "image/jp2",
        "j2k" | "j2c" | "jpc" => "image/j2c",
        _ => return if ct.is_empty() { "application/octet-stream".to_string() } else { ct },
    };
    guessed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_types() {
        assert_eq!(effective_type("application/octet-stream", Some("Offert.PDF")), "application/pdf");
        assert_eq!(effective_type("", Some("a.docx")), "application/vnd.openxmlformats-officedocument.wordprocessingml.document");
        assert_eq!(effective_type("application/octet-stream", Some("a.zip")), "application/octet-stream");
        assert_eq!(effective_type("Application/PDF; name=x", None), "application/pdf");
        assert_eq!(effective_type("application/octet-stream", Some("Skanning.JPG")), "image/jpeg");
        assert_eq!(effective_type("", Some("scan.tif")), "image/tiff");
        assert_eq!(effective_type("application/octet-stream", Some("Plan.XLSM")), "application/vnd.ms-excel.sheet.macroenabled.12");
        assert_eq!(effective_type("application/octet-stream", Some("invite.ics")), "text/calendar");
        assert_eq!(effective_type("application/octet-stream", Some("IMG_0042.HEIC")), "image/heic");
        assert_eq!(effective_type("", Some("photo.heif")), "image/heif");
        assert_eq!(effective_type("application/octet-stream", Some("scan.JP2")), "image/jp2");
        assert_eq!(effective_type("", Some("tile.j2k")), "image/j2c");
        // A declared type wins over the name.
        assert_eq!(effective_type("image/png", Some("x.pdf")), "image/png");
    }

    #[test]
    fn truncation_keeps_characters_whole() {
        assert_eq!(truncate_text("åäö", 3), "å");
        assert_eq!(truncate_text("a\n\n\n  b   c\n", 100), "a\n\nb c");
    }
}
