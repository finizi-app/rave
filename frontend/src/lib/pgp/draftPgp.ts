/** A draft's OpenPGP choice, kept in its copy in Drafts as the X-Rave-Pgp header. */

/** A draft's OpenPGP choice: sign or encrypt, PGP/MIME or inline. */
export type DraftPgp = { mode: "sign" | "encrypt"; inline: boolean };

/** The draft's X-Rave-Pgp header ("encrypt inline", "sign", ...) read back. */
export function parseDraftPgp(value: string | null | undefined): DraftPgp | null {
  const m = /^\s*(sign|encrypt)(\s+inline)?\s*$/i.exec(value ?? "");
  return m ? { mode: m[1].toLowerCase() as DraftPgp["mode"], inline: !!m[2] } : null;
}

/** The X-Rave-Pgp value for a draft (null: no OpenPGP). */
export function draftPgpValue(mode: "off" | "sign" | "encrypt", inline: boolean): string | null {
  return mode === "off" ? null : inline ? `${mode} inline` : mode;
}
