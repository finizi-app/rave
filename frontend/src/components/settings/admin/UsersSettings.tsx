"use client";

import { useState } from "react";
import { Download, HardDrive, KeyRound, Link2Off, Loader2, MoreHorizontal, ShieldAlert, ShieldOff, ShieldX, Trash2, UserCheck, UserPlus, UserX } from "lucide-react";
import { toast } from "sonner";
import { ApiRequestError, errorMessage } from "@/lib/apiErrors";
import {
  useAddUser,
  useAdminInvitations,
  useAdminLog,
  useAdminUsers,
  useDeleteUser,
  useExportUser,
  useInviteUser,
  usePurgeUser,
  useResetPassword,
  useResetTwoStep,
  useResendInvitation,
  useRestoreUser,
  useRevokeInvitation,
  useSetFilesQuota,
  useSetUserDisabled,
} from "@/hooks/useAdmin";
import { useMfaStatus } from "@/hooks/useMfa";
import { useAuthStore } from "@/stores/useAuthStore";
import { useUiStore } from "@/stores/useUiStore";
import { Button } from "@/components/ui/button";
import { useTranslations } from "@/lib/i18n";
import type { AdminUser, OneTimePassword, SsoInvitation } from "@/types/admin";
import { formatAgo, formatDate, formatDateTime, formatSize } from "../format";
import { SettingsCard, SettingsLoading, SettingsPage, SettingsSection, StatusBadge } from "../SettingsUi";
import { AddUserDialog, DeleteUserDialog, FilesQuotaDialog, InvitationSentDialog, OneTimePasswordDialog, ReauthDialog, SsoLinksDialog } from "./AdminDialogs";
import { SharedMailboxes } from "./SharedMailboxes";
import { choose, confirmDialog } from "@/components/shared/ConfirmDialog";
import { PointMenu, type PointMenuItem } from "@/components/shared/PointMenu";

/** Log actions (as the server writes them) with a text of their own; others are shown as they come. */
const ACTIONS = {
  add_user: "addUser",
  invite_user: "inviteUser",
  accept_invitation: "acceptInvitation",
  resend_invitation: "resendInvitation",
  revoke_invitation: "revokeInvitation",
  reset_password: "resetPassword",
  disable_user: "disableUser",
  enable_user: "enableUser",
  delete_user: "deleteUser",
  export_user: "exportUser",
  restore_user: "restoreUser",
  purge_user: "purgeUser",
  reset_two_step: "resetTwoStep",
  set_files_quota: "setFilesQuota",
  add_sso_provider: "addSsoProvider",
  update_sso_provider: "updateSsoProvider",
  delete_sso_provider: "deleteSsoProvider",
  remove_sso_link: "removeSsoLink",
  add_shared_mailbox: "addSharedMailbox",
  rename_shared_mailbox: "renameSharedMailbox",
  delete_shared_mailbox: "deleteSharedMailbox",
  set_shared_member: "setSharedMember",
  remove_shared_member: "removeSharedMember",
  shared_mailbox_accounts: "sharedMailboxAccounts",
  enable_sso_only: "enableSsoOnly",
  disable_sso_only: "disableSsoOnly",
} as const;

/**
 * Administration → Users: the mail server's users (through the server's user
 * directory), adding them with a one-time password, resetting a password,
 * disabling and enabling, exporting a mailbox, deleting (the mail kept for a
 * grace period, with Restore and Delete now under "Pending deletion"), and
 * the administrators' log. Administrators cannot act on themselves or each
 * other here (the command line can), except to export.
 */
/** "5 min ago" within the last week, then only the date (the time is in the title). */
function shortAgo(unix: number): string {
  return Date.now() / 1000 - unix < 7 * 86400 ? formatAgo(unix) : formatDate(unix);
}

