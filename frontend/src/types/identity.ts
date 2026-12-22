export interface Identity {
  id: number;
  display_name: string;
  email: string;
  signature_html: string;
  is_default: boolean;
  created_at: string;
  updated_at: string;
  /** The connected account (Settings → Accounts) this identity belongs to; null: an address of the mailbox here. */
  account_id?: number | null;
  /** Reply-To for mail sent as this identity ("" = none). */
  reply_to?: string;
  /** How mail from this identity is sent; null: Rave's default server. Never holds a password. */
  smtp?: IdentitySmtp | null;
  /** A shared mailbox's address the user may send as (kept by the server: not editable or deletable). */
  shared_mailbox_id?: number | null;
}

export type IdentitySmtpMode = "default" | "account" | "custom";

export interface IdentitySmtp {
  mode: Exclude<IdentitySmtpMode, "default">;
  account_id: number | null;
  host: string;
  port: number;
  security: "tls" | "starttls";
  username: string;
  has_password: boolean;
}

/** What the Send through form saves; a missing password keeps the stored one. */
export interface IdentitySmtpInput {
  mode: IdentitySmtpMode;
  account_id?: number | null;
  host?: string;
  port?: number;
  security?: "tls" | "starttls";
  username?: string;
  password?: string;
}

export interface CreateIdentityRequest {
  email: string;
  display_name?: string;
  signature_html?: string;
  is_default?: boolean;
  account_id?: number | null;
  reply_to?: string;
}

export interface UpdateIdentityRequest {
  email?: string;
  /** Where its mail arrives: a connected account, or null for the mailbox. Missing: unchanged. */
  account_id?: number | null;
  display_name?: string;
  signature_html?: string;
  is_default?: boolean;
  reply_to?: string;
}
