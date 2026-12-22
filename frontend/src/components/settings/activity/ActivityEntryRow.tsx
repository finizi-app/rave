"use client";

import { useState } from "react";
import { ChevronDown, ChevronRight, Loader2 } from "lucide-react";
import { useTranslations } from "@/lib/i18n";
import { localizeApiError } from "@/lib/apiErrors";
import { ACTIVITY_KINDS, ACTIVITY_OUTCOMES, messageKey } from "@/lib/activityFilters";
import { useActivityMessages, type ActivityEntry, type ActivityMessage } from "@/hooks/useActivityLog";
import { cn } from "@/lib/utils";
import { formatDateTime } from "../format";
import { StatusBadge } from "../SettingsUi";

type Kind = (typeof ACTIVITY_KINDS)[number];
type Outcome = (typeof ACTIVITY_OUTCOMES)[number];
const TRIGGERS = ["auto", "manual", "schedule", "retry", "resume", "local_move", "settings"] as const;
type Trigger = (typeof TRIGGERS)[number];
const STATUSES = ["moved", "unconfirmed", "failed", "gone", "different", "ambiguous", "unchanged"] as const;
type Status = (typeof STATUSES)[number];

const isKind = (k: string): k is Kind => (ACTIVITY_KINDS as readonly string[]).includes(k);
const isOutcome = (o: string): o is Outcome => (ACTIVITY_OUTCOMES as readonly string[]).includes(o);
const isTrigger = (t: string): t is Trigger => (TRIGGERS as readonly string[]).includes(t);
const isStatus = (s: string): s is Status => (STATUSES as readonly string[]).includes(s);

const num = (v: unknown) => (typeof v === "number" ? v : 0);

/** The badge colour of an outcome; `recovered` (a retry that picked up a dropped connection) stays neutral. */
function tone(outcome: string): "ok" | "warn" | "error" | "muted" {
  if (outcome === "ok") return "ok";
  if (outcome === "failed" || outcome === "blocked") return "error";
  if (outcome === "interrupted" || outcome === "waiting") return "warn";
  return "muted";
}

/** The line that says what a job did, from its kind and counts. */
export function useEntryResult() {
  const t = useTranslations("settings.activity.result");
  return (e: ActivityEntry): string => {
    const c = e.details?.counts ?? {};
    const p = e.details?.policy ?? {};
    const parts: string[] = [];
    switch (e.kind) {
      case "fetch":
      case "backfill": {
        if (num(c.fetched)) parts.push(t("delivered", { count: num(c.fetched) }));
        if (num(c.skipped)) parts.push(t("skipped", { count: num(c.skipped) }));
        if (num(c.rejected)) parts.push(t("rejected", { count: num(c.rejected) }));
        if (num(c.too_large)) parts.push(t("tooLarge", { count: num(c.too_large) }));
        if (!parts.length && (e.outcome === "ok" || e.outcome === "recovered")) parts.push(t("nothingNew"));
        if (typeof p.backfill_days === "number" && e.kind === "backfill") parts.push(t("backfillDays", { days: p.backfill_days }));
        break;
      }
      case "quiet":
        parts.push(t("quiet", { count: e.checks, first: formatDateTime(e.at), last: formatDateTime(e.last_at) }));
        break;
      case "cleanup":
        if (e.outcome !== "blocked" && e.outcome !== "failed") parts.push(t("moved", { count: e.changes, to: String(p.trash ?? "") }));
        if (typeof p.days === "number") parts.push(t("olderThan", { days: p.days }));
        if (num(c.kept)) parts.push(t("kept", { count: num(c.kept) }));
        break;
      case "mirror":
        if (e.outcome !== "blocked" && e.outcome !== "failed") parts.push(t("moved", { count: e.changes, to: String(p.trash ?? "") }));
        if (num(c.gone)) parts.push(t("gone", { count: num(c.gone) }));
        if (num(c.different) + num(c.ambiguous)) parts.push(t("leftThere", { count: num(c.different) + num(c.ambiguous) }));
        if (p.level === "trash") parts.push(t("mirrorTrash"));
        else if (p.level === "deleted") parts.push(t("mirrorDeleted"));
        break;
      case "import_cleanup":
        parts.push(t("movedPlain", { count: e.changes }));
        if (num(c.gone)) parts.push(t("gone", { count: num(c.gone) }));
        if (num(c.skipped)) parts.push(t("leftThere", { count: num(c.skipped) }));
        break;
      case "spam":
        parts.push(t("movedPlain", { count: e.changes }));
        break;
      case "import":
        parts.push(t("imported", { count: num(c.imported) }));
        if (num(c.already_here)) parts.push(t("alreadyHere", { count: num(c.already_here) }));
        if (num(c.failed)) parts.push(t("importFailed", { count: num(c.failed) }));
        break;
      case "invitations":
        parts.push(t("invitationsSent", { count: num(c.guests) }));
        break;
      case "calendar_mail": {
        const method = e.details?.itip?.method ?? "";
        const result = e.details?.itip?.result;
        parts.push(
          result === "applied"
            ? t("calendarApplied", { method })
            : result === "refused_sender"
              ? t("calendarRefused", { method })
              : result === "stale"
                ? t("calendarStale", { method })
                : t("calendarIgnored", { method }),
        );
        if (e.details?.itip?.who) parts.push(e.details.itip.who);
        break;
      }
      default:
        if (e.summary) parts.push(e.summary);
    }
    return parts.join(" · ");
  };
}

