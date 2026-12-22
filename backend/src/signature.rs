//! Signature HTML made safe to store (identities' `signature_html`).
//!
//! The same rules as the web app's `sanitizeSignatureHtml`
//! (`frontend/src/lib/sanitize.ts`), so a signature pasted as HTML keeps its
//! layout (simple tables, inline styles for fonts, colours, borders,
//! spacing and sizes, images by URL, inline data or cid:) and nothing unsafe
//! is stored: no scripts, event handlers, forms, frames, `<style>` sheets,
//! classes, `javascript:` links or CSS that could move or cover the page
//! (`position`, `url()`, `expression()`).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

/// CSS properties a signature's inline styles may set (`SIGNATURE_CSS` in the web app).
const CSS: &[&str] = &[
    "font", "font-family", "font-size", "font-style", "font-variant", "font-weight",
    "line-height", "letter-spacing", "color", "background-color",
    "text-align", "text-decoration", "text-transform", "vertical-align", "white-space",
    "border", "border-top", "border-right", "border-bottom", "border-left",
    "border-color", "border-style", "border-width", "border-radius", "border-collapse", "border-spacing",
    "border-top-color", "border-right-color", "border-bottom-color", "border-left-color",
    "border-top-style", "border-right-style", "border-bottom-style", "border-left-style",
    "border-top-width", "border-right-width", "border-bottom-width", "border-left-width",
    "margin", "margin-top", "margin-right", "margin-bottom", "margin-left",
    "padding", "padding-top", "padding-right", "padding-bottom", "padding-left",
    "width", "min-width", "max-width", "height", "min-height", "max-height",
];

/// CSS functions a value may use; any other drops the declaration.
const CSS_FUNCTIONS: &[&str] = &["rgb", "rgba", "hsl", "hsla", "calc"];

const TAGS: &[&str] = &[
    "a", "b", "strong", "i", "em", "u", "s", "strike", "del", "small", "big", "sup", "sub", "code", "pre",
    "p", "br", "hr", "div", "span", "font", "center", "blockquote", "h1", "h2", "h3", "h4", "h5", "h6",
    "ul", "ol", "li", "img",
    "table", "caption", "colgroup", "col", "thead", "tbody", "tfoot", "tr", "td", "th",
];

/// Attributes on any kept tag (layout and presentation only).
const ATTRS: &[&str] = &[
    "title", "width", "height", "style", "dir",
    "align", "valign", "bgcolor", "border", "cellpadding", "cellspacing", "colspan", "rowspan", "span",
    "color", "face", "size",
];

/// The function names a CSS value calls (`rgb(` → "rgb"), lowercased.
fn css_functions(value: &str) -> impl Iterator<Item = String> + '_ {
    value.match_indices('(').map(move |(i, _)| {
        let before = value[..i].trim_end();
        let start = before
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .map_or(0, |p| p + 1);
        before[start..].to_ascii_lowercase()
    })
}

