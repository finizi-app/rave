/**
 * Inline PGP: armored blocks in a message's text (not PGP/MIME). Found in
 * the text, verified and decrypted here (the worker calls these), and built
 * for sending: an encrypted text block, a cleartext signature, files
 * encrypted one by one (`name.pgp`) or signed with a detached `name.sig`.
 */
import * as openpgp from "openpgp";
import { BEGIN_MESSAGE, BEGIN_SIGNATURE, armorHeaders, type InlineVerified } from "./inlineParse";

export * from "./inlineParse";

const CP1252: Record<number, number> = {
  0x20ac: 0x80, 0x201a: 0x82, 0x0192: 0x83, 0x201e: 0x84, 0x2026: 0x85, 0x2020: 0x86, 0x2021: 0x87,
  0x02c6: 0x88, 0x2030: 0x89, 0x0160: 0x8a, 0x2039: 0x8b, 0x0152: 0x8c, 0x017d: 0x8e, 0x2018: 0x91,
  0x2019: 0x92, 0x201c: 0x93, 0x201d: 0x94, 0x2022: 0x95, 0x2013: 0x96, 0x2014: 0x97, 0x02dc: 0x98,
  0x2122: 0x99, 0x0161: 0x9a, 0x203a: 0x9b, 0x0153: 0x9c, 0x017e: 0x9e, 0x0178: 0x9f,
};

const LATIN1 = ["iso-8859-1", "latin1", "latin-1", "iso8859-1", "us-ascii", "ascii"];
const CP1252_NAMES = ["windows-1252", "cp1252"];

/**
 * Text as bytes in a charset (UTF-8, ISO-8859-1 or Windows-1252), or null
 * when the charset is another or cannot hold the text. A signature is over
 * the bytes the sender had: the mail's text arrives decoded, so it is
 * encoded back to check a signature made over Latin-1 text.
 */
export function encodeCharset(text: string, charset: string): Uint8Array | null {
  const cs = charset.trim().toLowerCase().replace(/_/g, "-");
  if (cs === "utf-8" || cs === "utf8") return new TextEncoder().encode(text);
  const latin1 = LATIN1.includes(cs);
  const cp1252 = CP1252_NAMES.includes(cs);
  if (!latin1 && !cp1252) return null;
  const out = new Uint8Array(text.length);
  for (let i = 0; i < text.length; i++) {
    const c = text.charCodeAt(i);
    if (c < 0x80 || (latin1 && c < 0x100) || (cp1252 && c >= 0xa0 && c < 0x100)) out[i] = c;
    else if (cp1252 && CP1252[c] !== undefined) out[i] = CP1252[c];
    else return null;
  }
  return out;
}

/**
 * A `Charset` armor header's value as one of the charsets inline PGP is
 * read in (`utf-8`, `iso-8859-1`, `windows-1252`), else undefined (UTF-8).
 * The header comes with the mail: any other label (UTF-16, ISO-2022, …)
 * would let a sender change how the bytes read.
 */
export function knownCharset(charset: string | undefined): "utf-8" | "iso-8859-1" | "windows-1252" | undefined {
  const cs = charset?.trim().toLowerCase().replace(/_/g, "-");
  if (!cs) return undefined;
  if (cs === "utf-8" || cs === "utf8") return "utf-8";
  if (LATIN1.includes(cs)) return "iso-8859-1";
  if (CP1252_NAMES.includes(cs)) return "windows-1252";
  return undefined;
}

/** Bytes as text in a charset (UTF-8, ISO-8859-1 or Windows-1252; when none of them, UTF-8, else Windows-1252 for bytes that are not UTF-8). */
export function decodeCharset(bytes: Uint8Array, charset: string | undefined): string {
  const known = knownCharset(charset);
  if (known && known !== "utf-8") return new TextDecoder(known).decode(bytes);
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    return new TextDecoder("windows-1252").decode(bytes);
  }
}

async function signatureVerified(signatures: { verified: Promise<unknown> }[]): Promise<boolean> {
  if (signatures.length === 0) return false;
  return signatures[0].verified.then(() => true, () => false);
}

/**
 * A cleartext-signed block, checked against the sender's key. `text` is the
 * signed text (dash-escaping undone, armor headers left out): only it is
 * shown as signed. Without a key it is `no_key`; a block that does not
 * read as one is `invalid`.
 */
