/**
 * Sending with inline PGP: the message goes as plain text, its text an
 * armored message (encrypt) or a cleartext signature (sign), and its files
 * one by one: each encrypted as `name.pgp`, or (sign) the file as it is with
 * a detached signature `name.sig` beside it, which any OpenPGP program checks
 * (`gpg --verify name.sig name`). The server sends what is made here.
 */
import { apiBytes } from "@/lib/api";
import { toBase64 } from "@/lib/mime";
import type { PgpSendRequest } from "@/types/pgp";
import { encryptFile, encryptMessage, signCleartext, signFile } from "./client";

/** A file of the draft (as compose lists it). */
export type InlineDraftFile = { id: string; filename: string; contentType: string };

type Crypto = {
  encryptMessage: typeof encryptMessage;
  encryptFile: typeof encryptFile;
  signCleartext: typeof signCleartext;
  signFile: typeof signFile;
};

export async function buildInlinePgp(params: {
  mode: "sign" | "encrypt";
  /** The message as plain text (HTML already made text). */
  text: string;
  draftId: string | null;
  files: InlineDraftFile[];
  privateKeyArmored: string;
  passphrase: string;
  /** Encrypt: the recipients' keys and the sender's own. */
  publicKeyArmoreds?: string[];
  /** The bytes of a draft's file (tests give their own). */
  load?: (draftId: string, fileId: string) => Promise<Uint8Array>;
  crypto?: Crypto;
}): Promise<PgpSendRequest> {
  const c = params.crypto ?? { encryptMessage, encryptFile, signCleartext, signFile };
  const load =
    params.load ??
    (async (draftId: string, fileId: string) =>
      new Uint8Array((await apiBytes(`/drafts/${encodeURIComponent(draftId)}/attachments/${encodeURIComponent(fileId)}/content`)).bytes));
  const { privateKeyArmored, passphrase } = params;
  const files: PgpSendRequest["files"] = [];
  if (params.files.length > 0 && !params.draftId) throw new Error("The attachments are not saved yet");
  for (const f of params.files) {
    const data = await load(params.draftId!, f.id);
    if (params.mode === "encrypt") {
      const { data: encrypted } = await c.encryptFile({
        publicKeyArmoreds: params.publicKeyArmoreds ?? [],
        data,
        filename: f.filename,
        privateKeyArmored,
        passphrase,
      });
      files.push({ filename: `${f.filename}.pgp`, content_type: "application/octet-stream", data: toBase64(encrypted) });
    } else {
      const { signature } = await c.signFile({ privateKeyArmored, passphrase, data });
      files.push({ filename: f.filename, content_type: f.contentType || "application/octet-stream", data: toBase64(data) });
      files.push({
        filename: `${f.filename}.sig`,
        content_type: "application/pgp-signature",
        data: toBase64(new TextEncoder().encode(signature)),
      });
    }
  }
  if (params.mode === "encrypt") {
    const { ciphertext } = await c.encryptMessage({
      publicKeyArmoreds: params.publicKeyArmoreds ?? [],
      content: params.text,
      privateKeyArmored,
      passphrase,
    });
    return { mode: "encrypt", signature: null, ciphertext, micalg: "pgp-sha256", signed_part: null, inline: true, files };
  }
  const { cleartext } = await c.signCleartext({ privateKeyArmored, passphrase, text: params.text });
  return { mode: "sign", signature: cleartext, ciphertext: null, micalg: "pgp-sha256", signed_part: null, inline: true, files };
}
