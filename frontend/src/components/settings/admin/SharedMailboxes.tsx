"use client";

import { useState } from "react";
import { Inbox, Loader2, MoreHorizontal, Pencil, Plus, Trash2, UserMinus } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { confirmDialog } from "@/components/shared/ConfirmDialog";
import { PointMenu, type PointMenuItem } from "@/components/shared/PointMenu";
import {
  useDeleteSharedMailbox,
  useRemoveSharedMember,
  useRenameSharedMailbox,
  useSetSharedMember,
  useSharedMailboxActivity,
  useSharedMailboxes,
  type SharedMailbox,
  type SharedRole,
} from "@/hooks/useSharedMailboxes";
import { errorMessage } from "@/lib/apiErrors";
import { useTranslations } from "@/lib/i18n";
import type { AdminUser } from "@/types/admin";
import { formatDate, formatDateTime } from "../format";
import { selectClass, SettingsCard, SettingsSection, StatusBadge } from "../SettingsUi";
import { DeleteUserDialog } from "./AdminDialogs";
import { NewSharedMailboxDialog, RenameSharedMailboxDialog } from "./SharedMailboxDialogs";
import { SharedMailboxAccounts } from "./SharedMailboxAccounts";

/**
 * Administration → Users → Shared mailboxes: one mailbox several users read
 * (info@, the family's), its members with their role, the accounts its mail
 * comes from and its activity. Only with Rave's own mail server.
 */
export function SharedMailboxes({ users, graceDays }: { users: AdminUser[]; graceDays: number }) {
  const t = useTranslations("settings.admin.shared");
  const list = useSharedMailboxes();
  const [creating, setCreating] = useState(false);
  const data = list.data;
  if (!data) {
    return list.error ? (
      <SettingsSection id="setting-admin-shared" title={t("title")} description={t("description")}>
        <p className="p-4 text-sm text-destructive">{errorMessage(list.error)}</p>
      </SettingsSection>
    ) : null;
  }
  // Not offered: not Rave's own mail server (or it lacks the shared namespace).
  if (!data.available && data.mailboxes.length === 0) {
    return (
      <SettingsSection id="setting-admin-shared" title={t("title")} description={t("description")}>
        <p className="p-4 text-sm text-muted-foreground">{t("unavailable")}</p>
      </SettingsSection>
    );
  }
  const mailboxes = data.mailboxes;
  return (
    <SettingsSection
      id="setting-admin-shared"
      title={t("title")}
      description={t("description")}
      card={false}
      actions={
        data.available && (
          <Button size="sm" onClick={() => setCreating(true)}>
            <Plus className="size-3.5" />
            {t("new")}
          </Button>
        )
      }
    >
      {mailboxes.length === 0 ? (
        <SettingsCard className="p-4">
          <p className="text-sm text-muted-foreground">{t("empty")}</p>
        </SettingsCard>
      ) : (
        <div className="space-y-3">
          {mailboxes.map((m) => (
            <MailboxCard key={m.id} mailbox={m} users={users} maxMembers={data.maxMembers} graceDays={graceDays} />
          ))}
        </div>
      )}
      {creating && <NewSharedMailboxDialog onClose={() => setCreating(false)} />}
    </SettingsSection>
  );
}