export async function verifyCleartext(
  armored: string,
  publicKeyArmored: string | undefined,
): Promise<{ verified: Exclude<InlineVerified, "unsigned">; text: string }> {
  let message: openpgp.CleartextMessage;
  try {
    message = await openpgp.readCleartextMessage({ cleartextMessage: onlyHashHeaders(armored) });
  } catch {
    return { verified: "invalid", text: cleartextBody(armored) };
  }
  const text = message.getText();
  if (!publicKeyArmored) return { verified: "no_key", text };
  const key = await openpgp.readKey({ armoredKey: publicKeyArmored });
  const result = await openpgp.verify({ message, verificationKeys: key });
  if (await signatureVerified(result.signatures)) return { verified: "valid", text };
  // Signed as Latin-1 (the Charset header says so, or older mail programs
  // did it): the same text, the bytes the sender had.
  const charsets = [knownCharset(armorHeaders(armored).get("charset")), "windows-1252", "iso-8859-1"].filter(
    (c): c is string => !!c,
  );
  const signature = await openpgp.readSignature({
    armoredSignature: armored.slice(armored.indexOf(BEGIN_SIGNATURE)),
  });
  for (const charset of charsets) {
    const bytes = encodeCharset(text, charset);
    if (!bytes || bytes.every((b) => b < 0x80)) continue;
    const literal = await openpgp.createMessage({ binary: bytes });
    const again = await openpgp.verify({ message: literal, signature, verificationKeys: key });
    if (await signatureVerified(again.signatures)) return { verified: "valid", text };
  }
  return { verified: "invalid", text };
}

/**
 * The block with only its Hash armor headers: openpgp.js refuses any other
 * in a cleartext signature, and some programs add `Charset` or `Comment`
 * (not signed; Charset is still read from the block as it came).
 */
function onlyHashHeaders(armored: string): string {
  const lines = armored.replace(/\r\n?/g, "\n").split("\n");
  const end = lines.findIndex((l, i) => i > 0 && l.trim() === "");
  if (end < 0) return armored;
  const headers = lines.slice(1, end).filter((l) => /^Hash:/i.test(l));
  return [lines[0], ...headers, ...lines.slice(end)].join("\n");
}

/** The text between the armor header and the signature, dash-escaping undone (a block openpgp cannot read). */
function cleartextBody(armored: string): string {
  const lines = armored.replace(/\r\n?/g, "\n").split("\n");
  const start = lines.findIndex((l, i) => i > 0 && l.trim() === "");
  const end = lines.findIndex((l) => l.trimEnd() === BEGIN_SIGNATURE);
  return lines
    .slice(start + 1, end < 0 ? undefined : end)
    .map((l) => l.replace(/^- /, ""))
    .join("\n");
}

async function unlock(privateKeyArmored: string, passphrase: string): Promise<openpgp.PrivateKey> {
  return openpgp.decryptKey({
    privateKey: await openpgp.readPrivateKey({ armoredKey: privateKeyArmored }),
    passphrase,
  });
}

async function verificationKeys(armored: string | undefined): Promise<openpgp.Key[] | undefined> {
  return armored ? [await openpgp.readKey({ armoredKey: armored })] : undefined;
}

async function verifiedOf(
  signatures: { verified: Promise<unknown> }[],
  hasKey: boolean,
): Promise<InlineVerified> {
  if (signatures.length === 0) return "unsigned";
  if (!hasKey) return "no_key";
  return (await signatureVerified(signatures)) ? "valid" : "invalid";
}

/**
 * An inline encrypted block, decrypted to text: in the charset its
 * `Charset` armor header names (else UTF-8). A signature inside is checked
 * against the sender's key when there is one.
 */
export async function decryptInlineText(params: {
  privateKeyArmored: string;
  passphrase: string;
  armored: string;
  senderPublicKeyArmored?: string;
}): Promise<{ text: string; verified: InlineVerified }> {
  const keys = await verificationKeys(params.senderPublicKeyArmored);
  const { data, signatures } = await openpgp.decrypt({
    message: await openpgp.readMessage({ armoredMessage: params.armored }),
    decryptionKeys: await unlock(params.privateKeyArmored, params.passphrase),
    verificationKeys: keys,
    format: "binary",
  });
  const text = decodeCharset(data, armorHeaders(params.armored).get("charset")).replace(/\r\n/g, "\n");
  return { text, verified: await verifiedOf(signatures, !!keys) };
}

/** The name a decrypted file gets: the one inside the message, else the attachment's without `.pgp`/`.gpg`/`.asc`. */
export function decryptedFileName(attachmentName: string, inner: string | undefined): string {
  const base = attachmentName.replace(/\.(pgp|gpg|asc)$/i, "");
  const own = inner?.split(/[\\/]/).pop()?.trim();
  if (own && own !== "_CONSOLE") return own;
  return base || attachmentName;
}

