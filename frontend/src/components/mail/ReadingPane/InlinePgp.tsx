"use client";

import { useEffect, useMemo, useState, type ReactNode } from "react";
import { Loader2, Lock, LockOpen, ShieldAlert, ShieldCheck, ShieldOff } from "lucide-react";
import { apiBytes, apiGet } from "@/lib/api";
import { useTranslations } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { usePgpKeys } from "@/hooks/usePgp";
import { decryptFile, decryptInline, verifyCleartext } from "@/lib/pgp/client";
import {
  hasInlinePgp,
  isBlank,
  isEncryptedFileName,
  pgpDataKind,
  splitInlinePgp,
  type InlineSegment,
} from "@/lib/pgp/inlineParse";
import type { MimeFile } from "@/lib/mime";
import type { MessageDetail } from "@/types/message";
import type { AttachmentMeta } from "@/types/generated/AttachmentMeta";
import type { PgpKeyRecord } from "@/types/pgp";
import { lookupPublicKey, type KeySource } from "@/lib/pgp/lookup";
import { LinkifiedText } from "../LinkifiedText";
import { PgpKeySourceNote } from "../PgpKeySourceNote";
import { LocalFiles } from "./LocalFiles";

export type PgpVerified = "idle" | "valid" | "invalid" | "no_key" | "unsigned";

/** An HTML body as text, line breaks kept: enough to find armor a mail program put in <pre> or <p>s. */
export function htmlToText(html: string): string {
  const doc = new DOMParser().parseFromString(html, "text/html");
  doc.querySelectorAll("script, style, head").forEach((el) => el.remove());
  doc.querySelectorAll("br").forEach((br) => br.replaceWith("\n"));
  doc.querySelectorAll("p, div, pre, li, tr, h1, h2, h3, h4, h5, h6, blockquote").forEach((el) => el.append("\n"));
  return (doc.body?.textContent ?? "").replace(/ /g, " ");
}

/**
 * The text with inline PGP in it: the plain text, else the HTML's text
 * when the armor is only there. Null for a message without it.
 */
export function inlinePgpSource(message: Pick<MessageDetail, "text" | "html">): string | null {
  if (hasInlinePgp(message.text)) return message.text ?? null;
  if (message.html && message.html.includes("-----BEGIN PGP")) {
    const text = htmlToText(message.html);
    if (hasInlinePgp(text)) return text;
  }
  return null;
}

/**
 * Attachments that may be files encrypted one by one (`.pgp`, `.gpg`, an
 * `.asc` that is not a key or a signature by its type or name). Which of
 * them are is told from their data (`useEncryptedFiles`).
 */
export function encryptedAttachments(message: Pick<MessageDetail, "attachments">): AttachmentMeta[] {
  return message.attachments.filter((a) => {
    if (a.inline || !isEncryptedFileName(a.filename)) return false;
    const type = a.content_type.toLowerCase();
    if (type.includes("pgp-keys") || type.includes("pgp-signature")) return false;
    // Public keys sent along ("publickey - anna@example.com.asc").
    return !(/\.asc$/i.test(a.filename ?? "") && /key/i.test(a.filename ?? ""));
  });
}

/** The status line of a signature, as for PGP/MIME. */
export function PgpStatusLine({ status, from, source = null, className, testId, label }: {
  status: PgpVerified;
  from: string | null;
  /** Text in place of the status's own (several files' statuses summed up). */
  label?: ReactNode;
  /** Where the sender's key came from (WKD or a key server), shown with a good signature. */
  source?: KeySource | null;
  className?: string;
  testId?: string;
}) {
  const t = useTranslations("reader.pgp");
  return (
    <div
      data-testid={testId}
      data-status={status}
      className={cn(
        "rounded-lg border p-3 flex items-center gap-2",
        status === "valid"
          ? "border-green-200 bg-green-50 dark:border-green-800 dark:bg-green-950"
          : status === "invalid"
          ? "border-red-200 bg-red-50 dark:border-red-800 dark:bg-red-950"
          : "border-border bg-muted",
        className,
      )}
    >
      {status === "valid" ? (
        <ShieldCheck className="size-4 text-green-600 dark:text-green-400 shrink-0" />
      ) : status === "invalid" ? (
        <ShieldOff className="size-4 text-red-600 dark:text-red-400 shrink-0" />
      ) : (
        <ShieldAlert className="size-4 text-muted-foreground shrink-0" />
      )}
      <span className="text-xs font-medium">
        {label !== undefined
          ? label
          : status === "valid"
          ? <>
              {t("signedBy", { address: from ?? t("unknownSigner") })}
              <PgpKeySourceNote source={source} />
            </>
          : status === "invalid"
          ? t("invalidSignature")
          : status === "no_key"
          ? t("noKey")
          : status === "unsigned"
          ? t("notSigned")
          : t("verifying")}
      </span>
    </div>
  );
}

