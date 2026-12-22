//! Readers from craft-libs (github.com/storytold/craft-libs, MIT OR
//! Apache-2.0, pinned by `rev` in Cargo.toml) for what Rave's own readers do
//! not take:
//! - `.xlsb` (craft-xlsx: the binary workbook, rows streamed): sheet names
//!   and cell values. craft-xlsx does not read the binary comments or
//!   header/footer records, so those are not searched;
//! - Word documents Rave's doc reader gives up on, Word 6/95 among them
//!   (craft-doc-binary: Western code pages; East Asian Word 6/95 and Word 2.0
//!   are refused), and PowerPoint files Rave's ppt reader gives up on or
//!   finds no text in (craft-ppt-binary).
//!
//! Limits: the size limit and the panic guard are the caller's, as for every
//! built-in reader. The xlsb reader runs in the server: it gets Rave's zip
//! limits and checks the deadline and the output cap per row. The doc and
//! ppt readers build the whole document model first and cannot be stopped:
//! they run only in the worker process (`super::worker_text`), which is
//! killed at its deadline and memory limit.

use super::{Fail, Out};

/// Stops a streamed read: the deadline passed or the output is full.
const STOP: &str = "rave: stop";

fn limits() -> craft_xlsx::Limits {
    // Rave's zip limits (zipxml.rs): 10,000 entries, 64 MB a part, 256 MB
    // in all; craft's defaults (200,000 / 512 MB / 1 GB) suit an editor.
    craft_xlsx::Limits { package: craft_opc::Limits::new(10_000, 64 << 20, 256 << 20), binary_text: 64 << 20, binary_formula_text: 0, ..Default::default() }
}

fn xlsx_err(e: craft_xlsx::Error) -> Fail {
    Fail::bad(format!("xlsb: {e}"))
}

/// An Excel binary workbook (.xlsb): sheet names, then each row's values.
pub fn xlsb(data: &[u8], out: &mut Out) -> Result<(), Fail> {
    if !craft_xlsx::is_xlsb(data) {
        return Err(Fail::bad("not a binary workbook"));
    }
    let mut package = craft_xlsx::Package::open(data, &limits()).map_err(xlsx_err)?;
    let workbook = package.workbook().map_err(xlsx_err)?;
    let strings = package.shared_strings().map_err(xlsx_err)?;
    let mut late = false;
    let mut damaged = None;
    let mut cells = false;
    for entry in &workbook.sheets {
        out.check()?;
        if out.full() {
            break;
        }
        out.blank_line();
        out.push(&entry.name);
        out.newline();
        let result = package.sheet(entry, |row| {
            if out.check().is_err() {
                late = true;
                return Err(craft_xlsx::Error::Invalid(STOP.into()));
            }
            if out.full() {
                return Err(craft_xlsx::Error::Invalid(STOP.into()));
            }
            let mut first = true;
            for cell in &row.cells {
                let text = value_text(&cell.value.resolve(&strings, workbook.date_1904));
                if text.is_empty() {
                    continue;
                }
                if !first {
                    out.ch('\t');
                }
                first = false;
                cells = true;
                out.push(&text);
            }
            out.newline();
            Ok(())
        });
        match result {
            Ok(_) => {}
            Err(craft_xlsx::Error::Invalid(m)) if m == STOP => {
                if late {
                    return Err(Fail::Timeout);
                }
                break;
            }
            // A damaged sheet: the others may still read.
            Err(e) => {
                damaged.get_or_insert(e);
            }
        }
    }
    match damaged {
        Some(e) if !cells => Err(xlsx_err(e)),
        _ => Ok(()),
    }
}

fn value_text(v: &craft_xlsx::Value) -> String {
    match v {
        craft_xlsx::Value::Empty | craft_xlsx::Value::Error(_) => String::new(),
        craft_xlsx::Value::Number(n) => super::ole::number(*n),
        craft_xlsx::Value::Text(t) => t.to_string(),
        craft_xlsx::Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.into(),
    }
}

/// A Word document through craft-doc-binary (Word 6/95 and 97-2003): the
/// body, then headers, footers and notes.
pub fn doc(data: &[u8], out: &mut Out) -> Result<(), Fail> {
    let doc = match craft_doc_binary::read(data) {
        Ok(d) => d,
        Err(craft_doc_binary::DocbinError::PasswordRequired) => return Err(Fail::bad("encrypted")),
        Err(e) => return Err(Fail::bad(format!("doc: {e}"))),
    };
    out.check()?;
    out.push(&doc.plain_text(craft_wordmodel::StoryRef::Body));
    for id in doc.parts.keys() {
        if out.full() {
            break;
        }
        out.blank_line();
        out.push(&doc.plain_text(craft_wordmodel::StoryRef::Part(*id)));
    }
    Ok(())
}

/// PowerPoint 97-2003 (and 95) through craft-ppt-binary: each slide's shapes'
/// text, then its notes.
pub fn ppt(data: &[u8], out: &mut Out) -> Result<(), Fail> {
    let deck = craft_ppt_binary::import(data, &craft_pptx::Plain).map_err(|e| Fail::bad(format!("ppt: {e}")))?;
    for slide in &deck.slides {
        out.check()?;
        if out.full() {
            break;
        }
        out.blank_line();
        shapes(&slide.shapes, out, 0);
        let notes = slide.notes_text();
        if !notes.trim().is_empty() {
            out.newline();
            out.push(&notes);
        }
    }
    Ok(())
}

fn shapes(list: &[craft_pptx::Shape], out: &mut Out, depth: usize) {
    if depth > 32 {
        return;
    }
    for s in list {
        if let Some(t) = &s.text {
            let t = t.text().replace('\u{b}', " ");
            if !t.trim().is_empty() {
                out.push(&t);
                out.newline();
            }
        }
        shapes(s.children(), out, depth + 1);
    }
}
