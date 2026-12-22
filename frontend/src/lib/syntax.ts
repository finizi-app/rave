/*
 * Syntax colouring for code in Notes, chat snippets and chat code blocks.
 * Only a known language is coloured (from a code block's language or a
 * file's extension); no guessing, so plain text, logs and Mermaid stay as
 * they are. The colours are the .hl-* rules in globals.css (light and dark).
 */
import { useEffect, type RefObject } from "react";
import type { lowlight as Lowlight } from "./syntaxCore";

export type Highlighter = typeof Lowlight;

/** A run of text and the highlight.js classes on it (none: plain). */
export interface Token {
  text: string;
  cls: string;
}

/** Above this the text is not coloured (a huge block or file stays fast). */
export const HIGHLIGHT_MAX_CHARS = 100_000;

/** Languages that are text, not code: never coloured. */
const PLAIN = new Set(["", "text", "txt", "plaintext", "plain", "log", "mermaid"]);

let loaded: Highlighter | null = null;
let loading: Promise<Highlighter> | null = null;

/** The highlighter once loaded (null until loadHighlighter() resolved). */
export function highlighter(): Highlighter | null {
  return loaded;
}

/** Loads the highlighter (once); resolves with it. */
export function loadHighlighter(): Promise<Highlighter> {
  loading ??= import("./syntaxCore").then(
    (m) => {
      loaded = m.lowlight;
      return loaded;
    },
    (e: unknown) => {
      // A chunk that failed (offline, or a deploy since the page loaded) is
      // tried again next time instead of failing until a reload.
      loading = null;
      throw e;
    },
  );
  return loading;
}

/** Whether a language name or file extension is worth loading the highlighter for (not plain text). */
export function maybeCode(language: string | null | undefined): boolean {
  return !!language && !PLAIN.has(language.trim().toLowerCase());
}

/** The language name highlight.js knows for a name or alias (`rs`, `py`, `yml`), or null. */
export function knownLanguage(hl: Highlighter, language: string | null | undefined): string | null {
  const lang = language?.trim().toLowerCase() ?? "";
  if (!maybeCode(lang)) return null;
  return hl.registered(lang) ? lang : null;
}

interface HastNode {
  type: string;
  value?: string;
  properties?: { className?: string[] | string };
  children?: HastNode[];
}

function flatten(nodes: HastNode[], cls: string[], out: Token[]): void {
  for (const n of nodes) {
    if (n.type === "text") {
      out.push({ text: n.value ?? "", cls: cls.join(" ") });
    } else if (n.children) {
      const own = n.properties?.className;
      const names = (Array.isArray(own) ? own : own ? [own] : []).map((c) => c.replace(/^hljs-/, "hl-"));
      flatten(n.children, [...cls, ...names], out);
    }
  }
}

/** The text as coloured runs, or null when the language is not known (or the text too long). */
export function highlightTokens(hl: Highlighter, language: string | null | undefined, text: string): Token[] | null {
  const lang = knownLanguage(hl, language);
  if (!lang || text.length > HIGHLIGHT_MAX_CHARS) return null;
  try {
    const out: Token[] = [];
    flatten(hl.highlight(lang, text).children as HastNode[], [], out);
    return out;
  } catch {
    return null;
  }
}

/** Runs split into lines (a run across a newline is cut there). */
export function tokenLines(tokens: Token[]): Token[][] {
  const lines: Token[][] = [[]];
  for (const tok of tokens) {
    const parts = tok.text.split("\n");
    parts.forEach((part, i) => {
      if (i > 0) lines.push([]);
      if (part) lines[lines.length - 1].push({ text: part, cls: tok.cls });
    });
  }
  return lines;
}

/** A file name's extension as a language to try (`main.rs` → `rs`, `Dockerfile` → `dockerfile`). */
export function languageOfFile(name: string | null | undefined): string | null {
  const base = (name ?? "").trim().toLowerCase().split(/[\\/]/).pop() ?? "";
  const dot = base.lastIndexOf(".");
  return dot <= 0 ? base || null : base.slice(dot + 1);
}

