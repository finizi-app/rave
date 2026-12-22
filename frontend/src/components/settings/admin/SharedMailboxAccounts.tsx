"use client";

import { useState } from "react";
import { Loader2, MoreHorizontal, Plus, RefreshCw, Send, SendHorizontal, Trash2 } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { confirmDialog } from "@/components/shared/ConfirmDialog";
import { PointMenu, type PointMenuItem } from "@/components/shared/PointMenu";
import {
  AccountsScope,
  useDeleteFetchAccount,
  useFetchAccounts,
  useFetchNow,
  useSetSend,
  type FetchAccount,
} from "@/hooks/useFetchAccounts";
import { useServerCapability } from "@/hooks/usePgp";
import type { SharedMailbox } from "@/hooks/useSharedMailboxes";
import { errorMessage } from "@/lib/apiErrors";
import { useTranslations } from "@/lib/i18n";
import { formatAgo } from "../format";
import { AddAccountForm } from "../accounts/AddAccountForm";
import type { AccountsContext } from "../accounts/model";

/**
 * A shared mailbox's connected accounts: where its mail comes from and what
 * members send through. The same API as Settings → Accounts, the mailbox's
 * (`AccountsScope`).
 */
export function SharedMailboxAccounts({ mailbox }: { mailbox: SharedMailbox }) {
  return (
    <AccountsScope.Provider value={mailbox.id}>
      <AccountsList mailbox={mailbox} />
    </AccountsScope.Provider>
  );
}

function AccountsList({ mailbox }: { mailbox: SharedMailbox }) {
  const t = useTranslations("settings.admin.shared");
  const fetchEnabled = useServerCapability("fetch_accounts", false);
  const identitySmtp = useServerCapability("identity_smtp", false);
  const smtpDefault = useServerCapability("smtp_default", true);
  const accounts = useFetchAccounts({ enabled: fetchEnabled, poll: false });
  const [adding, setAdding] = useState(false);
  if (!fetchEnabled) return null;
  const ctx: AccountsContext = {
    fetchEnabled: !accounts.isError,
    identitySmtp,
    lmtp: accounts.data?.lmtp ?? false,
    allowPlain: accounts.data?.allow_plain ?? false,
    oauth: accounts.data?.oauth ?? [],
    // The calendar of an account is a user's, not a shared mailbox's.
    googleConfigured: false,
    smtpDefault,
    identities: [],
  };
  const list = accounts.data?.accounts ?? [];
  return (
    <div className="space-y-2 px-4 py-3" data-testid="shared-accounts">
      <div className="flex items-baseline justify-between gap-2">
        <h4 className="text-sm font-medium">{t("accounts")}</h4>
        {!adding && (
          <Button size="sm" variant="outline" onClick={() => setAdding(true)}>
            <Plus className="size-3.5" />
            {t("addAccount")}
          </Button>
        )}
      </div>
      <p className="text-xs text-muted-foreground">{t("accountsDescription")}</p>
      {accounts.isLoading ? (
        <Loader2 className="size-4 animate-spin text-muted-foreground" />
      ) : accounts.error ? (
        <p className="text-xs text-destructive">{errorMessage(accounts.error)}</p>
      ) : list.length === 0 ? (
        <p className="text-xs text-muted-foreground">{t("noAccounts", { login: mailbox.login })}</p>
      ) : (
        list.map((a) => <AccountRow key={a.id} account={a} />)
      )}
      {adding && <AddAccountForm ctx={ctx} onDone={() => setAdding(false)} />}
    </div>
  );
}

function AccountRow({ account }: { account: FetchAccount }) {
  const t = useTranslations("settings.admin.shared");
  const fetchNow = useFetchNow();
  const setSend = useSetSend();
  const remove = useDeleteFetchAccount();
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; from: HTMLElement } | null>(null);
  const busy = fetchNow.isPending || setSend.isPending || remove.isPending;

  const send = async (enabled: boolean) => {
    try {
      const r = await setSend.mutateAsync({ id: account.id, enabled });
      toast.success(enabled ? t("sendOn", { address: account.username }) : t("sendOff", { address: account.username }));
      return r;
    } catch (e) {
      toast.error(errorMessage(e));
    }
  };
  const items: PointMenuItem[] = [
    {
      key: "fetch",
      label: t("fetchNow"),
      icon: <RefreshCw className="size-4" />,
      onSelect: () => void fetchNow.mutateAsync(account.id).catch((e) => toast.error(errorMessage(e))),
    },
    { key: "send-on", label: t("sendThrough"), icon: <Send className="size-4" />, onSelect: () => void send(true) },
    { key: "send-off", label: t("stopSending"), icon: <SendHorizontal className="size-4" />, onSelect: () => void send(false) },
    {
      key: "remove",
      label: t("removeAccount"),
      icon: <Trash2 className="size-4" />,
      destructive: true,
      onSelect: async () => {
        const ok = await confirmDialog({ message: t("confirmRemoveAccount", { name: account.name }), confirmLabel: t("remove"), destructive: true });
        if (ok) await remove.mutateAsync({ id: account.id, identity: "delete" }).catch((e) => toast.error(errorMessage(e)));
      },
    },
  ];
  const status = account.last_error
    ? account.last_error
    : account.last_ok_at
      ? t("lastFetch", { ago: formatAgo(account.last_ok_at) })
      : t("notFetched");
  return (
    <div className="flex flex-wrap items-center gap-2 rounded-md border border-border px-3 py-2" data-testid="shared-account">
      <div className="min-w-0 flex-1 basis-40">
        <div className="text-sm">{account.name}</div>
        <div className="break-all text-xs text-muted-foreground">
          {account.username} · <span className={account.last_error ? "text-destructive" : undefined}>{status}</span>
        </div>
      </div>
      {busy && <Loader2 className="size-4 animate-spin text-muted-foreground" />}
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label={t("accountActions", { name: account.name })}
        aria-haspopup="menu"
        onClick={(e) => {
          const r = e.currentTarget.getBoundingClientRect();
          setMenu({ at: { x: r.right - 220, y: r.bottom + 4 }, from: e.currentTarget });
        }}
      >
        <MoreHorizontal className="size-4" />
      </Button>
      {menu && <PointMenu at={menu.at} items={items} label={t("accountActions", { name: account.name })} onClose={() => setMenu(null)} returnFocus={menu.from} />}
    </div>
  );
}
