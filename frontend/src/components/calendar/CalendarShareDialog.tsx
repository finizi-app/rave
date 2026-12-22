"use client";

import { useState } from "react";
import { toast } from "sonner";
import { create } from "zustand";
import { Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Dialog } from "@/components/ui/Dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import {
  useAddCalendarMember,
  useCalendarMembers,
  useCalendarShareLog,
  useRemoveCalendarMember,
  useSetCalendarMemberRole,
} from "@/hooks/useOwnCalendars";
import { errorMessage } from "@/lib/apiErrors";
import { useTranslations } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { CalendarShareLogEntry, OwnCalendar, ShareRole } from "@/types/calendar";

const ROLES: readonly ShareRole[] = ["freebusy", "read", "write"];

/** A role's name in the dialog. */
function useRoleLabel(): (r: string | undefined) => string {
  const t = useTranslations("calendar.sharing");
  return (r) => (r === "write" ? t("roleWrite") : r === "freebusy" ? t("roleFreebusy") : t("roleRead"));
}

const SELECT_CLASS = "h-9 rounded-md border border-input bg-background px-2 text-sm";

/**
 * Sharing one of the user's own calendars with other users of this Rave:
 * add a member by login (no user directory: the login has to be known), give
 * them Free/busy only (busy times, no titles or details), Read or Read and
 * edit, change or remove at once; the Log tab lists who was added, changed,
 * removed or left.
 */
export function CalendarShareDialog({ calendar, onClose }: { calendar: OwnCalendar; onClose: () => void }) {
  const t = useTranslations("calendar.sharing");
  const tq = useTranslations("calendar.quickList");
  const [tab, setTab] = useState<"members" | "log">("members");
  const name = calendar.name || tq("raveCalendar");
  return (
    <Dialog title={t("dialogTitle", { name })} onClose={onClose} size="md" testId="calendar-share-dialog">
      <div role="tablist" aria-label={t("dialogTitle", { name })} className="mb-3 flex gap-1 border-b border-border">
        {(["members", "log"] as const).map((k) => (
          <button
            key={k}
            type="button"
            role="tab"
            aria-selected={tab === k}
            onClick={() => setTab(k)}
            className={cn(
              "-mb-px border-b-2 px-3 py-1.5 text-sm",
              tab === k ? "border-primary font-medium text-foreground" : "border-transparent text-muted-foreground hover:text-foreground",
            )}
          >
            {t(k === "members" ? "membersTab" : "logTab")}
          </button>
        ))}
      </div>
      {tab === "members" ? <Members calendar={calendar} /> : <Log calendar={calendar} />}
    </Dialog>
  );
}

function Members({ calendar }: { calendar: OwnCalendar }) {
  const t = useTranslations("calendar.sharing");
  const { data: members, isLoading } = useCalendarMembers(calendar.id);
  const add = useAddCalendarMember();
  const setRole = useSetCalendarMemberRole();
  const remove = useRemoveCalendarMember();
  const [login, setLogin] = useState("");
  const [role, setNewRole] = useState<ShareRole>("read");
  const roleLabel = useRoleLabel();
  const submit = () => {
    const who = login.trim();
    if (!who) return;
    add.mutate(
      { id: calendar.id, login: who, role },
      {
        onSuccess: () => setLogin(""),
        onError: (e: Error) => toast.error(t("addFailed", { error: errorMessage(e) })),
      },
    );
  };
  return (
    <div className="space-y-4">
      <p className="rounded-md bg-muted/50 px-3 py-2 text-xs text-muted-foreground" data-testid="share-notice">
        {role === "freebusy" ? t("noticeFreebusy") : t("notice")}
      </p>
      <form
        className="flex flex-wrap items-end gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          submit();
        }}
      >
        <div className="min-w-48 flex-1 space-y-1.5">
          <Label htmlFor="calendar-share-login">{t("login")}</Label>
          <Input
            id="calendar-share-login"
            value={login}
            autoComplete="off"
            spellCheck={false}
            placeholder={t("loginPlaceholder")}
            onChange={(e) => setLogin(e.target.value)}
            autoFocus
          />
        </div>
        <select aria-label={t("role")} value={role} onChange={(e) => setNewRole(e.target.value as ShareRole)} className={SELECT_CLASS}>
          {ROLES.map((r) => (
            <option key={r} value={r}>
              {roleLabel(r)}
            </option>
          ))}
        </select>
        <Button type="submit" disabled={add.isPending || !login.trim()}>
          {t("add")}
        </Button>
      </form>
      <div>
        <h3 className="mb-1 text-xs font-medium text-muted-foreground">{t("members")}</h3>
        {isLoading ? null : !members || members.length === 0 ? (
          <p className="text-sm text-muted-foreground">{t("noMembers")}</p>
        ) : (
          <ul className="divide-y divide-border" data-testid="share-members">
            {members.map((m) => (
              <li key={m.share} className="flex items-center gap-2 py-1.5" data-testid="share-member">
                <span className="min-w-0 flex-1 truncate text-sm">{m.login}</span>
                <select
                  aria-label={t("roleOf", { login: m.login })}
                  value={m.role}
                  onChange={(e) =>
                    setRole.mutate(
                      { id: calendar.id, share: m.share, role: e.target.value as ShareRole },
                      { onError: (err: Error) => toast.error(t("saveFailed", { error: errorMessage(err) })) },
                    )
                  }
                  className={SELECT_CLASS}
                >
                  {ROLES.map((r) => (
                    <option key={r} value={r}>
                      {roleLabel(r)}
                    </option>
                  ))}
                </select>
                <button
                  type="button"
                  aria-label={t("removeOf", { login: m.login })}
                  title={t("removeOf", { login: m.login })}
                  onClick={() =>
                    remove.mutate(
                      { id: calendar.id, share: m.share },
                      { onError: (err: Error) => toast.error(t("saveFailed", { error: errorMessage(err) })) },
                    )
                  }
                  className="flex size-8 items-center justify-center rounded-md text-muted-foreground hover:bg-accent hover:text-destructive"
                >
                  <Trash2 className="size-4" />
                </button>
              </li>
            ))}
          </ul>
        )}
      </div>
    </div>
  );
}

