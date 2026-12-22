import { formatFileSize as fmtSize } from "@/lib/i18n/format";
import { randomUUID } from "@/lib/uuid";

/** Count the total number of recipients across To, Cc, Bcc fields. */
export function countRecipients(...fields: string[]): number {
  return fields.reduce(
    (count, field) =>
      count +
      field
        .split(",")
        .map((s) => s.trim())
        .filter((s) => s.length > 0).length,
    0,
  );
}

/** Format bytes as human-readable file size, in the language shown. */
export function formatFileSize(bytes: number): string {
  return fmtSize(bytes);
}

/** Strip HTML tags to produce a plain-text fallback. */
/** Elements that end a line in text (the editor's paragraphs, list items, quotes). */
const BLOCKS = new Set(["P", "DIV", "LI", "H1", "H2", "H3", "H4", "H5", "H6", "BLOCKQUOTE", "PRE", "TR", "UL", "OL", "TABLE", "HR"]);

/**
 * The editor's HTML as plain text, for the text part of a message, drafts and
 * previews: one line per paragraph, <br> and list item ("- " before an item),
 * so "Hej" and "Du" on two lines do not become "HejDu". An empty paragraph is
 * an empty line; a table row is a line, its cells apart.
 */
export function stripHtml(html: string): string {
  const doc = new DOMParser().parseFromString(html, "text/html");
  let out = "";
  const walk = (node: Node) => {
    if (node.nodeType === Node.TEXT_NODE) {
      out += node.nodeValue ?? "";
      return;
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return;
    const el = node as Element;
    if (el.tagName === "BR") {
      // A paragraph's only <br> (an empty line in the editor) is the line itself.
      if (!(el.parentElement && BLOCKS.has(el.parentElement.tagName) && el.parentElement.childNodes.length === 1)) out += "\n";
      return;
    }
    if (el.tagName === "SCRIPT" || el.tagName === "STYLE") return;
    // A table's cells (an HTML signature's columns) stay apart on their row.
    if ((el.tagName === "TD" || el.tagName === "TH") && el.previousElementSibling && out && !/\s$/.test(out)) out += " ";
    const block = BLOCKS.has(el.tagName);
    // A list item's own paragraph stays on the item's line.
    if (block && out && !out.endsWith("\n") && !out.endsWith("- ")) out += "\n";
    if (el.tagName === "LI") out += "- ";
    el.childNodes.forEach(walk);
    if (block && !out.endsWith("\n")) out += "\n";
    else if (block && el.tagName === "P" && !el.textContent) out += "\n";
  };
  doc.body.childNodes.forEach(walk);
  return out.replace(/\n+$/, "");
}

/** Generate a UUID v4 (crypto-based). */
export function generateId(): string {
  return randomUUID();
}
