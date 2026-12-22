/** A user as GET /api/admin/users lists them (times are Unix seconds). */
export interface AdminUser {
  login: string;
  isAdmin: boolean;
  disabled: boolean;
  disabledAt: number | null;
  createdAt: number | null;
  createdBy: string | null;
  lastLoginAt: number | null;
  mustChangePassword: boolean;
  /** Bytes of Rave's own data for the user; null when they have none yet. */
  dataBytes: number | null;
  /** Two-step verification (authenticator app, or a passkey for two-step or
   *  passwordless sign-in) enrolled; null when it could not be read. */
  twoStep: boolean | null;
  /** Bytes of their Files (versions and the trash too; part of dataBytes); null when Files are off. */
  filesBytes?: number | null;
  /** Their own Files quota in MB (0: none); null: the server's (`filesQuotaMb`). */
  filesQuotaMb?: number | null;
  /** How many single sign-on providers the account is linked to. */
  ssoLinks?: number;
  /** An SSO invitation for this login is waiting to be accepted. */
  invitePending?: boolean;
  /** Deleted at this time: sign-in off, mail kept until `purgeAt`. */
  deletionPendingAt?: number | null;
  purgeAt?: number | null;
}

/** GET /api/admin/users/{login}/sso-links: one linked provider. */
export interface AdminSsoLink {
  providerId: string;
  displayName: string;
  /** The provider account's email, when the provider sent one. */
  email: string | null;
}

/** An SSO provider an administrator can choose for an invitation. */
export interface InviteProvider {
  id: string;
  displayName: string;
}

/** GET /api/admin/users. */
export interface AdminUsers {
  users: AdminUser[];
  /** Only SSO sign-in is allowed on this server (the stored policy, unless overridden). */
  ssoOnly?: boolean;
  /** SSO invitations can be created and completed on this server. */
  inviteAvailable?: boolean;
  /** Providers that can complete an invitation (they send a verified email). */
  inviteProviders?: InviteProvider[];
  /** The server reaches the mailboxes (doveadm API): export and delete are offered. */
  mailAccess?: boolean;
  /** Days a deleted user's mail is kept (USER_DELETE_GRACE_DAYS). */
  deleteGraceDays?: number;
  /** Files are on (FILES_ENABLED). */
  filesEnabled?: boolean;
  /** The Files quota of users without their own, MB (0: none). */
  filesQuotaMb?: number;
}

/** POST /api/admin/users/{login}/export: a one-time link to the download. */
export interface ExportTicket {
  token: string;
  fileName: string;
}

/** One entry of GET /api/admin/log. */
export interface AdminLogEntry {
  id: number;
  at: number;
  admin: string;
  action: string;
  target: string | null;
  detail: string | null;
}

/** A one-time password, returned once by add and reset. */
export interface OneTimePassword {
  login: string;
  password: string;
}

/** A pending SSO invitation (GET /api/admin/invitations). */
export interface SsoInvitation {
  id: string;
  login: string;
  /** The provider the administrator chose: only this one can complete it. */
  providerId: string;
  providerName?: string | null;
  createdBy: string;
  createdAt: number;
  expiresAt: number;
  lastSentAt: number | null;
  expired: boolean;
  /** The invitation added this login to the user directory. */
  createdUser?: boolean;
}

/** POST /api/admin/invitations and its resend. `sent` false: share `inviteUrl` securely. */
export interface InvitationResult {
  invitation: SsoInvitation;
  sent: boolean;
  inviteUrl: string;
}