export function UsersSettings() {
  const t = useTranslations("settings.admin");
  const tc = useTranslations("common");
  const me = useAuthStore((s) => s.accounts.find((a) => a.id === s.activeAccountId)?.email ?? "").toLowerCase();
  const setSettingsTab = useUiStore((s) => s.setSettingsTab);
  const users = useAdminUsers();
  const log = useAdminLog();
  const invitationsQuery = useAdminInvitations();
  const { data: mfa } = useMfaStatus();
  const add = useAddUser();
  const invite = useInviteUser();
  const resendInvite = useResendInvitation();
  const revokeInvite = useRevokeInvitation();
  const reset = useResetPassword();
  const resetTwoStep = useResetTwoStep();
  const setDisabled = useSetUserDisabled();
  const exportUser = useExportUser();
  const deleteUser = useDeleteUser();
  const restoreUser = useRestoreUser();
  const purgeUser = usePurgeUser();
  const [deleting, setDeleting] = useState<{ login: string; now: boolean } | null>(null);
  const [adding, setAdding] = useState(false);
  const [inviting, setInviting] = useState<{ login: string } | null>(null);
  const [oneTime, setOneTime] = useState<OneTimePassword | null>(null);
  const [inviteResult, setInviteResult] = useState<{ login: string; sent: boolean; inviteUrl: string } | null>(null);
  const [busyLogin, setBusyLogin] = useState<string | null>(null);
  const [menu, setMenu] = useState<{ user: AdminUser; at: { x: number; y: number }; from: HTMLElement } | null>(null);
  const [busyInvitation, setBusyInvitation] = useState<string | null>(null);
  const setFilesQuota = useSetFilesQuota();
  const [quotaFor, setQuotaFor] = useState<AdminUser | null>(null);
  const [ssoLinksFor, setSsoLinksFor] = useState<string | null>(null);

  const ssoOnly = users.data?.ssoOnly ?? false;
  const inviteProviders = users.data?.inviteProviders ?? [];
  const inviteAvailable =
    (users.data?.inviteAvailable ?? inviteProviders.length > 0) && inviteProviders.length > 0;
  const invitations = invitationsQuery.data?.invitations ?? [];

  async function addUser(login: string) {
    const otp = await add.mutateAsync(login);
    setAdding(false);
    setOneTime(otp);
  }

  async function inviteUser(login: string, providerId?: string) {
    const result = await invite.mutateAsync({ login, providerId: providerId ?? inviteProviders[0]?.id ?? "" });
    setInviting(null);
    setInviteResult({ login: result.invitation.login, sent: result.sent, inviteUrl: result.inviteUrl });
  }

  async function resendInvitation(i: SsoInvitation) {
    setBusyInvitation(i.id);
    try {
      const result = await resendInvite.mutateAsync(i.id);
      setInviteResult({ login: result.invitation.login, sent: result.sent, inviteUrl: result.inviteUrl });
    } catch (err) {
      toast.error(errorMessage(err));
    } finally {
      setBusyInvitation(null);
    }
  }

  async function revokeInvitation(i: SsoInvitation) {
    let removeUser = false;
    if (i.createdUser) {
      const choice = await choose<boolean>({
        message: t("confirmRevokeInvitationRemove", { login: i.login }),
        choices: [
          { value: false, label: t("revokeInvitation") },
          { value: true, label: t("revokeAndRemoveUser"), destructive: true },
        ],
      });
      if (choice == null) return;
      removeUser = choice;
    } else if (!(await confirmDialog({ message: t("confirmRevokeInvitation", { login: i.login }), confirmLabel: t("revokeInvitation"), destructive: true }))) {
      return;
    }
    setBusyInvitation(i.id);
    try {
      const result = await revokeInvite.mutateAsync({ id: i.id, removeUser });
      if (removeUser && !result.userRemoved && result.userKept) {
        // The server keeps an account that has been used since it was invited.
        toast.warning(
          result.userKept === "used"
            ? t("invitationRevokedUserKept", { login: i.login })
            : t("invitationRevokedUserKeptUnchecked", { login: i.login }),
        );
      } else {
        toast.success(
          result.userRemoved
            ? t("invitationRevokedUserRemoved", { login: i.login })
            : t("invitationRevoked", { login: i.login }),
        );
      }
    } catch (err) {
      toast.error(errorMessage(err));
    } finally {
      setBusyInvitation(null);
    }
  }

  async function resetPassword(u: AdminUser) {
    if (!(await confirmDialog({ message: t("confirmReset", { login: u.login }), confirmLabel: t("resetPassword"), destructive: true }))) return;
    setBusyLogin(u.login);
    try {
      setOneTime(await reset.mutateAsync(u.login));
    } catch (err) {
      toast.error(errorMessage(err));
    } finally {
      setBusyLogin(null);
    }
  }

  async function removeTwoStep(u: AdminUser) {
    if (!(await confirmDialog({ message: t("confirmResetTwoStep", { login: u.login }), confirmLabel: t("resetTwoStep"), destructive: true }))) return;
    setBusyLogin(u.login);
    try {
      await resetTwoStep.mutateAsync(u.login);
      toast.success(t("twoStepResetToast", { login: u.login }));
    } catch (err) {
      toast.error(errorMessage(err));
    } finally {
      setBusyLogin(null);
    }
  }

  async function toggleDisabled(u: AdminUser) {
    const disable = !u.disabled;
    const ok = await confirmDialog({
      message: t(disable ? "confirmDisable" : "confirmEnable", { login: u.login }),
      confirmLabel: t(disable ? "disable" : "enable"),
      destructive: disable,
    });
    if (!ok) return;
    setBusyLogin(u.login);
    try {
      await setDisabled.mutateAsync({ login: u.login, disabled: disable });
      toast.success(t(disable ? "disabledToast" : "enabledToast", { login: u.login }));
    } catch (err) {
      toast.error(errorMessage(err));
    } finally {
      setBusyLogin(null);
    }
  }

  async function exportMailbox(u: AdminUser) {
    setBusyLogin(u.login);
    try {
      await exportUser.mutateAsync(u.login);
      toast.success(t("exportStarted", { login: u.login }));
    } catch (err) {
      toast.error(errorMessage(err));
    } finally {
      setBusyLogin(null);
    }
  }

  async function restore(u: AdminUser) {
    if (!(await confirmDialog({ message: t("confirmRestore", { login: u.login }), confirmLabel: t("restore") }))) return;
    setBusyLogin(u.login);
    try {
      await restoreUser.mutateAsync(u.login);
      toast.success(t("restoredToast", { login: u.login }));
    } catch (err) {
      toast.error(errorMessage(err));
    } finally {
      setBusyLogin(null);
    }
  }

  /** Errors stay in the dialog (it shows them); success closes it. */
  async function confirmDelete() {
    if (!deleting) return;
    const { login, now } = deleting;
    if (now) {
      await purgeUser.mutateAsync(login);
      toast.success(t("purgedToast", { login }));
    } else {
      const r = await deleteUser.mutateAsync(login);
      toast.success(t("deletedToast", { login, date: formatDate(r.purgeAt) }));
    }
    setDeleting(null);
  }

  const mailAccess = users.data?.mailAccess ?? false;
  const graceDays = users.data?.deleteGraceDays ?? 30;
  const filesEnabled = users.data?.filesEnabled ?? false;
  const serverQuotaMb = users.data?.filesQuotaMb ?? 0;
  // A quota in MB as text: "5 GB", "No limit".
  const quotaText = (mb: number) => (mb === 0 ? t("filesNoLimit") : formatSize(mb * 1024 * 1024));
  const all = users.data?.users ?? [];
  const active = all.filter((u) => u.deletionPendingAt == null);
  const pending = all.filter((u) => u.deletionPendingAt != null);

  const actionLabel = (action: string) =>
    action in ACTIONS ? t(`actions.${ACTIONS[action as keyof typeof ACTIONS]}`) : action;

  // RAVE_ADMIN_REQUIRE_2FA: the server answers nothing until the
  // administrator has an authenticator app or a passkey.
  const twoStepRequired = [users.error, log.error].some(
    (e) => e instanceof ApiRequestError && e.code === "ADMIN_2FA_REQUIRED",
  );
  // The row's actions, in one menu so a row stays one line.
  const rowActions = (u: AdminUser): PointMenuItem[] => {
    const protectedUser = u.isAdmin || u.login === me;
    const items: PointMenuItem[] = [];
    if (filesEnabled) items.push({ key: "quota", label: t("filesQuota"), icon: <HardDrive className="size-4" />, onSelect: () => setQuotaFor(u) });
    if (mailAccess) items.push({ key: "export", label: t("export"), icon: <Download className="size-4" />, onSelect: () => void exportMailbox(u) });
    if (protectedUser) return items;
    // The server only invites accounts that never signed in and have no data;
    // the others link SSO themselves from Settings → Security.
    const neverUsed = !u.lastLoginAt && u.dataBytes == null;
    if (inviteAvailable && !u.disabled && neverUsed) items.push({ key: "invite", label: t("inviteUser"), icon: <UserPlus className="size-4" />, onSelect: () => setInviting({ login: u.login }) });
    if (!ssoOnly) items.push({ key: "reset", label: t("resetPassword"), icon: <KeyRound className="size-4" />, onSelect: () => void resetPassword(u) });
    if (u.twoStep) items.push({ key: "two-step", label: t("resetTwoStep"), icon: <ShieldOff className="size-4" />, onSelect: () => void removeTwoStep(u) });
    if ((u.ssoLinks ?? 0) > 0) items.push({ key: "sso-links", label: t("ssoLinks"), icon: <Link2Off className="size-4" />, onSelect: () => setSsoLinksFor(u.login) });
    items.push(
      u.disabled
        ? { key: "enable", label: t("enable"), icon: <UserCheck className="size-4" />, onSelect: () => void toggleDisabled(u) }
        : { key: "disable", label: t("disable"), icon: <UserX className="size-4" />, onSelect: () => void toggleDisabled(u), destructive: true },
    );
    if (mailAccess) {
      items.push({ key: "delete", label: t("delete"), icon: <Trash2 className="size-4" />, onSelect: () => setDeleting({ login: u.login, now: false }), destructive: true });
    }
    return items;
  };

  if (twoStepRequired) {
    return (
      <SettingsPage title={t("title")} description={t("description")}>
        <div role="alert" className="flex flex-wrap items-start gap-3 rounded-lg border border-destructive/30 bg-destructive/10 p-4">
          <ShieldX className="mt-0.5 size-4 shrink-0 text-destructive" />
          <div className="min-w-48 flex-1 text-sm">
            <div className="font-medium">{t("twoStepRequiredTitle")}</div>
            <p className="mt-0.5 text-xs text-muted-foreground">{t("twoStepRequiredDescription")}</p>
          </div>
          <Button variant="outline" size="sm" onClick={() => setSettingsTab("security")}>
            {t("twoStepRequiredOpen")}
          </Button>
        </div>
      </SettingsPage>
    );
  }

  return (
    <SettingsPage title={t("title")} description={t("description")}>
      {mfa && !mfa.totp_enabled && mfa.passkey_count === 0 && !mfa.second_factor_count && (
        <div role="status" className="flex flex-wrap items-start gap-3 rounded-lg border border-amber-500/30 bg-amber-500/10 p-4">
          <ShieldAlert className="mt-0.5 size-4 shrink-0 text-amber-700 dark:text-amber-400" />
          <div className="min-w-48 flex-1 text-sm">
            <div className="font-medium">{t("twoStepTitle")}</div>
            <p className="mt-0.5 text-xs text-muted-foreground">{t("twoStepDescription")}</p>
          </div>
          <Button variant="outline" size="sm" onClick={() => setSettingsTab("security")}>
            {t("twoStepSetUp")}
          </Button>
        </div>
      )}

      <SettingsSection
        id="setting-admin-users"
        title={t("users")}
        card={false}
        actions={
          ssoOnly ? (
            inviteAvailable && (
              <Button size="sm" onClick={() => setInviting({ login: "" })}>
                <UserPlus className="size-3.5" />
                {t("inviteUser")}
              </Button>
            )
          ) : (
            <>
              {inviteAvailable && (
                <Button variant="outline" size="sm" onClick={() => setInviting({ login: "" })}>
                  <UserPlus className="size-3.5" />
                  {t("inviteUser")}
                </Button>
              )}
              <Button size="sm" onClick={() => setAdding(true)}>
                <UserPlus className="size-3.5" />
                {t("addUser")}
              </Button>
            </>
          )
        }
      >
        {users.isLoading ? (
          <SettingsLoading label={tc("loading")} />
        ) : users.error ? (
          <SettingsCard className="p-4">
            <p className="text-sm text-destructive">{errorMessage(users.error)}</p>
            <Button variant="outline" size="sm" className="mt-3" onClick={() => void users.refetch()}>
              {tc("retry")}
            </Button>
          </SettingsCard>
        ) : (
          <SettingsCard className="overflow-x-auto">
            <table className="w-full min-w-[40rem] text-sm">
              <thead className="text-left text-xs text-muted-foreground">
                <tr>
                  <th className="p-3 font-medium">{t("login")}</th>
                  <th className="whitespace-nowrap p-3 font-medium">{t("created")}</th>
                  <th className="whitespace-nowrap p-3 font-medium">{t("lastSignIn")}</th>
                  <th className="whitespace-nowrap p-3 font-medium">{t("data")}</th>
                  <th className="whitespace-nowrap p-3 font-medium">{t("twoStep")}</th>
                  <th className="p-3 font-medium">
                    <span className="sr-only">{t("actionsHeading")}</span>
                  </th>
                </tr>
              </thead>
              <tbody className="divide-y divide-border">
                {active.map((u) => {
                  const busy = busyLogin === u.login;
                  return (
                    <tr key={u.login} className="align-top">
                      <td className="p-3">
                        <div className="max-w-[18rem] truncate font-medium" title={u.login}>
                          {u.login}
                        </div>
                        <div className="mt-1 flex flex-wrap gap-1">
                          {u.isAdmin && <StatusBadge tone="ok">{t("admin")}</StatusBadge>}
                          {u.disabled && <StatusBadge tone="error">{t("disabled")}</StatusBadge>}
                          {u.invitePending && <StatusBadge tone="warn">{t("invited")}</StatusBadge>}
                          {u.mustChangePassword && <StatusBadge tone="warn">{t("mustChange")}</StatusBadge>}
                        </div>
                      </td>
                      <td className="whitespace-nowrap p-3 text-xs text-muted-foreground">
                        {u.createdAt ? <span title={formatDateTime(u.createdAt)}>{formatDate(u.createdAt)}</span> : "—"}
                        {u.createdBy && <div>{t("createdBy", { admin: u.createdBy })}</div>}
                      </td>
                      <td className="whitespace-nowrap p-3 text-xs text-muted-foreground">
                        {u.lastLoginAt ? <span title={formatDateTime(u.lastLoginAt)}>{shortAgo(u.lastLoginAt)}</span> : t("never")}
                      </td>
                      <td className="whitespace-nowrap p-3 text-xs text-muted-foreground">
                        {u.dataBytes != null ? formatSize(u.dataBytes) : "—"}
                        {filesEnabled && (
                          <div data-testid="user-files">
                            {t("filesUse", {
                              used: formatSize(u.filesBytes ?? 0),
                              quota: quotaText(u.filesQuotaMb ?? serverQuotaMb),
                            })}
                            {u.filesQuotaMb != null && <span className="sr-only"> {t("filesOwnQuota")}</span>}
                            {u.filesQuotaMb != null && <span aria-hidden> *</span>}
                          </div>
                        )}
                      </td>
                      <td className="p-3 text-xs">
                        {u.twoStep == null ? "—" : u.twoStep ? <StatusBadge tone="ok">{tc("on")}</StatusBadge> : <StatusBadge tone="muted">{tc("off")}</StatusBadge>}
                      </td>
                      <td className="p-3">
                        <div className="flex items-center justify-end gap-1.5">
                          {busy && <Loader2 className="size-4 animate-spin self-center text-muted-foreground" />}
                          {u.login === me && <span className="text-xs text-muted-foreground">{t("you")}</span>}
                          {rowActions(u).length > 0 && (
                            <Button
                              variant="ghost"
                              size="icon-sm"
                              disabled={busy}
                              aria-label={t("actionsFor", { login: u.login })}
                              aria-haspopup="menu"
                              data-testid="user-actions"
                              onClick={(e) => {
                                const r = e.currentTarget.getBoundingClientRect();
                                setMenu({ user: u, at: { x: r.right - 220, y: r.bottom + 4 }, from: e.currentTarget });
                              }}
                            >
                              <MoreHorizontal className="size-4" />
                            </Button>
                          )}
                        </div>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </SettingsCard>
        )}
      </SettingsSection>

      {invitations.length > 0 && (
        <SettingsSection id="setting-admin-invitations" title={t("invitations")} description={t("invitationsDescription")}>
          {invitations.map((i) => {
            const busy = busyInvitation === i.id;
            return (
              <div key={i.id} data-testid="pending-invitation" className="flex flex-wrap items-center gap-3 px-4 py-3">
                <div className="min-w-0 flex-1 basis-48">
                  <div className="text-sm font-medium break-all">{i.login}</div>
                  <div className="text-xs text-muted-foreground">
                    {i.providerName && <span className="mr-2">{i.providerName}</span>}
                    {i.expired ? t("invitationExpired") : t("invitationExpires", { date: formatDateTime(i.expiresAt) })}
                  </div>
                </div>
                {busy && <Loader2 className="size-4 animate-spin text-muted-foreground" />}
                <Button variant="outline" size="sm" disabled={busy} onClick={() => void resendInvitation(i)}>
                  {t("resendInvitation")}
                </Button>
                <Button variant="destructive" size="sm" disabled={busy} onClick={() => void revokeInvitation(i)}>
                  {t("revokeInvitation")}
                </Button>
              </div>
            );
          })}
        </SettingsSection>
      )}
      <SharedMailboxes users={active} graceDays={graceDays} />

      {pending.length > 0 && (
        <SettingsSection id="setting-admin-pending" title={t("pending")} description={t("pendingDescription")}>
          {pending.map((u) => {
            const busy = busyLogin === u.login;
            return (
              <div key={u.login} data-testid="pending-user" className="flex flex-wrap items-center gap-3 px-4 py-3">
                <div className="min-w-0 flex-1 basis-48">
                  <div className="text-sm font-medium break-all">{u.login}</div>
                  {u.purgeAt != null && <div className="text-xs text-muted-foreground">{t("keptUntil", { date: formatDate(u.purgeAt) })}</div>}
                </div>
                {busy && <Loader2 className="size-4 animate-spin text-muted-foreground" />}
                <Button variant="outline" size="sm" disabled={busy} onClick={() => restore(u)}>
                  {t("restore")}
                </Button>
                <Button variant="destructive" size="sm" disabled={busy} onClick={() => setDeleting({ login: u.login, now: true })}>
                  {t("deleteNow")}
                </Button>
              </div>
            );
          })}
        </SettingsSection>
      )}

      <SettingsSection id="setting-admin-log" title={t("log")} description={t("logDescription")}>
        {log.isLoading ? (
          <SettingsLoading label={tc("loading")} />
        ) : (log.data ?? []).length === 0 ? (
          <p className="p-4 text-sm text-muted-foreground">{log.error ? errorMessage(log.error) : t("logEmpty")}</p>
        ) : (
          (log.data ?? []).map((e) => (
            <div key={e.id} className="flex flex-wrap items-baseline gap-x-3 gap-y-0.5 px-4 py-2.5 text-sm">
              <span className="w-36 shrink-0 text-xs text-muted-foreground">{formatDateTime(e.at)}</span>
              <span className="min-w-0 flex-1">
                <span className="font-medium">{actionLabel(e.action)}</span>
                {e.target && <span className="break-all"> · {e.target}</span>}
              </span>
              <span className="text-xs text-muted-foreground">{t("by", { admin: e.admin })}</span>
            </div>
          ))
        )}
      </SettingsSection>

      {quotaFor && (
        <FilesQuotaDialog
          login={quotaFor.login}
          current={quotaFor.filesQuotaMb ?? null}
          serverDefault={quotaText(serverQuotaMb)}
          pending={setFilesQuota.isPending}
          onSave={async (quotaMb) => {
            try {
              await setFilesQuota.mutateAsync({ login: quotaFor.login, quotaMb });
              toast.success(t("filesQuotaSaved", { login: quotaFor.login }));
              setQuotaFor(null);
            } catch (e) {
              toast.error(errorMessage(e));
            }
          }}
          onClose={() => setQuotaFor(null)}
        />
      )}
      {ssoLinksFor && <SsoLinksDialog login={ssoLinksFor} onClose={() => setSsoLinksFor(null)} />}
      {adding && <AddUserDialog onAdd={addUser} onClose={() => setAdding(false)} />}
      {inviting && (
        <AddUserDialog
          invite
          providers={inviteProviders}
          initialLogin={inviting.login}
          onAdd={inviteUser}
          onClose={() => setInviting(null)}
        />
      )}
      {oneTime && <OneTimePasswordDialog otp={oneTime} onClose={() => setOneTime(null)} />}
      {inviteResult && <InvitationSentDialog result={inviteResult} onClose={() => setInviteResult(null)} />}
      {deleting && (
        <DeleteUserDialog
          login={deleting.login}
          title={t(deleting.now ? "deleteNowTitle" : "deleteTitle", { login: deleting.login })}
          description={deleting.now ? t("deleteNowDescription") : t("deleteDescription", { days: graceDays })}
          onDelete={confirmDelete}
          onClose={() => setDeleting(null)}
        />
      )}
      <ReauthDialog />
      {menu && (
        <PointMenu
          at={menu.at}
          items={rowActions(menu.user)}
          label={t("actionsFor", { login: menu.user.login })}
          onClose={() => setMenu(null)}
          returnFocus={menu.from}
          testId="user-actions-menu"
        />
      )}
    </SettingsPage>
  );
}