const TYPES: Record<string, string> = {
  pdf: "application/pdf", png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif",
  webp: "image/webp", svg: "image/svg+xml", txt: "text/plain", csv: "text/csv", html: "text/html",
  zip: "application/zip", json: "application/json", xml: "application/xml", eml: "message/rfc822",
  docx: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
  xlsx: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
  pptx: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
  odt: "application/vnd.oasis.opendocument.text", ods: "application/vnd.oasis.opendocument.spreadsheet",
  mp3: "audio/mpeg", mp4: "video/mp4", ics: "text/calendar",
};

/** A content type for a file name (by its extension), else application/octet-stream. */
export function contentTypeOf(name: string): string {
  const ext = name.split(".").pop()?.toLowerCase() ?? "";
  return TYPES[ext] ?? "application/octet-stream";
}

/**
 * A file encrypted on its own (`report.pdf.pgp`, binary or armored),
 * decrypted. Null when it is not an encrypted message (an `.asc` that holds
 * a key or a signature).
 */
export async function decryptFile(params: {
  privateKeyArmored: string;
  passphrase: string;
  data: Uint8Array;
  filename: string;
  senderPublicKeyArmored?: string;
}): Promise<{ filename: string; contentType: string; data: Uint8Array; verified: InlineVerified } | null> {
  const head = new TextDecoder("latin1").decode(params.data.subarray(0, 4096));
  let message: openpgp.Message<Uint8Array>;
  if (head.includes("-----BEGIN PGP ")) {
    const armored = new TextDecoder("latin1").decode(params.data);
    if (!/^-----BEGIN PGP MESSAGE-----/m.test(armored)) return null;
    message = await openpgp.readMessage({ armoredMessage: armored.slice(armored.indexOf(BEGIN_MESSAGE)) }) as openpgp.Message<Uint8Array>;
  } else {
    message = await openpgp.readMessage({ binaryMessage: params.data });
  }
  const keys = await verificationKeys(params.senderPublicKeyArmored);
  const { data, signatures, filename } = await openpgp.decrypt({
    message,
    decryptionKeys: await unlock(params.privateKeyArmored, params.passphrase),
    verificationKeys: keys,
    format: "binary",
  });
  const name = decryptedFileName(params.filename, filename);
  return { filename: name, contentType: contentTypeOf(name), data, verified: await verifiedOf(signatures, !!keys) };
}

/**
 * Lines of the signed text that begin "From " get a dash-escape ("- From"):
 * RFC 4880 allows it on any line, and a mail server that writes mbox would
 * otherwise turn them into ">From " and break the signature.
 */
export function escapeFromLines(cleartext: string): string {
  const sig = cleartext.indexOf(BEGIN_SIGNATURE);
  const head = sig < 0 ? cleartext : cleartext.slice(0, sig);
  const tail = sig < 0 ? "" : cleartext.slice(sig);
  return head.replace(/^From /gm, "- From ") + tail;
}

/** The text signed as a cleartext signature (`-----BEGIN PGP SIGNED MESSAGE-----`), LF line ends. */
export async function signCleartext(params: {
  privateKeyArmored: string;
  passphrase: string;
  text: string;
}): Promise<{ cleartext: string }> {
  const message = await openpgp.createCleartextMessage({ text: params.text });
  const signed = await openpgp.sign({
    message,
    signingKeys: await unlock(params.privateKeyArmored, params.passphrase),
  });
  return { cleartext: escapeFromLines(String(signed).replace(/\r\n/g, "\n")) };
}

/** A file encrypted on its own for the recipients (binary OpenPGP, sent as `name.pgp`), signed inside when a key is given. */
export async function encryptFile(params: {
  publicKeyArmoreds: string[];
  data: Uint8Array;
  filename: string;
  privateKeyArmored?: string;
  passphrase?: string;
}): Promise<{ data: Uint8Array }> {
  const encryptionKeys = await Promise.all(params.publicKeyArmoreds.map((a) => openpgp.readKey({ armoredKey: a })));
  const signingKeys =
    params.privateKeyArmored && params.passphrase
      ? [await unlock(params.privateKeyArmored, params.passphrase)]
      : undefined;
  const data = await openpgp.encrypt({
    message: await openpgp.createMessage({ binary: params.data, filename: params.filename }),
    encryptionKeys,
    signingKeys,
    format: "binary",
  });
  return { data: data as Uint8Array };
}

/** A detached signature for a file (armored, sent as `name.sig`). */
export async function signFile(params: {
  privateKeyArmored: string;
  passphrase: string;
  data: Uint8Array;
}): Promise<{ signature: string }> {
  const signature = await openpgp.sign({
    message: await openpgp.createMessage({ binary: params.data }),
    signingKeys: await unlock(params.privateKeyArmored, params.passphrase),
    detached: true,
    format: "armored",
  });
  return { signature: String(signature) };
}

