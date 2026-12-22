import DOMPurify from "dompurify";

/** Escape text for use inside HTML. */
export function escapeHtml(text: string): string {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

/**
 * Mail HTML (or anything else from outside) made safe to put into the app's own
 * document: no scripts, event handlers, javascript: URLs, forms or frames, no
 * <style>/<link>, whose rules would restyle the whole app, and no id/class that
 * would pick up the app's own styles. Inline style attributes stay, limited to
 * QUOTED_CSS (no positioning, overlays or url() references). HTML only: SVG
 * and MathML go, as their elements can load other URLs than `src`. Use only
 * where a sandboxed iframe (EmailRenderer) is not an option.
 */
export function sanitizeHtml(html: string): string {
  return getSanitizePurifier().sanitize(html, {
    USE_PROFILES: { html: true },
    FORBID_TAGS: ["style", "link", "form", "input", "button", "textarea", "select", "iframe", "object", "embed", "base", "meta", "video", "audio", "source", "track"],
    FORBID_ATTR: ["srcset", "id", "class", "name", "background", "poster", "autoplay"],
    ALLOW_DATA_ATTR: false,
  });
}

/**
 * CSS properties a signature's inline styles may set: fonts, colours, borders,
 * spacing, sizes and alignment. Not `position`, `background` (a url()) or
 * anything else that could move or cover the page around it. Kept in step
 * with the server's list (backend `signature.rs`).
 */
export const SIGNATURE_CSS = new Set([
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
]);

/** CSS functions a value may use (colours and sizes); any other (url(), expression(), var()) drops the declaration. */
const CSS_FUNCTIONS = new Set(["rgb", "rgba", "hsl", "hsla", "calc"]);

/** Inline styles a quoted reply kept in the app's own document may use: mail formatting, never positioning or overlays. */
const QUOTED_CSS = new Set([
  ...SIGNATURE_CSS,
  "background", "direction", "display", "opacity", "overflow", "overflow-wrap",
  "table-layout", "text-indent", "text-overflow", "word-break", "word-wrap", "box-sizing",
]);

function filterStyle(style: string, allowed: Set<string>): string {
  const kept: string[] = [];
  for (const decl of style.split(";")) {
    const colon = decl.indexOf(":");
    if (colon < 0) continue;
    const prop = decl.slice(0, colon).trim().toLowerCase();
    const value = decl.slice(colon + 1).trim();
    if (!allowed.has(prop) || !value) continue;
    if (/[\\<>]|\/\*/.test(value)) continue;
    const fns = Array.from(value.matchAll(/([a-z-]*)\s*\(/gi), (m) => m[1].toLowerCase());
    if (fns.some((f) => !CSS_FUNCTIONS.has(f))) continue;
    kept.push(`${prop}: ${value}`);
  }
  return kept.join("; ");
}

/**
 * A style attribute with only the declarations a signature may keep
 * (SIGNATURE_CSS, plain values), "" when none is left. No escapes,
 * comments, angle brackets or functions other than colours and calc().
 */
export function signatureStyle(style: string): string {
  return filterStyle(style, SIGNATURE_CSS);
}

let sanitizePurifier: ReturnType<typeof DOMPurify> | null = null;

/** Its own DOMPurify instance: the quoted-reply style allowlist never touches other HTML. */
/** A quoted reply may show inline `cid:`/`data:` images and same-origin URLs, never remote ones. */
function quoteSrcAllowed(src: string): boolean {
  const value = src.trim();
  if (!value) return false;
  if (/^(?:cid:|data:)/i.test(value)) return true;
  try {
    const url = new URL(value, window.location.origin);
    return (url.protocol === "http:" || url.protocol === "https:") && url.origin === window.location.origin;
  } catch {
    return false;
  }
}

function getSanitizePurifier(): ReturnType<typeof DOMPurify> {
  if (sanitizePurifier) return sanitizePurifier;
  const p = DOMPurify(window);
  p.addHook("uponSanitizeAttribute", (_node, data) => {
    if (data.attrName !== "style") return;
    data.attrValue = filterStyle(data.attrValue, QUOTED_CSS);
    if (!data.attrValue) data.keepAttr = false;
  });
  p.addHook("afterSanitizeAttributes", (node) => {
    const el = node as Element;
    if (!el.hasAttribute?.("src")) return;
    const src = el.getAttribute("src") ?? "";
    if (!quoteSrcAllowed(src)) el.removeAttribute("src");
  });
  sanitizePurifier = p;
  return p;
}

/** Tags a signature keeps: text formatting, links, images, lists and simple tables. */
const SIGNATURE_TAGS = [
  "a", "b", "strong", "i", "em", "u", "s", "strike", "del", "small", "big", "sup", "sub", "code", "pre",
  "p", "br", "hr", "div", "span", "font", "center", "blockquote", "h1", "h2", "h3", "h4", "h5", "h6",
  "ul", "ol", "li", "img",
  "table", "caption", "colgroup", "col", "thead", "tbody", "tfoot", "tr", "td", "th",
];

const SIGNATURE_ATTRS = [
  "href", "src", "alt", "title", "width", "height", "style", "dir",
  "align", "valign", "bgcolor", "border", "cellpadding", "cellspacing", "colspan", "rowspan", "span",
  "color", "face", "size",
];

/** Links to the web, mail and phone; images from the web, the message (cid:) or inline data. */
const SIGNATURE_LINK = /^(?:https?|mailto|tel):/i;
const SIGNATURE_IMAGE = /^(?:https?:|cid:|data:image\/)/i;

let signaturePurifier: Purifier | null = null;

/** Its own DOMPurify instance: the style and URL rules below never touch other HTML. */
function getSignaturePurifier(): Purifier {
  if (signaturePurifier) return signaturePurifier;
  const p = DOMPurify(window);
  p.addHook("uponSanitizeAttribute", (_node, data) => {
    if (data.attrName !== "style") return;
    data.attrValue = signatureStyle(data.attrValue);
    if (!data.attrValue) data.keepAttr = false;
  });
  p.addHook("afterSanitizeAttributes", (node) => {
    const el = node as Element;
    if (el.nodeName === "A") {
      const href = el.getAttribute("href");
      if (href && !SIGNATURE_LINK.test(href.trim())) el.removeAttribute("href");
    } else if (el.nodeName === "IMG") {
      const src = el.getAttribute("src");
      // An image with nothing to show (no source, or one not allowed) goes.
      if (!src || !SIGNATURE_IMAGE.test(src.trim())) el.remove();
    } else if (el.hasAttribute("src")) {
      el.removeAttribute("src");
    }
  });
  signaturePurifier = p;
  return p;
}

/**
 * A signature's HTML made safe to store, show and send (Settings, compose):
 * formatting, links (http(s), mailto, tel), images (http(s), cid:, data:image),
 * lists and simple tables with their layout attributes, and inline styles
 * limited to SIGNATURE_CSS. No scripts, event handlers, forms, frames,
 * <style> sheets or classes (which would pick up the app's own styles);
 * anything else becomes its text. The server cleans it the same way on save.
 */
export function sanitizeSignatureHtml(html: string): string {
  if (!html) return "";
  return getSignaturePurifier().sanitize(html, {
    ALLOWED_TAGS: SIGNATURE_TAGS,
    ALLOWED_ATTR: SIGNATURE_ATTRS,
    ALLOW_DATA_ATTR: false,
    ALLOW_ARIA_ATTR: false,
    KEEP_CONTENT: true,
  });
}

/** Tags the visual editor keeps as they are (the rest it reshapes or drops). */
const EDITOR_TAGS = new Set([
  "P", "BR", "DIV", "STRONG", "B", "EM", "I", "U", "S", "STRIKE", "DEL", "A", "IMG",
  "UL", "OL", "LI", "BLOCKQUOTE", "CODE", "PRE", "HR", "SPAN",
]);

/**
 * Whether a signature has layout the visual editor would lose on its first
 * edit (tables, inline styles, fonts, alignment), so it is kept and edited as
 * HTML instead. The editor's own output (sized images, links) does not count.
 */
export function signatureNeedsHtml(html: string): boolean {
  if (!html) return false;
  const doc = new DOMParser().parseFromString(html, "text/html");
  for (const el of Array.from(doc.body.querySelectorAll("*"))) {
    if (!EDITOR_TAGS.has(el.tagName)) return true;
    for (const attr of Array.from(el.attributes)) {
      const name = attr.name.toLowerCase();
      if (el.tagName === "A" && ["href", "target", "rel", "class"].includes(name)) continue;
      if (el.tagName === "IMG" && ["src", "alt", "title", "width"].includes(name)) continue;
      // The editor's own sized image: width, max-width and height only.
      if (el.tagName === "IMG" && name === "style" &&
        attr.value.split(";").every((d) => !d.trim() || /^\s*(?:(?:max-)?width|height)\s*:/i.test(d))) continue;
      return true;
    }
  }
  return false;
}

/** Tags kept in chat messages' HTML (the Matrix spec's recommended set, without images). */
const CHAT_TAGS = [
  "b", "strong", "i", "em", "u", "del", "s", "strike", "code", "pre", "blockquote", "p", "br", "hr",
  "ul", "ol", "li", "a", "h1", "h2", "h3", "h4", "h5", "h6", "span", "font", "sup", "sub",
  // Slack attachments' fields (GitLab, Jira cards) come as a table.
  "table", "thead", "tbody", "tr", "th", "td",
];

/** Links only to the web and mail. */
const CHAT_LINK = /^(?:https?|mailto):/i;

/** Link text that reads as an address: with a scheme, `www.`, or a domain (and maybe a path). */
const ADDRESS_TEXT = /^(?:[a-z][a-z0-9+.-]*:\/\/\S+|www\.\S+|[^\s@/]+\.[a-z]{2,}(?:[:/?#]\S*)?)$/i;

const bareHost = (h: string) => h.toLowerCase().replace(/^www\./, "");

/**
 * The host a link's text names when it reads as an address and that host is
 * not the one the link opens, else null: `<a href="https://evil.example">
 * https://bank.example</a>` names bank.example.
 */
export function misleadingHost(text: string, href: string): string | null {
  const t = text.trim();
  if (!ADDRESS_TEXT.test(t)) return null;
  let shown: string, real: string;
  try {
    shown = new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(t) ? t : `https://${t}`).hostname;
    real = new URL(href).hostname;
  } catch {
    return null;
  }
  if (!real || bareHost(shown) === bareHost(real)) return null;
  return real;
}

type Purifier = ReturnType<typeof DOMPurify>;
let chatPurifier: Purifier | null = null;

/**
 * Its own DOMPurify instance, so the hooks below never touch mail HTML:
 * the reply fallback (`<mx-reply>`) goes with its content, and every link
 * opens in a new tab without the opener or a referrer.
 */
function getChatPurifier(): Purifier {
  if (chatPurifier) return chatPurifier;
  const p = DOMPurify(window);
  p.addHook("uponSanitizeElement", (node, data) => {
    if (data.tagName === "mx-reply") node.parentNode?.removeChild(node);
  });
  p.addHook("afterSanitizeAttributes", (node) => {
    // Only a code block's language (`language-rust`, as Matrix sends it) keeps a class.
    if ((node as Element).hasAttribute?.("class")) {
      const lang = node.nodeName === "CODE" ? (node as Element).getAttribute("class")?.match(/(?:^|\s)(language-[\w+#-]{1,30})(?:\s|$)/) : null;
      if (lang) (node as Element).setAttribute("class", lang[1]);
      else (node as Element).removeAttribute("class");
    }
    if (node.nodeName !== "A") return;
    const el = node as Element;
    const href = el.getAttribute("href");
    if (href && !CHAT_LINK.test(href.trim())) el.removeAttribute("href");
    if (el.hasAttribute("href")) {
      el.setAttribute("target", "_blank");
      el.setAttribute("rel", "noopener noreferrer");
      // Text that reads as another address than the link's: the real host
      // after it (the app and the phone show no status bar to check).
      const real = misleadingHost(el.textContent ?? "", el.getAttribute("href") ?? "");
      if (real) {
        el.setAttribute("title", el.getAttribute("href") ?? "");
        el.appendChild(el.ownerDocument.createTextNode(` (${real})`));
      }
    }
  });
  chatPurifier = p;
  return p;
}

/**
 * A chat message's HTML (Matrix `formatted_body`) made safe to show: only
 * simple formatting (CHAT_TAGS), no attributes but a link's http(s)/mailto
 * href and a code block's `language-x` class (no style or colour on span/font), no images; anything else becomes
 * its text.
 */
export function sanitizeChatHtml(html: string): string {
  return getChatPurifier().sanitize(html, {
    ALLOWED_TAGS: CHAT_TAGS,
    ALLOWED_ATTR: ["href", "class"],
    ALLOWED_URI_REGEXP: CHAT_LINK,
    ALLOW_DATA_ATTR: false,
    ALLOW_ARIA_ATTR: false,
    KEEP_CONTENT: true,
  });
}
