import { guessLanguage, type Highlighter } from "./syntax";

/*
 * Text snippets in chat, as in Slack: text sent as a small file named after
 * its title and type (so a bridged network gets a file it can show), and a
 * text file in a room shown in place as a block of code.
 */

export interface SnippetType {
  id: string;
  /** The language's name (not translated); null: "Plain text". */
  label: string | null;
  ext: string;
  /** highlight.js's name for it (colours and guessing); null: plain. */
  hljs: string | null;
}

/** The types offered when writing one, plain text first. */
export const SNIPPET_TYPES: SnippetType[] = [
  { id: "text", label: null, ext: "txt", hljs: null },
  { id: "markdown", label: "Markdown", ext: "md", hljs: "markdown" },
  { id: "json", label: "JSON", ext: "json", hljs: "json" },
  { id: "yaml", label: "YAML", ext: "yaml", hljs: "yaml" },
  { id: "shell", label: "Shell", ext: "sh", hljs: "bash" },
  { id: "python", label: "Python", ext: "py", hljs: "python" },
  { id: "javascript", label: "JavaScript", ext: "js", hljs: "javascript" },
  { id: "typescript", label: "TypeScript", ext: "ts", hljs: "typescript" },
  { id: "rust", label: "Rust", ext: "rs", hljs: "rust" },
  { id: "go", label: "Go", ext: "go", hljs: "go" },
  { id: "java", label: "Java", ext: "java", hljs: "java" },
  { id: "c", label: "C", ext: "c", hljs: "c" },
  { id: "cpp", label: "C++", ext: "cpp", hljs: "cpp" },
  { id: "csharp", label: "C#", ext: "cs", hljs: "csharp" },
  { id: "sql", label: "SQL", ext: "sql", hljs: "sql" },
  { id: "html", label: "HTML", ext: "html", hljs: "xml" },
  { id: "css", label: "CSS", ext: "css", hljs: "css" },
  { id: "xml", label: "XML", ext: "xml", hljs: "xml" },
  { id: "diff", label: "Diff", ext: "diff", hljs: "diff" },
  { id: "log", label: "Log", ext: "log", hljs: null },
];

/** Extensions of text beyond the types above, shown in place too. */
const MORE_TEXT_EXTS = [
  "text", "markdown", "yml", "toml", "ini", "cfg", "conf", "env", "csv", "tsv", "bash", "zsh", "fish", "ps1",
  "jsx", "tsx", "mjs", "cjs", "h", "hpp", "cc", "kt", "swift", "rb", "php", "pl", "lua", "r", "scala",
  "dart", "vue", "svelte", "scss", "less", "graphql", "proto", "patch", "properties", "gradle", "tf", "nix",
  "dockerfile", "makefile", "srt", "vtt",
];

const TEXT_EXTS = new Set([...SNIPPET_TYPES.map((t) => t.ext), ...MORE_TEXT_EXTS]);

/** Text that is not text/*: shown in place too. */
const TEXT_MIMES = new Set([
  "application/json",
  "application/xml",
  "application/yaml",
  "application/x-yaml",
  "application/toml",
  "application/javascript",
  "application/x-javascript",
  "application/typescript",
  "application/x-sh",
  "application/x-shellscript",
  "application/sql",
  "application/x-httpd-php",
]);

/** The largest text file shown in place; a bigger one is a file card. */
export const SNIPPET_MAX_BYTES = 256 * 1024;

/** "View as" picked on a snippet (by its media path), for this visit: the view and "Save as note" follow it. */
export const SNIPPET_VIEW_AS = new Map<string, string>();

/** highlight.js's guess for a snippet (by its media path, whose bytes never change), for this visit. */
const SNIPPET_GUESS = new Map<string, string | null>();

/** The guessed language of a snippet: guessed once per visit, not on every render or note. */
export function guessSnippetLanguage(hl: Highlighter, path: string, text: string): string | null {
  const known = SNIPPET_GUESS.get(path);
  if (known !== undefined) return known;
  const guess = guessLanguage(hl, text);
  SNIPPET_GUESS.set(path, guess);
  return guess;
}