function Log({ calendar }: { calendar: OwnCalendar }) {
  const t = useTranslations("calendar.sharing");
  const { data: log, isLoading } = useCalendarShareLog(calendar.id);
  const role = useRoleLabel();
  const text = (e: CalendarShareLogEntry): string => {
    const d = logDetail(e.detail);
    switch (e.event) {
      case "added":
        return t("logAdded", { actor: e.actor, member: d.member ?? "", role: role(d.role) });
      case "role_changed":
        return t("logRoleChanged", { actor: e.actor, member: d.member ?? "", role: role(d.to) });
      case "removed":
        return t("logRemoved", { actor: e.actor, member: d.member ?? "" });
      case "left":
        return t("logLeft", { member: e.actor });
      case "user_deleted":
        return t("logUserDeleted", { member: d.member ?? e.actor });
      default:
        return `${e.actor}: ${e.event}`;
    }
  };
  if (isLoading) return null;
  if (!log || log.length === 0) return <p className="text-sm text-muted-foreground">{t("logEmpty")}</p>;
  return (
    <ul className="space-y-1.5" data-testid="share-log">
      {log.map((e, i) => (
        <li key={`${e.at}-${i}`} className="flex gap-3 text-sm">
          <time className="shrink-0 text-xs text-muted-foreground tabular-nums" dateTime={new Date(e.at * 1000).toISOString()}>
            {new Date(e.at * 1000).toLocaleString()}
          </time>
          <span className="min-w-0 flex-1">{text(e)}</span>
        </li>
      ))}
    </ul>
  );
}

/** A log entry's detail (`member=bob role=read`) as its fields. */
export function logDetail(detail: string | null): Record<string, string> {
  const out: Record<string, string> = {};
  for (const part of (detail ?? "").split(" ")) {
    const eq = part.indexOf("=");
    if (eq > 0) out[part.slice(0, eq)] = part.slice(eq + 1);
  }
  return out;
}

/**
 * Which own calendar's sharing is open: kept outside the quick list, which
 * lives in a popover that closes as the dialog opens.
 */
export const useCalendarShareEditor = create<{ sharing: OwnCalendar | null; open: (c: OwnCalendar) => void; close: () => void }>((set) => ({
  sharing: null,
  open: (sharing) => set({ sharing }),
  close: () => set({ sharing: null }),
}));

/** The share dialog of the calendar being shared (mounted once, in the calendar). */
export function CalendarShareHost() {
  const sharing = useCalendarShareEditor((s) => s.sharing);
  const close = useCalendarShareEditor((s) => s.close);
  if (!sharing) return null;
  return <CalendarShareDialog key={sharing.id} calendar={sharing} onClose={close} />;
}