/// A style attribute with only the declarations a signature may keep, "" when none is left.
pub fn clean_style(style: &str) -> String {
    let mut kept = Vec::new();
    for decl in style.split(';') {
        let Some((prop, value)) = decl.split_once(':') else { continue };
        let prop = prop.trim().to_ascii_lowercase();
        let value = value.trim();
        if value.is_empty() || !CSS.contains(&prop.as_str()) {
            continue;
        }
        if value.contains(['\\', '<', '>']) || value.contains("/*") {
            continue;
        }
        if css_functions(value).any(|f| !CSS_FUNCTIONS.contains(&f.as_str())) {
            continue;
        }
        kept.push(format!("{prop}: {value}"));
    }
    kept.join("; ")
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// Signature HTML made safe to store (see the module comment).
pub fn sanitize(html: &str) -> String {
    if html.trim().is_empty() {
        return String::new();
    }
    let mut tag_attrs: HashMap<&str, HashSet<&str>> = HashMap::new();
    tag_attrs.insert("a", HashSet::from(["href"]));
    tag_attrs.insert("img", HashSet::from(["src", "alt"]));
    ammonia::Builder::default()
        .tags(TAGS.iter().copied().collect())
        .generic_attributes(ATTRS.iter().copied().collect())
        .tag_attributes(tag_attrs)
        .url_schemes(HashSet::from(["http", "https", "mailto", "tel", "cid", "data"]))
        .url_relative(ammonia::UrlRelative::Deny)
        .link_rel(None)
        .attribute_filter(|element, attribute, value| match (element, attribute) {
            ("img", "src") => {
                let v = value.trim_start();
                (!starts_with_ci(v, "data:") || starts_with_ci(v, "data:image/")).then_some(Cow::Borrowed(value))
            }
            ("a", "href") => {
                let v = value.trim_start();
                (!starts_with_ci(v, "data:") && !starts_with_ci(v, "cid:")).then_some(Cow::Borrowed(value))
            }
            (_, "style") => {
                let clean = clean_style(value);
                (!clean.is_empty()).then_some(Cow::Owned(clean))
            }
            _ => Some(Cow::Borrowed(value)),
        })
        .clean(html)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_a_table_signature_with_its_styles_and_images() {
        let html = r#"<table cellpadding="0" cellspacing="0" style="border-collapse: collapse; font-family: Arial, sans-serif"><tbody><tr><td width="80" valign="top" style="padding-right: 12px; border-right: 2px solid #0a66c2"><img src="https://example.com/logo.png" alt="Example" width="64" height="64"></td><td style="color: rgb(51, 51, 51); font-size: 13px"><b>Alex Morgan</b><br><a href="https://example.com">example.com</a> · <a href="tel:+15550100">+1 555 0100</a></td></tr></tbody></table>"#;
        let out = sanitize(html);
        assert!(out.contains("<table"), "{out}");
        assert!(out.contains(r#"cellpadding="0""#), "{out}");
        assert!(out.contains("border-collapse: collapse"), "{out}");
        assert!(out.contains("border-right: 2px solid #0a66c2"), "{out}");
        assert!(out.contains("color: rgb(51, 51, 51)"), "{out}");
        assert!(out.contains(r#"src="https://example.com/logo.png""#), "{out}");
        assert!(out.contains(r#"href="tel:+15550100""#), "{out}");
        assert!(out.contains(r#"valign="top""#), "{out}");
        assert!(!out.contains("rel="), "{out}");
    }

    #[test]
    fn keeps_inline_and_cid_images() {
        let out = sanitize(r#"<img src="data:image/png;base64,iVBORw0KGgo="><img src="cid:logo@example.com">"#);
        assert!(out.contains("data:image/png;base64,iVBORw0KGgo="), "{out}");
        assert!(out.contains("cid:logo@example.com"), "{out}");
    }

    #[test]
    fn drops_scripts_handlers_forms_frames_and_bad_links() {
        let out = sanitize(
            r#"<p onclick="alert(1)" class="fixed inset-0">Hi</p><script>alert(2)</script><style>body{display:none}</style><form action="https://evil.example"><input name="pw"><button>Go</button></form><iframe src="https://evil.example"></iframe><a href="javascript:alert(3)">x</a><a href="data:text/html,hi">y</a><img src="data:text/html,hi"><img src="/api/inline/1">"#,
        );
        for bad in ["onclick", "class=", "<script", "alert(2)", "<style", "display:none", "<form", "<input", "<button", "<iframe", "javascript:", "data:text", "/api/inline"] {
            assert!(!out.contains(bad), "{bad} in {out}");
        }
        assert!(out.contains("<p>Hi</p>"), "{out}");
        assert!(out.contains("Go"), "{out}");
    }

    #[test]
    fn drops_unsafe_css() {
        assert_eq!(clean_style("position: fixed; top: 0; color: red"), "color: red");
        assert_eq!(clean_style("background: url(https://evil.example/x.png); width: 10px"), "width: 10px");
        assert_eq!(clean_style("width: expression(alert(1)); height: 5px"), "height: 5px");
        assert_eq!(clean_style("color: var(--x); font-size: calc(1em + 2px)"), "font-size: calc(1em + 2px)");
        assert_eq!(clean_style(r"color: \72 ed; margin: 0 /* x */"), "");
        assert_eq!(clean_style("z-index: 9999; display: none"), "");
        let out = sanitize(r#"<div style="position: absolute; color: red">x</div><span style="position: fixed">y</span>"#);
        assert_eq!(out, r#"<div style="color: red">x</div><span>y</span>"#);
    }

    #[test]
    fn empty_stays_empty() {
        assert_eq!(sanitize(""), "");
        assert_eq!(sanitize("  "), "");
    }
}