/** The passphrase box for encrypted mail: one decrypt for every encrypted part and file. */
export function PgpDecryptBox({ label, hasKeys, decrypting, error, onDecrypt }: {
  label: string;
  hasKeys: boolean;
  decrypting: boolean;
  error: boolean;
  onDecrypt: (passphrase: string) => void;
}) {
  const t = useTranslations("reader.pgp");
  const [passphrase, setPassphrase] = useState("");
  const decrypt = () => {
    if (passphrase && !decrypting) onDecrypt(passphrase);
  };
  return (
    <div className="m-4 rounded-lg border border-blue-200 bg-blue-50 dark:border-blue-800 dark:bg-blue-950 p-4" data-testid="inline-pgp-decrypt">
      <div className="flex items-center gap-2 mb-2">
        <Lock className="size-4 text-blue-600 dark:text-blue-400" />
        <span className="text-sm font-medium text-blue-800 dark:text-blue-200">{label}</span>
      </div>
      {hasKeys ? (
        <div className="flex items-center gap-2 mt-3">
          <input
            type="password"
            placeholder={t("passphrase")}
            aria-label={t("passphrase")}
            value={passphrase}
            onChange={(e) => setPassphrase(e.target.value)}
            onKeyDown={(e) => { if (e.key === "Enter") decrypt(); }}
            className="rounded-md border border-border bg-background px-3 py-1.5 text-sm focus:border-primary focus:outline-none focus:ring-1 focus:ring-primary"
          />
          <button
            type="button"
            onClick={decrypt}
            disabled={!passphrase || decrypting}
            className="inline-flex items-center gap-1.5 rounded-md bg-primary px-3 py-1.5 text-sm font-medium text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition-colors"
          >
            {decrypting && <Loader2 className="size-3.5 animate-spin" />}
            {t("decrypt")}
          </button>
        </div>
      ) : (
        <p className="text-xs text-blue-700 dark:text-blue-300 mt-1">{t("noKeys")}</p>
      )}
      {error && <p className="text-xs text-red-700 dark:text-red-300 mt-2" role="alert">{t("decryptFailed")}</p>}
    </div>
  );
}

/** A decrypted file's own signature status, on its chip. */
function FileStatus({ status }: { status: PgpVerified }) {
  const t = useTranslations("reader.pgp");
  const Icon = status === "valid" ? ShieldCheck : status === "invalid" ? ShieldOff : ShieldAlert;
  return (
    <span
      data-testid="pgp-file-status"
      data-status={status}
      className={cn(
        "inline-flex items-center gap-1 rounded px-1 font-medium",
        status === "valid" ? "bg-green-50 text-green-700 dark:bg-green-950 dark:text-green-300"
          : status === "invalid" ? "bg-red-50 text-red-700 dark:bg-red-950 dark:text-red-300"
          : "text-muted-foreground",
      )}
    >
      <Icon className="size-3 shrink-0" />
      {status === "valid" ? t("fileSigned")
        : status === "invalid" ? t("invalidSignature")
        : status === "no_key" ? t("fileNoKey")
        : t("notSigned")}
    </span>
  );
}

const WORST: PgpVerified[] = ["invalid", "no_key", "unsigned", "idle", "valid"];

/**
 * The files' statuses summed up: "Signed by" only when every file has a
 * good signature, none when no file is signed, else the worst status with
 * how many of them are signed.
 */
export function filesSummary(statuses: PgpVerified[]): { status: PgpVerified; signed: number; total: number } | null {
  if (statuses.length === 0 || statuses.every((s) => s === "unsigned")) return null;
  const status = WORST.find((w) => statuses.includes(w)) ?? "unsigned";
  return { status, signed: statuses.filter((s) => s === "valid").length, total: statuses.length };
}

type Decrypted = { text: string; verified: PgpVerified };
type DecryptedFile = MimeFile & { verified: PgpVerified };
/** An attachment found to be encrypted, with its data (null when it could not be fetched to look). */
type EncryptedFile = { att: AttachmentMeta; bytes: Uint8Array | null };

