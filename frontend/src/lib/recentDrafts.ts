/**
 * The last content saved for each draft in this tab. Saving a draft replaces it
 * on the mail server, which takes a moment; reopening it right after closing
 * would otherwise load the previous version. In memory only.
 */
export interface RecentDraft {
  to: string;
  cc: string;
  bcc: string;
  subject: string;
  body: string;
  isHtml: boolean;
  /** OpenPGP as saved (X-Rave-Pgp value, null: off). */
  pgp?: string | null;
  savedAt: number;
}

const recent = new Map<string, RecentDraft>();

/** How long the local copy wins over what the server returns. */
const FRESH_MS = 5 * 60_000;

export function rememberDraft(uuid: string, draft: Omit<RecentDraft, "savedAt">): void {
  recent.set(uuid, { ...draft, savedAt: Date.now() });
}

/** The local copy of a draft if it was saved here in the last few minutes. */
export function recallDraft(uuid: string): RecentDraft | null {
  const d = recent.get(uuid);
  if (!d) return null;
  if (Date.now() - d.savedAt > FRESH_MS) {
    recent.delete(uuid);
    return null;
  }
  return d;
}

export function forgetDraft(uuid: string): void {
  recent.delete(uuid);
}