/** One entry of the log; expands to its details and the messages it changed. */
export function ActivityEntryRow({ entry, query, showSource }: { entry: ActivityEntry; query: string; showSource: boolean }) {
  const t = useTranslations("settings.activity");
  const result = useEntryResult();
  const [open, setOpen] = useState(false);
  const e = entry;
  const kind = isKind(e.kind) ? t(`kinds.${messageKey(e.kind)}`) : e.kind;
  const trigger = isTrigger(e.trigger) ? t(`triggers.${messageKey(e.trigger)}`) : e.trigger;
  const outcome = isOutcome(e.outcome) ? t(`outcomes.${e.outcome}`) : e.outcome;
  const error = e.error_code || e.error ? localizeApiError({ code: e.error_code ?? undefined, message: e.error ?? undefined }) : null;
  const line = result(e);
  const expandable = e.messages > 0 || !!e.details?.policy || (e.details?.folders?.length ?? 0) > 1 || !!e.details?.dropped;
  return (
    <li className="p-3 text-sm" data-testid="activity-entry">
      <button
        type="button"
        onClick={() => expandable && setOpen((o) => !o)}
        aria-expanded={expandable ? open : undefined}
        className={cn("flex w-full items-start gap-2 text-left", expandable ? "cursor-pointer" : "cursor-default")}
      >
        <span className="mt-0.5 size-4 shrink-0 text-muted-foreground">
          {expandable && (open ? <ChevronDown className="size-4" /> : <ChevronRight className="size-4" />)}
        </span>
        <span className="min-w-0 flex-1 space-y-0.5">
          <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
            <span className="font-medium">{kind}</span>
            <span className="text-xs text-muted-foreground">{trigger}</span>
            {e.outcome !== "ok" && <StatusBadge tone={tone(e.outcome)}>{outcome}</StatusBadge>}
            <span className="ml-auto text-xs tabular-nums text-muted-foreground">{formatDateTime(e.at)}</span>
          </span>
          <span className="block text-xs text-muted-foreground">
            {showSource && e.source_name && <span className="font-medium text-foreground/80">{e.source_name}</span>}
            {showSource && e.source_name && e.folder && " · "}
            {e.folder}
          </span>
          {line && <span className="block">{line}</span>}
          {error && <span className="block text-xs text-destructive">{error}</span>}
          {e.checks > 1 && e.kind !== "quiet" && (
            <span className="block text-xs text-muted-foreground">{t("attempts", { count: e.checks, last: formatDateTime(e.last_at) })}</span>
          )}
          {e.retry_at && e.outcome !== "ok" && (
            <span className="block text-xs text-muted-foreground">{t("retryAt", { time: formatDateTime(e.retry_at) })}</span>
          )}
        </span>
      </button>
      {open && <EntryDetails entry={e} query={query} />}
    </li>
  );
}