function attachmentsPath(message: Pick<MessageDetail, "folder_id" | "uid">): string {
  return `/messages/${encodeURIComponent(message.folder_id)}/${message.uid}/attachments`;
}

/**
 * The attachments that hold an encrypted message, told from their data
 * (armor type or first packet), so a detached signature (`.asc`, `.gpg`)
 * or a public key sent along is never offered for decryption. Undefined
 * while looking. One that cannot be fetched is offered: decrypting it says.
 */
function useEncryptedFiles(
  message: Pick<MessageDetail, "folder_id" | "uid">,
  files: AttachmentMeta[],
): EncryptedFile[] | undefined {
  const [found, setFound] = useState<{ files: AttachmentMeta[]; encrypted: EncryptedFile[] } | null>(null);
  const base = attachmentsPath(message);
  useEffect(() => {
    let live = true;
    if (files.length === 0) return;
    void Promise.all(
      files.map(async (att): Promise<EncryptedFile | null> => {
        try {
          const { bytes } = await apiBytes(`${base}/${encodeURIComponent(att.id)}`);
          const data = new Uint8Array(bytes);
          return pgpDataKind(data) === "encrypted" ? { att, bytes: data } : null;
        } catch {
          return { att, bytes: null };
        }
      }),
    ).then((all) => {
      if (live) setFound({ files, encrypted: all.filter((f): f is EncryptedFile => f !== null) });
    });
    return () => { live = false; };
  }, [base, files]);
  if (files.length === 0) return [];
  return found?.files === files ? found.encrypted : undefined;
}

function Text({ text, muted }: { text: string; muted?: boolean }) {
  return (
    <pre className={cn("whitespace-pre-wrap break-words text-sm leading-relaxed", muted ? "text-muted-foreground" : "text-foreground")}>
      <LinkifiedText text={text} />
    </pre>
  );
}

/**
 * The sender's public key, looked up as for PGP/MIME (WKD, then the key
 * servers): undefined while looking, null when there is none.
 */
function useSenderKey(from: string | null): { key: string; source: KeySource } | null | undefined {
  const [found, setFound] = useState<{ from: string | null; key: { key: string; source: KeySource } | null } | null>(null);
  useEffect(() => {
    let live = true;
    if (!from) return;
    lookupPublicKey(from)
      .then((r) => { if (live) setFound({ from, key: r }); })
      .catch(() => { if (live) setFound({ from, key: null }); });
    return () => { live = false; };
  }, [from]);
  if (!from) return null;
  return found?.from === from ? found.key : undefined;
}

/**
 * A message with inline PGP: armored blocks in its text, or files encrypted
 * one by one. Signed blocks are checked against the sender's key and
 * encrypted ones decrypted with the user's. When only part of the text is
 * signed or encrypted, each block is framed with its own status and the
 * text around it is marked as neither, so it never passes for signed.
 * `body`: the message as usual, for one that only has encrypted files.
 */