function MailboxCard({ mailbox, users, maxMembers, graceDays }: { mailbox: SharedMailbox; users: AdminUser[]; maxMembers: number; graceDays: number }) {
  const t = useTranslations("settings.admin.shared");
  const ta = useTranslations("settings.admin");
  const setMember = useSetSharedMember();
  const removeMember = useRemoveSharedMember();
  const rename = useRenameSharedMailbox();
  const remove = useDeleteSharedMailbox();
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; from: HTMLElement } | null>(null);
  const [renaming, setRenaming] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [adding, setAdding] = useState("");
  const [addRole, setAddRole] = useState<SharedRole>("read");
  const [busy, setBusy] = useState<string | null>(null);
  const [showActivity, setShowActivity] = useState(false);
  const activity = useSharedMailboxActivity(mailbox.id, showActivity);
  const deleted = mailbox.deletedAt != null;
  const memberLogins = new Set(mailbox.members.map((m) => m.login));
  const candidates = users.filter((u) => u.deletionPendingAt == null && !u.disabled && !memberLogins.has(u.login));

  async function run(key: string, fn: () => Promise<unknown>, done?: string) {
    setBusy(key);
    try {
      await fn();
      if (done) toast.success(done);
    } catch (e) {
      toast.error(errorMessage(e));
    } finally {
      setBusy(null);
    }
  }

  const items: PointMenuItem[] = [
    { key: "rename", label: t("rename"), icon: <Pencil className="size-4" />, onSelect: () => setRenaming(true) },
    { key: "delete", label: t("delete"), icon: <Trash2 className="size-4" />, onSelect: () => setDeleting(true), destructive: true },
  ];

  return (
    <SettingsCard className="divide-y divide-border">
      <div className="flex flex-wrap items-center gap-3 px-4 py-3" data-testid="shared-mailbox">
        <Inbox className="size-4 shrink-0 text-muted-foreground" />
        <div className="min-w-0 flex-1 basis-48">
          <div className="text-sm font-medium">{mailbox.name}</div>
          <div className="break-all text-xs text-muted-foreground">{mailbox.login}</div>
        </div>
        {deleted ? (
          <StatusBadge tone="error">
            {t("deleted")}
            {mailbox.purgeAt != null && ` · ${ta("keptUntil", { date: formatDate(mailbox.purgeAt) })}`}
          </StatusBadge>
        ) : (
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={t("actionsFor", { name: mailbox.name })}
            aria-haspopup="menu"
            onClick={(e) => {
              const r = e.currentTarget.getBoundingClientRect();
              setMenu({ at: { x: r.right - 220, y: r.bottom + 4 }, from: e.currentTarget });
            }}
          >
            <MoreHorizontal className="size-4" />
          </Button>
        )}
      </div>

      {!deleted && (
        <>
          <div className="space-y-2 px-4 py-3">
            <div className="flex items-baseline justify-between gap-2">
              <h4 className="text-sm font-medium">{t("members")}</h4>
              <span className="text-xs text-muted-foreground">{t("membersCount", { count: mailbox.members.length, max: maxMembers })}</span>
            </div>
            {mailbox.members.length === 0 && <p className="text-xs text-muted-foreground">{t("noMembers")}</p>}
            {mailbox.members.map((m) => (
              <div key={m.login} className="flex flex-wrap items-center gap-2" data-testid="shared-member">
                <span className="min-w-0 flex-1 basis-40 break-all text-sm">{m.login}</span>
                {m.pendingRemoval ? (
                  <StatusBadge tone="warn">{t("pendingRemoval")}</StatusBadge>
                ) : (
                  <>
                    <select
                      className={selectClass}
                      aria-label={t("roleFor", { login: m.login })}
                      value={m.role}
                      disabled={busy !== null}
                      onChange={(e) =>
                        void run(m.login, () => setMember.mutateAsync({ id: mailbox.id, login: m.login, role: e.target.value as SharedRole }))
                      }
                    >
                      <option value="read">{t("roleRead")}</option>
                      <option value="send">{t("roleSend")}</option>
                    </select>
                    <Button
                      variant="ghost"
                      size="icon-sm"
                      aria-label={t("removeMember", { login: m.login })}
                      disabled={busy !== null}
                      onClick={async () => {
                        const ok = await confirmDialog({
                          message: t("confirmRemove", { login: m.login, name: mailbox.name }),
                          confirmLabel: t("remove"),
                          destructive: true,
                        });
                        if (ok) await run(m.login, () => removeMember.mutateAsync({ id: mailbox.id, login: m.login }), t("removedToast", { login: m.login }));
                      }}
                    >
                      {busy === m.login ? <Loader2 className="size-4 animate-spin" /> : <UserMinus className="size-4" />}
                    </Button>
                  </>
                )}
              </div>
            ))}
            {mailbox.members.length < maxMembers && candidates.length > 0 && (
              <form
                className="flex flex-wrap items-center gap-2 pt-1"
                onSubmit={(e) => {
                  e.preventDefault();
                  if (!adding) return;
                  const login = adding;
                  void run("add", () => setMember.mutateAsync({ id: mailbox.id, login, role: addRole }), t("addedToast", { login })).then(() => setAdding(""));
                }}
              >
                <select className={selectClass} aria-label={t("memberLogin")} value={adding} onChange={(e) => setAdding(e.target.value)}>
                  <option value="">{t("chooseUser")}</option>
                  {candidates.map((u) => (
                    <option key={u.login} value={u.login}>
                      {u.login}
                    </option>
                  ))}
                </select>
                <select className={selectClass} aria-label={t("role")} value={addRole} onChange={(e) => setAddRole(e.target.value as SharedRole)}>
                  <option value="read">{t("roleRead")}</option>
                  <option value="send">{t("roleSend")}</option>
                </select>
                <Button type="submit" size="sm" variant="outline" disabled={!adding || busy !== null}>
                  {busy === "add" && <Loader2 className="size-3.5 animate-spin" />}
                  {t("addMember")}
                </Button>
              </form>
            )}
            <p className="text-xs text-muted-foreground">{t("roleHint")}</p>
          </div>

          <SharedMailboxAccounts mailbox={mailbox} />

          <div className="px-4 py-3">
            <button type="button" className="text-sm font-medium hover:underline" aria-expanded={showActivity} onClick={() => setShowActivity((v) => !v)}>
              {t("activity")}
            </button>
            {showActivity &&
              (activity.isLoading ? (
                <Loader2 className="mt-2 size-4 animate-spin text-muted-foreground" />
              ) : (activity.data ?? []).length === 0 ? (
                <p className="mt-2 text-xs text-muted-foreground">{activity.error ? errorMessage(activity.error) : t("activityEmpty")}</p>
              ) : (
                <ul className="mt-2 space-y-1">
                  {(activity.data ?? []).map((e) => (
                    <li key={e.id} className="flex flex-wrap gap-x-3 text-xs" data-testid="shared-activity">
                      <span className="w-36 shrink-0 text-muted-foreground">{formatDateTime(e.at)}</span>
                      <span className="min-w-0 flex-1 break-words">
                        {e.source === "member" && e.kind === "send" ? t("sentBy", { login: e.source_name, subject: e.summary }) : e.summary}
                      </span>
                    </li>
                  ))}
                </ul>
              ))}
          </div>
        </>
      )}

      {menu && <PointMenu at={menu.at} items={items} label={t("actionsFor", { name: mailbox.name })} onClose={() => setMenu(null)} returnFocus={menu.from} />}
      {renaming && (
        <RenameSharedMailboxDialog
          name={mailbox.name}
          onSave={async (name) => {
            await rename.mutateAsync({ id: mailbox.id, name });
            setRenaming(false);
          }}
          onClose={() => setRenaming(false)}
        />
      )}
      {deleting && (
        <DeleteUserDialog
          login={mailbox.login}
          title={t("deleteTitle", { name: mailbox.name })}
          description={t("deleteDescription", { days: graceDays })}
          onDelete={async () => {
            const r = await remove.mutateAsync({ id: mailbox.id, confirm: mailbox.login });
            toast.success(t("deletedToast", { name: mailbox.name, date: formatDate(r.purgeAt) }));
            setDeleting(false);
          }}
          onClose={() => setDeleting(false)}
        />
      )}
    </SettingsCard>
  );
}
