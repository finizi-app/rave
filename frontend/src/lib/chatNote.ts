/**
 * A chat message as Notes Markdown ("Save as note" / "Add to note…" in the
 * message menu): who wrote it, where and when, a link back, then its text
 * (its HTML's marks as Markdown), a snippet as a fenced code block, or a
 * file as the note's attachment.
 */

/** Markdown's marks in text, escaped (as the mail capture does). */
export function escapeMd(text: string): string {
  return (
    text
      // `&` too: "&amp;" or "&#42;" would show as the character it names.
      .replace(/[\\`*_[\]<>~|&]/g, (c) => `\\${c}`)
      .replace(/^(\s*)([#+-])(?=\s|$)/gm, "$1\\$2")
      // "1." and "1)" start a list: the dot is escaped ("\1." is a backslash before a list).
      .replace(/^(\s*)(\d{1,9})([.)])(?=\s|$)/gm, "$1$2\\$3")
      .replace(/^(\s*)>/gm, "$1\\>")
      // A line of only "=" or "-" under text makes that text a heading.
      .replace(/^(\s*)([=-])(?=[ \t]*[=-]*[ \t]*$)/gm, "$1\\$2")
      // Four spaces (or a tab) in front make a code block: the indent is kept as no-break spaces.
      .replace(/^[ \t]+/gm, (indent) => (indent.replace(/\t/g, "    ").length >= 4 ? indent.replace(/\t/g, "    ").replace(/ /g, "\u00a0") : indent))
  );
}

/** Plain text as Markdown: its lines kept (hard breaks), blank lines as paragraphs. */
export function plainToMd(text: string): string {
  return text
    .replace(/\r\n?/g, "\n")
    .trim()
    .split(/\n\s*\n/)
    .map((para) => para.split("\n").map(escapeMd).join("\\\n"))
    .join("\n\n");
}

/** Code in a fence longer than any run of backticks in it, with its language. */
export function fence(code: string, language?: string | null): string {
  const longest = Math.max(2, ...(code.match(/`+/g) ?? []).map((r) => r.length));
  const ticks = "`".repeat(longest + 1);
  return `${ticks}${language ?? ""}\n${code.replace(/\n$/, "")}\n${ticks}`;
}

function inline(node: Node): string {
  if (node.nodeType === Node.TEXT_NODE) return escapeMd((node.textContent ?? "").replace(/\s*\n\s*/g, " "));
  if (!(node instanceof Element)) return "";
  const kids = () => Array.from(node.childNodes).map(inline).join("");
  const wrap = (mark: string) => {
    const inner = kids();
    return inner.trim() ? `${mark}${inner}${mark}` : inner;
  };
  switch (node.tagName.toLowerCase()) {
    case "mx-reply":
      return "";
    case "br":
      return "\\\n";
    case "b":
    case "strong":
      return wrap("**");
    case "i":
    case "em":
      return wrap("*");
    case "s":
    case "del":
    case "strike":
      return wrap("~~");
    case "code": {
      const text = node.textContent ?? "";
      const longest = Math.max(0, ...(text.match(/`+/g) ?? []).map((r) => r.length));
      const ticks = "`".repeat(longest + 1);
      const pad = text.startsWith("`") || text.endsWith("`") ? " " : "";
      return `${ticks}${pad}${text}${pad}${ticks}`;
    }
    case "a": {
      const href = node.getAttribute("href") ?? "";
      const text = kids();
      if (!/^(https?:|mailto:)/i.test(href)) return text;
      return `[${text || escapeMd(href)}](${href.replace(/[()\s]/g, encodeURIComponent)})`;
    }
    default:
      return kids();
  }
}

function blocks(parent: Node, out: string[]): void {
  let line = "";
  const flush = () => {
    const text = line.replace(/^(\\\n)+|(\\\n)+$/g, "").trim();
    if (text) out.push(text);
    line = "";
  };
  for (const node of Array.from(parent.childNodes)) {
    const tag = node instanceof Element ? node.tagName.toLowerCase() : "";
    if (tag === "mx-reply") continue;
    if (tag === "pre") {
      flush();
      const code = node instanceof Element ? node.querySelector("code") : null;
      const lang = code?.className.match(/(?:^|\s)language-([\w+#-]+)/)?.[1] ?? null;
      out.push(fence((code ?? node).textContent ?? "", lang));
    } else if (tag === "blockquote") {
      flush();
      const inner: string[] = [];
      blocks(node, inner);
      if (inner.length) out.push(inner.join("\n\n").split("\n").map((l) => (l ? `> ${l}` : ">")).join("\n"));
    } else if (tag === "ul" || tag === "ol") {
      flush();
      const items = Array.from((node as Element).children).filter((c) => c.tagName.toLowerCase() === "li");
      const start = Number((node as Element).getAttribute("start")) || 1;
      out.push(
        items
          .map((li, i) => {
            const inner: string[] = [];
            blocks(li, inner);
            const mark = tag === "ol" ? `${start + i}. ` : "- ";
            return mark + inner.join("\n\n").split("\n").join(`\n${" ".repeat(mark.length)}`);
          })
          .join("\n"),
      );
    } else if (tag === "p" || tag === "div" || /^h[1-6]$/.test(tag)) {
      flush();
      blocks(node, out);
    } else {
      line += inline(node);
    }
  }
  flush();
}

/** A chat message's HTML (Matrix `formatted_body`) as Markdown. */
export function chatHtmlToMd(html: string): string {
  const doc = new DOMParser().parseFromString(`<div>${html}</div>`, "text/html");
  const root = doc.body.firstElementChild;
  if (!root) return "";
  const out: string[] = [];
  blocks(root, out);
  return out.join("\n\n");
}

/** A message's text as Markdown: its HTML when it has some, else its plain body. */
export function messageMd(body: string, formatted: string | null | undefined): string {
  if (formatted && typeof DOMParser !== "undefined") {
    const md = chatHtmlToMd(formatted);
    if (md.trim()) return md;
  }
  return plainToMd(body);
}

/** The words of a note's header, in the user's language. */
export interface ChatNoteLabels {
  from: string;
  date: string;
  open: string;
}

/** The header over a message in a note: who (and in which chat), when, and a link back. */
export function chatNoteHeader(who: string, room: string, when: string, link: string, labels: ChatNoteLabels): string {
  return [
    `**${escapeMd(labels.from)}:** ${escapeMd(room && room !== who ? `${who} · ${room}` : who)}`,
    `**${escapeMd(labels.date)}:** ${escapeMd(when)}`,
    `[${escapeMd(labels.open)}](${link})`,
  ].join("\\\n");
}

/** A note title from a message's text (its first line). */
export function chatNoteTitle(text: string, fallback: string, max = 120): string {
  const line = text.split("\n").find((l) => l.trim()) ?? "";
  const one = line.replace(/\s+/g, " ").trim() || fallback;
  return one.length > max ? `${one.slice(0, max - 1)}…` : one;
}