export function InlinePgpView({ message, source, files, body }: {
  message: MessageDetail;
  source: string | null;
  files: AttachmentMeta[];
  body: ReactNode;
}) {
  const t = useTranslations("reader.pgp");
  const { data: pgpKeys } = usePgpKeys();
  const segments = useMemo<InlineSegment[]>(() => (source ? splitInlinePgp(source) : []), [source]);
  const sender = useSenderKey(message.from_address ?? null);
  const senderKey = sender === undefined ? undefined : sender?.key ?? null;
  const keySource = sender?.source ?? null;
  const [verified, setVerified] = useState<Record<number, Decrypted>>({});
  const [decrypted, setDecrypted] = useState<Record<number, Decrypted> | null>(null);
  const [decryptedFiles, setDecryptedFiles] = useState<DecryptedFile[]>([]);
  // Parts and files the key did not open (encrypted for someone else, damaged).
  const [failedParts, setFailedParts] = useState<Set<number>>(new Set());
  const [failedFiles, setFailedFiles] = useState<string[]>([]);
  const encryptedFiles = useEncryptedFiles(message, files);
  const [decrypting, setDecrypting] = useState(false);
  const [failed, setFailed] = useState(false);

  // Signed blocks: checked once the sender's key is looked up.
  useEffect(() => {
    if (senderKey === undefined) return;
    let live = true;
    segments.forEach((s, i) => {
      if (s.kind !== "signed") return;
      verifyCleartext({ armored: s.armored, publicKeyArmored: senderKey ?? undefined })
        .then((r) => { if (live) setVerified((v) => ({ ...v, [i]: r })); })
        .catch(() => { if (live) setVerified((v) => ({ ...v, [i]: { text: s.armored, verified: "invalid" } })); });
    });
    return () => { live = false; };
  }, [segments, senderKey]);

  const encryptedCount = segments.filter((s) => s.kind === "encrypted").length;
  const fileCount = encryptedFiles?.length ?? 0;
  const needsDecrypt = (encryptedCount > 0 || fileCount > 0) && decrypted === null;

  async function handleDecrypt(passphrase: string) {
    if (!pgpKeys?.length) return;
    setDecrypting(true);
    setFailed(false);
    const senderPublicKeyArmored = senderKey ?? undefined;
    try {
      const records = await Promise.all(pgpKeys.map((k) => apiGet<PgpKeyRecord>(`/pgp/keys/${k.id}`)));
      // The first of the user's keys that opens it (one passphrase for all).
      const attempt = async <T,>(run: (privateKeyArmored: string) => Promise<T>): Promise<T> => {
        let last: unknown = null;
        for (const r of records) {
          try {
            return await run(r.private_key_enc);
          } catch (e) {
            last = e;
          }
        }
        throw last ?? new Error("no key");
      };
      // Each part and file on its own: one the key does not open (a file
      // encrypted for someone else) leaves the others readable.
      let opened = 0;
      const texts: Record<number, Decrypted> = {};
      const partsFailed = new Set<number>();
      for (const [i, s] of segments.entries()) {
        if (s.kind !== "encrypted") continue;
        try {
          texts[i] = await attempt((privateKeyArmored) =>
            decryptInline({ privateKeyArmored, passphrase, armored: s.armored, senderPublicKeyArmored }),
          );
          opened += 1;
        } catch (e) {
          console.warn("Inline PGP part not decrypted:", e);
          partsFailed.add(i);
        }
      }
      const out: DecryptedFile[] = [];
      const filesFailed: string[] = [];
      for (const { att, bytes } of encryptedFiles ?? []) {
        const name = att.filename ?? "attachment.pgp";
        try {
          const data = bytes ?? new Uint8Array((await apiBytes(`${attachmentsPath(message)}/${encodeURIComponent(att.id)}`)).bytes);
          const file = await attempt(async (privateKeyArmored) => {
            const f = await decryptFile({ privateKeyArmored, passphrase, data, filename: name, senderPublicKeyArmored });
            if (!f) throw new Error("not an encrypted message");
            return f;
          });
          out.push(file);
          opened += 1;
        } catch (e) {
          console.warn("Inline PGP file not decrypted:", e);
          filesFailed.push(name);
        }
      }
      // Nothing opened: the passphrase, or none of it is for this key.
      if (opened === 0) {
        setFailed(true);
        return;
      }
      setDecrypted(texts);
      setFailedParts(partsFailed);
      setDecryptedFiles(out);
      setFailedFiles(filesFailed);
    } catch (e) {
      console.error("Inline PGP decrypt failed:", e);
      setFailed(true);
    } finally {
      setDecrypting(false);
    }
  }

  const shown = segments.filter((s) => s.kind !== "text" || !isBlank(s.text));
  // The whole text is one block: its status as for PGP/MIME, the text plain.
  const whole = shown.length === 1 && shown[0].kind !== "text";
  const statusOf = (i: number): PgpVerified => {
    const s = segments[i];
    if (s.kind === "signed") return verified[i]?.verified ?? "idle";
    return decrypted?.[i]?.verified ?? "idle";
  };

  const decryptBox = needsDecrypt && (
    <PgpDecryptBox
      label={encryptedCount > 0 ? t(whole ? "encrypted" : "encryptedParts") : t("encryptedFiles", { count: fileCount })}
      hasKeys={!!pgpKeys?.length}
      // Not before the attachments are looked at: they would be left out.
      decrypting={decrypting || encryptedFiles === undefined}
      error={failed}
      onDecrypt={handleDecrypt}
    />
  );
  const summary = filesSummary(decryptedFiles.map((f) => f.verified));
  // Files have their own signatures: a status for each, and the text's
  // status (above the text) never stands for them.
  const decryptedFileList = (decryptedFiles.length > 0 || failedFiles.length > 0) && (
    <div data-testid="inline-pgp-files">
      <div className="mx-4 mt-4 text-xs text-muted-foreground">{t("decryptedFiles")}</div>
      {summary && (
        <PgpStatusLine
          status={summary.status}
          from={message.from_address ?? null}
          source={keySource}
          className="mx-4 mt-2"
          testId="inline-pgp-files-status"
          label={summary.status === "valid" ? undefined : t("filesSigned", { signed: summary.signed, total: summary.total })}
        />
      )}
      {decryptedFiles.length > 0 && (
        <LocalFiles files={decryptedFiles} testId="pgp-attachments" badge={(i) => <FileStatus status={decryptedFiles[i].verified} />} />
      )}
      {failedFiles.length > 0 && (
        <ul className="flex flex-wrap gap-2 border-b border-border px-4 py-2" data-testid="inline-pgp-files-failed">
          {failedFiles.map((name, i) => (
            <li key={i} className="inline-flex items-center gap-1.5 rounded-md border border-dashed border-border px-2.5 py-1 text-xs text-muted-foreground">
              <ShieldAlert className="size-3.5 shrink-0" />
              <span className="max-w-[200px] truncate">{name}</span>
              <span>{t("fileFailed")}</span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
  const partFailed = (
    <div className="flex items-center gap-2 border-b border-border bg-muted p-3 text-xs font-medium" data-testid="inline-pgp-part-failed">
      <ShieldAlert className="size-4 shrink-0 text-muted-foreground" />
      {t("partFailed")}
    </div>
  );

  if (segments.length === 0) {
    return (
      <>
        {decryptBox}
        {decryptedFileList}
        {body}
      </>
    );
  }

  if (whole) {
    const i = segments.indexOf(shown[0]);
    const s = shown[0];
    const content = s.kind === "signed" ? verified[i]?.text : decrypted?.[i]?.text;
    const status = statusOf(i);
    return (
      <div data-testid="inline-pgp" data-layout="whole">
        {decryptBox}
        {failedParts.has(i) ? (
          <div className="mx-4 mt-4 overflow-hidden rounded-lg border">{partFailed}</div>
        ) : (s.kind === "signed" || (decrypted && status !== "unsigned")) && (
          <PgpStatusLine status={status} from={message.from_address ?? null} source={keySource} className="mx-4 mt-4" testId="inline-pgp-status" />
        )}
        {content !== undefined && (
          <div className="p-4" data-testid="inline-pgp-block" data-kind={s.kind}>
            <Text text={content} />
          </div>
        )}
        {decryptedFileList}
      </div>
    );
  }

  return (
    <div data-testid="inline-pgp" data-layout="parts">
      {decryptBox}
      {decryptedFileList}
      <div className="space-y-3 p-4">
        {segments.map((s, i) => {
          if (s.kind === "text") {
            if (isBlank(s.text)) return null;
            return (
              <div key={i} data-testid="inline-pgp-unprotected" className="rounded-lg border border-dashed border-border px-3 py-2">
                <div className="mb-1 flex items-center gap-1.5 text-xs text-muted-foreground">
                  <LockOpen className="size-3.5 shrink-0" />
                  {t("notProtected")}
                </div>
                <Text text={s.text.replace(/^\n+|\n+$/g, "")} muted />
              </div>
            );
          }
          const status = statusOf(i);
          const content = s.kind === "signed" ? verified[i]?.text : decrypted?.[i]?.text;
          return (
            <div
              key={i}
              data-testid="inline-pgp-block"
              data-kind={s.kind}
              data-status={status}
              className={cn(
                "overflow-hidden rounded-lg border-2",
                status === "valid" ? "border-green-300 dark:border-green-800"
                  : status === "invalid" ? "border-red-300 dark:border-red-800"
                  : s.kind === "encrypted" ? "border-blue-200 dark:border-blue-800"
                  : "border-border",
              )}
            >
              {failedParts.has(i) ? (
                partFailed
              ) : s.kind === "signed" || (decrypted && status !== "unsigned") ? (
                <PgpStatusLine status={status} from={message.from_address ?? null} source={keySource} className="rounded-none border-0 border-b" />
              ) : (
                <div className="flex items-center gap-2 border-b border-border bg-blue-50 p-3 text-xs font-medium dark:bg-blue-950">
                  <Lock className="size-4 shrink-0 text-blue-600 dark:text-blue-400" />
                  {decrypted ? t("decryptedPart") : t("encryptedPart")}
                </div>
              )}
              {content !== undefined && (
                <div className="px-3 py-2">
                  <Text text={content} />
                </div>
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}
