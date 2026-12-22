"use client";

import { CalendarCheck, Lock, Users } from "lucide-react";
import { GoogleIcon } from "@/components/shared/GoogleIcon";
import { useTranslations } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { TaskList } from "@/types/task";

/** Hits a search shows at most (the server's cap). */
export const SEARCH_LIMIT = 200;

/** Google's G for a Google account's lists, a calendar for a CalDAV account's, people for shared boards; the account as tooltip and label. */
export function AccountIcon({ kind, account, className }: { kind: TaskList["kind"]; account: string; className?: string }) {
  const t = useTranslations("tasks.source");
  const title = kind === "google" ? t("google", { account }) : kind === "matrix" ? t("matrix", { account }) : t("caldav", { account });
  return (
    <span role="img" aria-label={title} title={title} data-testid="task-account-icon" data-kind={kind} className={cn("inline-flex shrink-0 items-center", className)}>
      {kind === "google" ? (
        <GoogleIcon className="size-3.5" />
      ) : kind === "matrix" ? (
        <Users className="size-3.5 text-muted-foreground" aria-hidden="true" />
      ) : (
        <CalendarCheck className="size-3.5 text-muted-foreground" aria-hidden="true" />
      )}
    </span>
  );
}

/** A lock and "read-only" for a list the server does not let you change. */
export function ReadOnlyMark() {
  const t = useTranslations("tasks.source");
  return (
    <span className="inline-flex shrink-0 items-center gap-0.5 text-[10px] text-muted-foreground" title={t("readOnlyHint")} data-testid="task-list-read-only">
      <Lock className="size-3" aria-hidden="true" />
      {t("readOnly")}
    </span>
  );
}

/** A muted "kept" badge on a list that was synced and is kept in Rave on its own now. */
export function KeptBadge() {
  const t = useTranslations("tasks.source");
  return (
    <span className="shrink-0 rounded bg-muted px-1 text-[10px] text-muted-foreground" title={t("keptHint")} data-testid="task-list-kept">
      {t("kept")}
    </span>
  );
}