/** The guess already made for a snippet, or undefined when there is none yet. */
export function snippetGuessOf(path: string): string | null | undefined {
  return SNIPPET_GUESS.get(path);
}

/** Lines shown before "Show all". */
export const SNIPPET_PREVIEW_LINES = 12;

function extOf(name: string): string {
  const base = name.trim().toLowerCase().split(/[\\/]/).pop() ?? "";
  const dot = base.lastIndexOf(".");
  // "Dockerfile", "Makefile": the name is the type.
  if (dot <= 0) return base;
  return base.slice(dot + 1);
}

/** A guess at the type of text being written (the default "Auto-detect"). */
export function detectSnippetType(content: string): SnippetType {
  const byId = (id: string) => SNIPPET_TYPES.find((t) => t.id === id) ?? SNIPPET_TYPES[0];
  const text = content.trim();
  if (!text) return byId("text");
  if (/^[[{]/.test(text)) {
    try {
      JSON.parse(text);
      return byId("json");
    } catch {
      // Not JSON after all.
    }
  }
  const first = text.split("\n", 1)[0];
  if (/^#!.*\bpython/.test(first)) return byId("python");
  if (/^#!.*\b(ba|z|k|da)?sh\b/.test(first)) return byId("shell");
  if (/^#!.*\bnode\b/.test(first)) return byId("javascript");
  if (/^<\?xml\b/.test(text)) return byId("xml");
  if (/^<!doctype html|^<html[\s>]/i.test(text)) return byId("html");
  if (/^(diff --git |--- \S|Index: )/m.test(text) && /^@@ /m.test(text)) return byId("diff");
  return byId("text");
}

/** The snippet type of a highlight.js language (a guess), or null. */
export function snippetTypeOfLanguage(language: string | null): SnippetType | null {
  return language ? (SNIPPET_TYPES.find((t) => t.hljs === language) ?? null) : null;
}

/**
 * The file a snippet is sent as: the title (or "snippet") with the type's
 * extension (kept when the title already ends in it, or ends in any
 * extension of text while the type is detected), as UTF-8 text. `guess`:
 * the detected type when "auto" (else detectSnippetType's).
 */
export function snippetFile(title: string, content: string, type: SnippetType | "auto", guess?: SnippetType | null): File {
  const cleaned = title.trim().replace(/[\\/:*?"<>|\u0000-\u001f]+/g, "-").replace(/^\.+/, "");
  const base = cleaned || "snippet";
  let name: string;
  if (type === "auto") {
    const ext = extOf(base);
    name = base.includes(".") && TEXT_EXTS.has(ext) ? base : `${base}.${(guess ?? detectSnippetType(content)).ext}`;
  } else {
    name = extOf(base) === type.ext && base.includes(".") ? base : `${base}.${type.ext}`;
  }
  return new File([content], name, { type: "text/plain" });
}

/** Whether a file in a room is text to show in place (by its type or name, not too big). */
export function isSnippetFile(mimetype: string | null, filename: string | null, size: number | null): boolean {
  if (size != null && size > SNIPPET_MAX_BYTES) return false;
  const mime = (mimetype ?? "").split(";")[0].trim().toLowerCase();
  if (mime.startsWith("text/") || TEXT_MIMES.has(mime)) return true;
  // A bridge that sends no type, or a generic one, for a source file.
  if (!mime || mime === "application/octet-stream") return !!filename && TEXT_EXTS.has(extOf(filename));
  return false;
}

/** The language a file name suggests, for the label over a snippet (null: plain). */
export function snippetLanguage(filename: string | null): string | null {
  if (!filename) return null;
  const ext = extOf(filename);
  return SNIPPET_TYPES.find((t) => t.ext === ext)?.label ?? null;
}

/** The bytes as text, or null when they are not UTF-8 text (a binary file named .txt). */
export function decodeSnippet(bytes: ArrayBuffer): string | null {
  if (bytes.byteLength > SNIPPET_MAX_BYTES) return null;
  try {
    const text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
    if (text.includes("\u0000")) return null;
    return text.replace(/^﻿/, "").replace(/\r\n?/g, "\n");
  } catch {
    return null;
  }
}