function EntryDetails({ entry, query }: { entry: ActivityEntry; query: string }) {
  const t = useTranslations("settings.activity");
  const [own, setOwn] = useState(query);
  const messages = useActivityMessages(entry.id, own.trim(), entry.messages > 0);
  const policy = entry.details?.policy ?? {};
  const folders = entry.details?.folders ?? [];
  const dropped = entry.details?.dropped;
  const policyText = Object.entries(policy)
    .filter(([, v]) => v !== null && v !== undefined && v !== "")
    .map(([k, v]) => `${k}: ${Array.isArray(v) ? v.join(", ") : String(v)}`)
    .join(" · ");
  return (
    <div className="ml-6 mt-2 space-y-2 text-xs" data-testid="activity-details">
      {policyText && (
        <p className="text-muted-foreground">
          <span className="font-medium text-foreground/80">{t("policy")}</span> {policyText}
        </p>
      )}
      {dropped && (
        <p className="text-muted-foreground" data-testid="activity-dropped">
          {t("dropped", {
            time: formatDateTime(dropped.at),
            error: localizeApiError({ code: dropped.error_code ?? undefined, message: dropped.error ?? undefined }),
          })}
        </p>
      )}
      {folders.length > 1 && (
        <ul className="text-muted-foreground">
          {folders.map((f) => (
            <li key={f.folder}>
              {f.folder}: {t("result.delivered", { count: f.counts.fetched ?? 0 })}
            </li>
          ))}
        </ul>
      )}
      {entry.messages > 0 && (
        <div className="space-y-2">
          <input
            type="search"
            value={own}
            onChange={(ev) => setOwn(ev.target.value)}
            placeholder={t("searchMessages")}
            aria-label={t("searchMessages")}
            className="w-full max-w-xs rounded-md border border-border bg-background px-2 py-1 text-xs"
          />
          {messages.isLoading ? (
            <Loader2 className="size-4 animate-spin text-muted-foreground" />
          ) : (
            <MessageTable rows={messages.data ?? []} />
          )}
        </div>
      )}
    </div>
  );
}

function MessageTable({ rows }: { rows: ActivityMessage[] }) {
  const t = useTranslations("settings.activity");
  if (rows.length === 0) return <p className="text-muted-foreground">{t("noMessages")}</p>;
  return (
    <div className="overflow-x-auto">
      <table className="w-full min-w-[32rem] border-collapse" data-testid="activity-messages">
        <thead>
          <tr className="text-left text-muted-foreground">
            <th className="py-1 pr-2 font-medium">{t("columns.status")}</th>
            <th className="py-1 pr-2 font-medium">{t("columns.subject")}</th>
            <th className="py-1 pr-2 font-medium">{t("columns.sender")}</th>
            <th className="py-1 pr-2 font-medium">{t("columns.date")}</th>
            <th className="py-1 font-medium">{t("columns.where")}</th>
          </tr>
        </thead>
        <tbody>
          {rows.map((m, i) => (
            <tr key={i} className="border-t border-border align-top">
              <td
                className={cn(
                  "py-1 pr-2",
                  m.status === "unconfirmed" && "text-amber-700 dark:text-amber-400",
                  m.status === "failed" && "text-destructive",
                )}
              >
                {isStatus(m.status) ? t(`statuses.${m.status}`) : m.status}
              </td>
              <td className="py-1 pr-2" title={m.message_id ?? undefined}>
                {m.subject || <span className="text-muted-foreground">{m.message_id ?? t("noSubject")}</span>}
              </td>
              <td className="py-1 pr-2">{m.sender}</td>
              <td className="py-1 pr-2">{m.date}</td>
              <td className="py-1">
                {m.from_folder}
                {m.to_folder && ` → ${m.to_folder}`}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
