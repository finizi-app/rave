/**
 * Inline PGP in a message's text, found without openpgp.js (which the
 * worker and lib/pgp/inline load): what the reading pane and replies need
 * to tell whether a message has it.
 */

/** A piece of a message's text: plain text, a cleartext-signed block, or an encrypted block. */
export type InlineSegment =
  | { kind: "text"; text: string }
  | { kind: "signed"; armored: string }
  | { kind: "encrypted"; armored: string };

export type InlineVerified = "valid" | "invalid" | "unsigned" | "no_key";

export const BEGIN_MESSAGE = "-----BEGIN PGP MESSAGE-----";
const END_MESSAGE = "-----END PGP MESSAGE-----";
const BEGIN_SIGNED = "-----BEGIN PGP SIGNED MESSAGE-----";
export const BEGIN_SIGNATURE = "-----BEGIN PGP SIGNATURE-----";
const END_SIGNATURE = "-----END PGP SIGNATURE-----";

/** Whether the text has an armored PGP message or cleartext signature at the start of a line. */
export function hasInlinePgp(text: string | null | undefined): boolean {
  if (!text) return false;
  return /^-----BEGIN PGP (?:SIGNED )?MESSAGE-----[ \t]*\r?$/m.test(text);
}

/**
 * The text split into plain text and PGP blocks. A block starts and ends on
 * a line of its own (a quoted one, "> -----BEGIN", is text); one without its
 * end is text as well, so nothing unverified is ever shown as signed.
 */
export function splitInlinePgp(text: string): InlineSegment[] {
  const lines = text.replace(/\r\n?/g, "\n").split("\n");
  const segments: InlineSegment[] = [];
  let plain: string[] = [];
  const flushPlain = () => {
    if (plain.length > 0) segments.push({ kind: "text", text: plain.join("\n") });
    plain = [];
  };
  const is = (line: string, marker: string) => line.trimEnd() === marker;
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (is(line, BEGIN_MESSAGE)) {
      const end = lines.findIndex((l, j) => j > i && is(l, END_MESSAGE));
      if (end > i) {
        flushPlain();
        segments.push({ kind: "encrypted", armored: lines.slice(i, end + 1).join("\n") + "\n" });
        i = end + 1;
        continue;
      }
    } else if (is(line, BEGIN_SIGNED)) {
      const sig = lines.findIndex((l, j) => j > i && is(l, BEGIN_SIGNATURE));
      const end = sig > i ? lines.findIndex((l, j) => j > sig && is(l, END_SIGNATURE)) : -1;
      if (end > sig) {
        flushPlain();
        segments.push({ kind: "signed", armored: lines.slice(i, end + 1).join("\n") + "\n" });
        i = end + 1;
        continue;
      }
    }
    plain.push(line);
    i += 1;
  }
  flushPlain();
  return segments;
}

/** Whether a text segment shows anything (not only blank lines). */
export function isBlank(text: string): boolean {
  return text.trim() === "";
}

/** The armor headers of a block (`Hash`, `Charset`, `Comment`), names in lower case. */
export function armorHeaders(armored: string): Map<string, string> {
  const headers = new Map<string, string>();
  const lines = armored.replace(/\r\n?/g, "\n").split("\n");
  for (let i = 1; i < lines.length; i++) {
    const line = lines[i];
    if (line.trim() === "") break;
    const m = /^([A-Za-z-]+):\s?(.*)$/.exec(line);
    if (!m) break;
    const name = m[1].toLowerCase();
    // Hash may come more than once (one per signature).
    headers.set(name, headers.has(name) ? `${headers.get(name)}, ${m[2]}` : m[2]);
  }
  return headers;
}

/** Whether an attachment is a file encrypted on its own (inline PGP): by its name, `.asc` only with an armored message in it. */
export function isEncryptedFileName(name: string | null | undefined): boolean {
  return !!name && /\.(pgp|gpg|asc)$/i.test(name);
}

/** Whether a message has inline PGP in its text or its HTML (replies to one go inline too). */
export function messageHasInlinePgp(message: { text?: string | null; html?: string | null }): boolean {
  return hasInlinePgp(message.text) || /-----BEGIN PGP (?:SIGNED )?MESSAGE-----/.test(message.html ?? "");
}

/**
 * What OpenPGP data holds, from its armor type or its first packet's tag:
 * `encrypted` (a message for someone: packet 1, 3, 9, 18 or 20), `signed`
 * (a signed message that is not encrypted), `signature` (a detached one,
 * packet 2), `key` (packet 5 or 6), or `unknown` (not OpenPGP). Only an
 * `encrypted` attachment is offered for decryption; a release's `.asc`
 * signature or a `pubkey.gpg` sent along is not.
 */
export type PgpDataKind = "encrypted" | "signed" | "signature" | "key" | "unknown";

const ENCRYPTED_TAGS = new Set([1, 3, 9, 18, 20]);

function kindOfPacket(first: number | undefined): PgpDataKind {
  if (first === undefined || (first & 0x80) === 0) return "unknown";
  // New format: the tag in the low six bits; old format: bits 5-2.
  const tag = first & 0x40 ? first & 0x3f : (first >> 2) & 0x0f;
  if (ENCRYPTED_TAGS.has(tag)) return "encrypted";
  if (tag === 2) return "signature";
  if (tag === 5 || tag === 6) return "key";
  if (tag === 4 || tag === 8 || tag === 11) return "signed";
  return "unknown";
}

/** The first byte of an armored block's data (after its armor headers), or undefined. */
function firstArmoredByte(lines: string[]): number | undefined {
  let i = 1;
  while (i < lines.length && /^[A-Za-z-]+:/.test(lines[i])) i++;
  while (i < lines.length && lines[i].trim() === "") i++;
  const b64 = (lines[i] ?? "").trim().slice(0, 4);
  if (!/^[A-Za-z0-9+/]{4}$/.test(b64)) return undefined;
  try {
    return atob(b64).charCodeAt(0);
  } catch {
    return undefined;
  }
}

export function pgpDataKind(data: Uint8Array): PgpDataKind {
  let head = "";
  for (const b of data.subarray(0, 4096)) head += String.fromCharCode(b);
  const begin = /^-----BEGIN PGP ([A-Z ,/0-9]+)-----[ \t]*\r?$/m.exec(head);
  if (begin) {
    const type = begin[1];
    if (type === "PUBLIC KEY BLOCK" || type === "PRIVATE KEY BLOCK") return "key";
    if (type === "SIGNATURE") return "signature";
    if (type === "SIGNED MESSAGE") return "signed";
    if (type === "MESSAGE" || type.startsWith("MESSAGE,")) {
      const lines = head.slice(begin.index).replace(/\r\n?/g, "\n").split("\n");
      const kind = kindOfPacket(firstArmoredByte(lines));
      // An armored message whose data cannot be read: let decryption say.
      return kind === "unknown" ? "encrypted" : kind;
    }
    return "unknown";
  }
  return kindOfPacket(data[0]);
}
