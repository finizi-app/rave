"use client";

import { useState, type FormEvent } from "react";
import { CalendarDays, Plus } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import {
  useAppTokens,
  useCreateCaldavPassword,
  useRevokeAppToken,
  isCaldavToken,
  isWebdavToken,
  type AppToken,
  type CreatedAppToken,
} from "@/hooks/useAppTokens";
import { useServerCapability } from "@/hooks/usePgp";
import { useAuthStore } from "@/stores/useAuthStore";
import { useTranslations } from "@/lib/i18n";
import { formatAgo, formatDateTime } from "./format";
import { SettingsLoading, SettingsSection } from "./SettingsUi";
import { CopyField } from "./WebdavSettings";
import { confirmDialog } from "@/components/shared/ConfirmDialog";

/** The CalDAV address of this server: clients find the user's calendars from it. */
export function caldavUrl(): string {
  const origin = typeof window === "undefined" ? "" : window.location.origin;
  return `${origin}${process.env.NEXT_PUBLIC_BASE_PATH || ""}/dav/`;
}

/**
 * Settings → Security → Calendars on your phone: the CalDAV address and one
 * app password per phone or calendar app (DAVx⁵, iOS/macOS Calendar,
 * Thunderbird), optionally reaching Files too. Own calendars and the ones
 * shared with the user sync both ways; a password is shown once.
 */
export function CaldavSettings() {
  const available = useServerCapability("calendar_dav", false);
  const files = useServerCapability("files_webdav", false);
  const all = useAppTokens(available);
  const tokens = all.data?.filter((t) => isCaldavToken(t.scope));
  const create = useCreateCaldavPassword();
  const revoke = useRevokeAppToken();
  const login = useAuthStore((s) => s.accounts.find((a) => a.id === s.activeAccountId)?.email ?? "");
  const t = useTranslations("settings.caldav");
  const tc = useTranslations("common");
  const [adding, setAdding] = useState(false);
  const [name, setName] = useState("");
  const [withFiles, setWithFiles] = useState(false);
  const [created, setCreated] = useState<CreatedAppToken | null>(null);

  if (!available) return null;

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!name.trim()) return;
    create.mutate(
      { name: name.trim(), withFiles: files && withFiles },
      {
        onSuccess: (token) => {
          setCreated(token);
          setAdding(false);
          setName("");
          setWithFiles(false);
        },
        onError: (err) => toast.error(t("createFailed", { error: err.message })),
      },
    );
  };

  const remove = async (token: AppToken) => {
    if (!(await confirmDialog({ message: t("confirmRevoke", { name: token.name }), confirmLabel: t("revoke"), destructive: true }))) return;
    revoke.mutate(token.id, {
      onSuccess: () => toast.success(t("revoked")),
      onError: (err) => toast.error(t("revokeFailed", { error: err.message })),
    });
  };

  return (
    <SettingsSection
      id="setting-calendar-dav"
      title={t("title")}
      description={t("description")}
      actions={
        !adding && (
          <Button variant="outline" size="sm" onClick={() => setAdding(true)}>
            <Plus className="size-4" />
            {t("create")}
          </Button>
        )
      }
    >
      <div className="space-y-3 p-4">
        <CopyField label={t("address")} value={caldavUrl()} testId="caldav-url" />
        <CopyField label={t("userName")} value={created?.login || login} />
        <ul className="list-disc space-y-1 pl-5 text-xs text-muted-foreground">
          <li>{t("howToDavx")}</li>
          <li>{t("howToApple")}</li>
          <li>{t("howToThunderbird")}</li>
        </ul>
        <p className="text-xs text-muted-foreground">{t("whatSyncs")}</p>
      </div>
      {created && (
        <div className="space-y-3 p-4" data-testid="new-caldav-password">
          <CopyField label={t("passwordFor", { name: created.name })} value={created.token} testId="caldav-password" />
          <p role="note" className="rounded-md bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400">
            {t("shownOnce")}
          </p>
          <div className="flex justify-end">
            <Button size="sm" onClick={() => setCreated(null)}>
              {tc("done")}
            </Button>
          </div>
        </div>
      )}
      {adding && (
        <form onSubmit={submit} className="space-y-3 p-4">
          <div className="flex flex-col gap-2 sm:flex-row sm:items-center">
            <Input
              autoFocus
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder={t("namePlaceholder")}
              aria-label={t("name")}
              maxLength={64}
              className="sm:flex-1"
            />
            <div className="flex gap-2">
              <Button type="submit" size="sm" disabled={!name.trim() || create.isPending}>
                {tc("create")}
              </Button>
              <Button type="button" variant="outline" size="sm" onClick={() => setAdding(false)}>
                {tc("cancel")}
              </Button>
            </div>
          </div>
          {files && (
            <div className="flex items-center gap-2 text-sm">
              <Switch aria-label={t("withFiles")} checked={withFiles} onChange={setWithFiles} />
              <span aria-hidden>{t("withFiles")}</span>
            </div>
          )}
        </form>
      )}
      {all.isLoading && (
        <div className="p-4">
          <SettingsLoading label={t("loading")} />
        </div>
      )}
      {all.isError && <p className="p-4 text-sm text-destructive">{t("loadFailed")}</p>}
      {tokens?.length === 0 && !created && !adding && <p className="p-4 text-sm text-muted-foreground">{t("none")}</p>}
      {tokens?.map((token) => (
        <div key={token.id} className="flex items-center gap-3 p-4" data-testid="caldav-row">
          <div className="rounded-md bg-muted p-1.5 text-muted-foreground">
            <CalendarDays className="size-4" />
          </div>
          <div className="min-w-0 flex-1">
            <div className="truncate text-sm font-medium">{token.name}</div>
            <p className="mt-0.5 text-xs text-muted-foreground">
              {t("created", { time: formatDateTime(token.created_at) })}
              {" · "}
              {token.last_used_at ? t("lastUsed", { ago: formatAgo(token.last_used_at).toLocaleLowerCase() }) : t("neverUsed")}
              {isWebdavToken(token.scope) && ` · ${t("alsoFiles")}`}
            </p>
            {token.expired && (
              <p className="mt-1 text-xs text-destructive" data-testid="caldav-expired">
                {t("expired")}
              </p>
            )}
          </div>
          <Button
            variant="outline"
            size="sm"
            onClick={() => void remove(token)}
            disabled={revoke.isPending && revoke.variables === token.id}
            aria-label={t("revokeNamed", { name: token.name })}
          >
            {t("revoke")}
          </Button>
        </div>
      ))}
    </SettingsSection>
  );
}