const LANG_CLASS = /(?:^|\s)language-([\w+#-]{1,30})(?:\s|$)/;

/**
 * Colours the `<pre><code class="language-x">` blocks under root in place
 * (spans around the text, which is unchanged); each block once.
 */
export function colourCodeIn(root: HTMLElement, hl: Highlighter): void {
  root.querySelectorAll<HTMLElement>("pre > code").forEach((code) => {
    if (code.hasAttribute("data-hl")) return;
    code.setAttribute("data-hl", "");
    const tokens = highlightTokens(hl, code.className.match(LANG_CLASS)?.[1], code.textContent ?? "");
    if (!tokens) return;
    const frag = document.createDocumentFragment();
    for (const tok of tokens) {
      if (!tok.cls) {
        frag.append(tok.text);
        continue;
      }
      const span = document.createElement("span");
      span.className = tok.cls;
      span.textContent = tok.text;
      frag.append(span);
    }
    code.replaceChildren(frag);
  });
}

/**
 * Colours the code blocks of HTML shown under `ref` (a note, a chat
 * message) whenever `content` changes; the highlighter is loaded only
 * when a block names a language.
 */
export function useCodeColours(ref: RefObject<HTMLElement | null>, content: unknown): void {
  useEffect(() => {
    const root = ref.current;
    if (!root) return;
    const wants = Array.from(root.querySelectorAll("pre > code")).some((c) => maybeCode(c.className.match(LANG_CLASS)?.[1]));
    if (!wants) return;
    const hl = highlighter();
    if (hl) {
      colourCodeIn(root, hl);
      return;
    }
    let live = true;
    void loadHighlighter().then((loaded) => {
      if (live && ref.current) colourCodeIn(ref.current, loaded);
    });
    return () => {
      live = false;
    };
  }, [ref, content]);
}

/** The languages a guess picks from (those a snippet can be): highlight.js names. */
export const GUESS_LANGUAGES = [
  "typescript", "javascript", "python", "rust", "go", "java", "c", "cpp", "csharp", "bash", "sql", "yaml", "json",
  "css", "markdown", "diff",
];

/** Below this highlight.js's relevance a guess is plain text (a line of prose scores 2–3). */
const GUESS_MIN_RELEVANCE = 5;

/** The share of code punctuation text needs to be guessed as code (prose has almost none, however long). */
const GUESS_MIN_CODE_CHARS = 0.02;

/**
 * A guess at the language of text with no name to go by (a snippet called snippet.txt): one of
 * GUESS_LANGUAGES when highlight.js is fairly sure, else null. Only the first 20,000 characters count.
 */
export function guessLanguage(hl: Highlighter, text: string): string | null {
  const sample = text.slice(0, 20_000);
  if (sample.trim().length < 20) return null;
  // highlight.js's scores are close between languages (a TypeScript test full of `key: value`
  // scores as YAML): lines only one family writes decide the family first.
  const family = GUESS_FAMILIES.find((f) => f.test(sample))?.languages;
  // YAML has little code punctuation; a few keys on their own lines tell it from prose.
  const yaml = family?.[0] === "yaml" && (sample.match(/^[ \t]*[\w.-]+:(?:[ \t]|$)/gm) ?? []).length >= 3;
  const code = (sample.match(/[{}()[\];=<>]/g) ?? []).length;
  if (!yaml && code / sample.length < GUESS_MIN_CODE_CHARS) return null;
  try {
    const candidates = (family ?? GUESS_LANGUAGES).filter((l) => !(l === "yaml" && NOT_YAML.test(sample)));
    let best: string | null = null;
    let top = 0;
    for (const language of candidates) {
      const relevance = (hl.highlight(language, sample).data as { relevance?: number } | undefined)?.relevance ?? 0;
      if (relevance > top) [best, top] = [language, relevance];
    }
    return best && top >= GUESS_MIN_RELEVANCE ? best : null;
  } catch {
    return null;
  }
}

/** Lines that only some languages write: a match limits the guess to them. */
const GUESS_FAMILIES: { test: (text: string) => boolean; languages: string[] }[] = [
  { test: (t) => /^package \w+\s*$/m.test(t) && /^func /m.test(t), languages: ["go"] },
  { test: (t) => /^\s*(pub(\([\w:]+\))?\s+)?(fn|impl|use|mod|struct|enum)\s+[\w:{<]/m.test(t) && /::|let mut |->|&self|&mut |\b\w+!\(|\.unwrap\(\)|\b(Option|Result|Vec)</.test(t), languages: ["rust"] },
  {
    test: (t) => /^\s*(import\s.+\sfrom\s+['"]|import\s+['"]|export\s+(default\s+)?(async\s+)?(function|const|let|class|interface|type|enum)\b)/m.test(t),
    languages: ["typescript", "javascript"],
  },
  { test: (t) => /^\s*(def \w+\(.*\)\s*(->.*)?:\s*$|from [\w.]+ import \w)/m.test(t), languages: ["python"] },
  // A key at the start of the first line that is not a comment (Home Assistant's YAML with
  // long Jinja templates otherwise scores as Python).
  { test: (t) => /^(?:[ \t]*(?:#.*)?\n)*(?:---\n)?[\w.-]+:(?:[ \t\n]|$)/.test(t) && !NOT_YAML.test(t), languages: ["yaml"] },
];

/** Code YAML never is: statements ending in `;`, arrow functions (outside `#` comments). */
const NOT_YAML = /^(?!\s*#).*(;\s*$|=>)/m;
