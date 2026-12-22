//! Which of the OCR's languages a document is read in first. Tesseract leans
//! on the first language of its list: with `eng+swe` a Swedish receipt's
//! *blåbärssylt* comes out as *blabarssylt*, with `swe+eng` it is read
//! right. The languages read (`Ocr::langs`: `OCR_LANGS` or the derived list)
//! stay the same; only their order is chosen per document, from what the
//! document is about to be in:
//!
//! - a mail's attachment: the language of the mail's own text, when it is
//!   clear and one of the languages read;
//! - otherwise (a file in Files, a chat file, a mail with too little text):
//!   the configured order.
//!
//! Either way the language of what was read then has the last word: when
//! it is clearly another of the languages than the one read first, the file
//! is read once more with it first (`Ocr::extract_by`). A mail's text only
//! guesses at its attachments' language ("See the attachments." above a
//! Swedish receipt); the page itself, once read, says for sure.
//!
//! Detection is `whatlang` (offline trigram profiles), limited to the
//! languages read, so that it only ever picks among them.

use whatlang::{Detector, Lang};

/// Letters a mail's text needs before its language is even looked at (a
/// signature-only "/Anna" is not); short ones must still be clear enough
/// (`MIN_CONFIDENCE`), which "Hej, här kommer fakturan." is and "Se bifogad
/// faktura." is not.
pub const MIN_CONTEXT_LETTERS: usize = 15;

/// Letters an OCR result needs before its language may cost a second
/// reading: fewer, and the page is mostly numbers or noise.
pub const MIN_RESULT_LETTERS: usize = 40;

/// How sure the detection must be (whatlang's confidence, 0 to 1: the lead
/// of the first language over the second, against how much text there
/// is). Mail sentences come out at 1.0; wrong guesses on receipts read
/// without å, ä and ö at 0.1 or less.
pub const MIN_CONFIDENCE: f64 = 0.5;

/// At most this much text is looked at (the start of a long mail or page
/// says enough).
const MAX_BYTES: usize = 4096;

/// The `whatlang` language of a Tesseract code (`nor` → Norwegian Bokmål);
/// `None` for codes it does not know (`osd`, scripts, `deu_frak`).
pub fn whatlang_of(code: &str) -> Option<Lang> {
    match code {
        "nor" => Some(Lang::Nob),
        "chi_sim" | "chi_tra" => Some(Lang::Cmn),
        "fas" => Some(Lang::Pes),
        _ => Lang::from_code(code),
    }
}

/// Whether the Tesseract code `code` is the language `lang`.
fn is(code: &str, lang: Lang) -> bool {
    whatlang_of(code) == Some(lang)
}

/// The text worth detecting: quoted lines (`> ...`) and links left out, at
/// most `MAX_BYTES`.
fn sample(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines().map(str::trim).filter(|l| !l.starts_with('>')) {
        for word in line.split_whitespace() {
            let w = word.to_ascii_lowercase();
            if w.starts_with("http://") || w.starts_with("https://") || w.starts_with("www.") || w.contains('@') {
                continue;
            }
            if out.len() + word.len() + 1 > MAX_BYTES {
                return out;
            }
            out.push_str(word);
            out.push(' ');
        }
        out.push('\n');
    }
    out
}

/// The language of `text` among `langs` (`eng+swe`), as the code written
/// there: when there are at least `min_letters` letters and the detection is
/// sure enough. With one language there is nothing to choose.
pub fn detect<'a>(text: &str, langs: &'a str, min_letters: usize) -> Option<&'a str> {
    let codes: Vec<&str> = langs.split('+').filter(|c| !c.is_empty()).collect();
    let known: Vec<Lang> = codes.iter().filter_map(|c| whatlang_of(c)).collect();
    if known.len() < 2 {
        return None;
    }
    let text = sample(text);
    if text.chars().filter(|c| c.is_alphabetic()).count() < min_letters {
        return None;
    }
    let info = Detector::with_allowlist(known).detect(&text)?;
    if info.confidence() < MIN_CONFIDENCE {
        return None;
    }
    codes.into_iter().find(|c| is(c, info.lang()))
}

/// `langs` with `first` moved to the front (`eng+swe`, `swe` → `swe+eng`).
pub fn with_first(langs: &str, first: &str) -> String {
    std::iter::once(first).chain(langs.split('+').filter(|l| *l != first && !l.is_empty())).collect::<Vec<_>>().join("+")
}

/// The order to read a document in first: the language of `context` (the
/// mail's text) first when it is clear, else `langs` as configured. What
/// is read in it may still be read again (`second_reading`).
pub fn for_context(langs: &str, context: Option<&str>) -> String {
    match context.and_then(|c| detect(c, langs, MIN_CONTEXT_LETTERS)) {
        Some(first) => with_first(langs, first),
        None => langs.to_string(),
    }
}

/// After a reading in `read_with`: the order for a second reading, when
/// the text is clearly in another of the languages than the first.
pub fn second_reading(read_with: &str, text: &str) -> Option<String> {
    let first = read_with.split('+').next()?;
    let found = detect(text, read_with, MIN_RESULT_LETTERS)?;
    (found != first).then(|| with_first(read_with, found))
}

/// Letters in a text, to compare two readings of the same page.
pub fn letters(text: &str) -> usize {
    text.chars().filter(|c| c.is_alphabetic()).count()
}

/// Of a first reading and a second one with the detected language first:
/// the second, unless it lost much of the text (a page that only the first
/// order reads well), when the first is kept.
pub fn better(first: String, second: String) -> String {
    if letters(&second) * 10 >= letters(&first) * 7 { second } else { first }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SWEDISH_MAIL: &str = "Hej!\n\nHär kommer kvittot från i lördags, och fakturan för maten. Hör av dig om något saknas.\n\nMvh\nAnna";
    const ENGLISH_MAIL: &str = "Hi,\n\nPlease find the signed contract attached. Let me know if anything is missing.\n\nBest regards\nAnna";

    #[test]
    fn tesseract_codes_map_to_whatlang() {
        assert_eq!(whatlang_of("swe"), Some(Lang::Swe));
        assert_eq!(whatlang_of("eng"), Some(Lang::Eng));
        assert_eq!(whatlang_of("nor"), Some(Lang::Nob));
        assert_eq!(whatlang_of("chi_sim"), Some(Lang::Cmn));
        assert_eq!(whatlang_of("fas"), Some(Lang::Pes));
        // Every language the image ships is known.
        for code in ["eng", "swe", "dan", "deu", "spa", "fin", "fra", "ita", "nor", "nld", "por", "rus"] {
            assert!(whatlang_of(code).is_some(), "{code}");
        }
        assert_eq!(whatlang_of("osd"), None);
        assert_eq!(whatlang_of("deu_frak"), None);
    }

    #[test]
    fn the_mails_language_comes_first() {
        assert_eq!(for_context("eng+swe", Some(SWEDISH_MAIL)), "swe+eng");
        assert_eq!(for_context("eng+swe", Some(ENGLISH_MAIL)), "eng+swe");
        assert_eq!(for_context("swe+eng", Some(ENGLISH_MAIL)), "eng+swe");
        assert_eq!(for_context("eng+deu+swe", Some(SWEDISH_MAIL)), "swe+eng+deu", "the rest keep their order");
        assert_eq!(for_context("eng+swe", Some("Hej, här kommer fakturan för december.")), "swe+eng", "a short mail is enough");
        assert_eq!(
            for_context("eng+deu", Some("Anbei die Rechnung für den letzten Monat. Viele Grüße")),
            "deu+eng"
        );
    }

    #[test]
    fn unclear_mail_keeps_the_configured_order() {
        assert_eq!(for_context("eng+swe", None), "eng+swe");
        assert_eq!(for_context("eng+swe", Some("")), "eng+swe");
        assert_eq!(for_context("eng+swe", Some("/Anna")), "eng+swe", "too short");
        assert_eq!(for_context("eng+swe", Some("Se bifogad faktura.")), "eng+swe", "too short to be sure");
        assert_eq!(for_context("eng+swe", Some("12345 67890 2026-12-19 14:00")), "eng+swe", "no words");
        assert_eq!(for_context("swe", Some(ENGLISH_MAIL)), "swe", "one language: nothing to choose");
        // A link or a quoted earlier mail does not decide.
        assert_eq!(
            for_context("eng+swe", Some("https://example.com/the-invoice-for-this-month-is-attached\n> Please find the invoice attached, thank you")),
            "eng+swe"
        );
    }

    #[test]
    fn a_reading_in_another_language_is_read_again() {
        // Swedish read with English first: å, ä and ö lost, still Swedish.
        let read = "Kallelse till arsmote\nForeningen haller arsmote pa lordag i forsamlingshemmet.\nStyrelsen foreslar att arsavgiften hojs fran 150 kr till 175 kr.\nKaffe och smorgas serveras efter motet. Valkommen!";
        assert_eq!(second_reading("eng+swe", read).as_deref(), Some("swe+eng"));
        assert_eq!(second_reading("swe+eng", read), None, "already first");
        let english = "Invoice 2041\nThank you for your order. Payment is due within thirty days of the invoice date.";
        assert_eq!(second_reading("swe+eng", english).as_deref(), Some("eng+swe"));
        assert_eq!(second_reading("eng+swe", english), None);
        assert_eq!(second_reading("eng+swe", "Summa 214,40 kr\n39,90 120,00 54,50"), None, "too little text");
        assert_eq!(second_reading("eng", read), None);
        // The stack test's receipt photo, read with English first because
        // its mail said "See the attachments." (#161): Swedish enough.
        let receipt = "Faktura blabarssylt 456\nExempelgatan 1\n\nAtt betala 120,00 kr\n";
        assert_eq!(second_reading("eng+swe", receipt).as_deref(), Some("swe+eng"));
    }

    #[test]
    fn the_second_reading_wins_unless_it_lost_text() {
        assert_eq!(better("arsmote pa lordag".into(), "årsmöte på lördag".into()), "årsmöte på lördag");
        assert_eq!(better("a long page of text here".into(), "a page".into()), "a long page of text here");
    }

    #[test]
    fn with_first_moves_one_language() {
        assert_eq!(with_first("eng+swe+deu", "deu"), "deu+eng+swe");
        assert_eq!(with_first("eng+swe", "eng"), "eng+swe");
    }
}
