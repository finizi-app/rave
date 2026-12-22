"use client";

import { useEffect, useState } from "react";
import { Loader2, X } from "lucide-react";
import { useTranslations } from "@/lib/i18n";
import { useUiStore } from "@/stores/useUiStore";
import { Chip } from "@/components/ui/Chip";
import {
  ACTIVITY_KINDS,
  ACTIVITY_OUTCOMES,
  ACTIVITY_TAB,
  messageKey,
  NO_FILTERS,
  activityFiltersQuery,
  parseActivityFilters,
  type ActivityFilters,
} from "@/lib/activityFilters";
import { useActivityLog, useActivitySettings, useActivitySources, useUpdateActivitySettings } from "@/hooks/useActivityLog";
import { errorMessage } from "@/lib/apiErrors";
import { toast } from "sonner";
import { SettingsLoading, SettingsPage, SettingsRow, SettingsSection, fieldLabelClass, selectClass } from "../SettingsUi";
import { ActivityEntryRow } from "./ActivityEntryRow";

/** Retention periods offered (days); a stored other value is offered too. */
const RETENTION_CHOICES = [7, 14, 30, 90, 365];

/**
 * Settings → Server → Activity (#113): one log of what Rave did on your
 * behalf, newest first, filtered by source (a connected account), job,
 * outcome, dates and the messages' subject or sender. The filters live in
 * the URL, so Status and Accounts link here filtered to an account.
 */
export function ActivitySettings() {
  const t = useTranslations("settings.activity");
  const query = useUiStore((s) => s.settingsQuery);
  const setTabQuery = useUiStore((s) => s.setSettingsTabQuery);
  const filters = parseActivityFilters(query);
  const set = (patch: Partial<ActivityFilters>) => setTabQuery(ACTIVITY_TAB, activityFiltersQuery({ ...filters, ...patch }));
  const log = useActivityLog(filters);
  const sources = useActivitySources();
  const entries = log.data?.pages.flatMap((p) => p.entries) ?? [];

  // The search is typed into a field of its own and applied after a pause.
  const [text, setText] = useState(filters.q);
  // A link or Clear filters changes the search: the field follows.
  const [shownQ, setShownQ] = useState(filters.q);
  if (shownQ !== filters.q) {
    setShownQ(filters.q);
    setText(filters.q);
  }
  useEffect(() => {
    if (text.trim() === filters.q.trim()) return;
    const timer = setTimeout(() => set({ q: text }), 350);
    return () => clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- only the text typed restarts the pause
  }, [text]);

  const sourceOptions = [...(sources.data ?? [])];
  if (filters.source && !sourceOptions.some((s) => `${s.source}:${s.id}` === filters.source)) {
    const [source, id = ""] = filters.source.split(":");
    sourceOptions.push({ source, id, name: source === "account" ? t("accountNumber", { id }) : filters.source });
  }
  const filtered = activityFiltersQuery(filters) !== "";

  return (
    <SettingsPage title={t("title")} description={t("description")}>
      <SettingsSection id="setting-activity-log" card={false}>
        <div className="space-y-3" data-testid="activity-filters">
          <div className="flex flex-wrap gap-3">
            <label className="min-w-40">
              <span className={fieldLabelClass}>{t("filters.source")}</span>
              <select
                className={selectClass}
                value={filters.source ?? ""}
                onChange={(e) => set({ source: e.target.value || null })}
                data-testid="activity-source"
              >
                <option value="">{t("filters.allSources")}</option>
                {sourceOptions.map((s) => (
                  <option key={`${s.source}:${s.id}`} value={`${s.source}:${s.id}`}>
                    {s.name || `${s.source} ${s.id}`}
                  </option>
                ))}
              </select>
            </label>
            <label>
              <span className={fieldLabelClass}>{t("filters.kind")}</span>
              <select
                className={selectClass}
                value={filters.kinds[0] ?? ""}
                onChange={(e) => set({ kinds: e.target.value ? [e.target.value] : [] })}
                data-testid="activity-kind"
              >
                <option value="">{t("filters.allKinds")}</option>
                {ACTIVITY_KINDS.map((k) => (
                  <option key={k} value={k}>
                    {t(`kinds.${messageKey(k)}`)}
                  </option>
                ))}
              </select>
            </label>
            <label>
              <span className={fieldLabelClass}>{t("filters.outcome")}</span>
              <select
                className={selectClass}
                value={filters.outcomes[0] ?? ""}
                onChange={(e) => set({ outcomes: e.target.value ? [e.target.value] : [] })}
                data-testid="activity-outcome"
              >
                <option value="">{t("filters.allOutcomes")}</option>
                {ACTIVITY_OUTCOMES.map((o) => (
                  <option key={o} value={o}>
                    {t(`outcomes.${o}`)}
                  </option>
                ))}
              </select>
            </label>
            <label>
              <span className={fieldLabelClass}>{t("filters.from")}</span>
              <input type="date" className={selectClass} value={filters.from ?? ""} max={filters.to ?? undefined} onChange={(e) => set({ from: e.target.value || null })} />
            </label>
            <label>
              <span className={fieldLabelClass}>{t("filters.to")}</span>
              <input type="date" className={selectClass} value={filters.to ?? ""} min={filters.from ?? undefined} onChange={(e) => set({ to: e.target.value || null })} />
            </label>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <input
              type="search"
              value={text}
              onChange={(e) => setText(e.target.value)}
              placeholder={t("filters.search")}
              aria-label={t("filters.search")}
              className="w-full max-w-xs rounded-md border border-border bg-background px-3 py-1.5 text-sm"
              data-testid="activity-search"
            />
            <Chip variant="muted" active={filters.changes} onClick={() => set({ changes: !filters.changes })}>
              {t("filters.changes")}
            </Chip>
            <Chip variant="muted" active={filters.quiet} onClick={() => set({ quiet: !filters.quiet })}>
              {t("filters.quiet")}
            </Chip>
            {filtered && (
              <button
                type="button"
                onClick={() => setTabQuery(ACTIVITY_TAB, activityFiltersQuery(NO_FILTERS))}
                className="inline-flex items-center gap-1 text-xs text-muted-foreground underline-offset-2 hover:text-foreground hover:underline"
              >
                <X className="size-3" />
                {t("filters.clear")}
              </button>
            )}
          </div>
        </div>

        {log.isLoading ? (
          <SettingsLoading label={t("loading")} />
        ) : log.isError ? (
          <p className="text-sm text-destructive">{errorMessage(log.error)}</p>
        ) : entries.length === 0 ? (
          <p className="rounded-lg border border-dashed border-border p-6 text-center text-sm text-muted-foreground" data-testid="activity-empty">
            {filtered ? t("emptyFiltered") : t("empty")}
          </p>
        ) : (
          <ul className="divide-y divide-border rounded-lg border border-border bg-card/40" data-testid="activity-list">
            {entries.map((e) => (
              <ActivityEntryRow key={e.id} entry={e} query={filters.q} showSource={!filters.source} />
            ))}
          </ul>
        )}
        {log.hasNextPage && (
          <button
            type="button"
            onClick={() => void log.fetchNextPage()}
            disabled={log.isFetchingNextPage}
            className="inline-flex items-center gap-1.5 text-sm text-muted-foreground underline-offset-2 hover:text-foreground hover:underline disabled:opacity-60"
          >
            {log.isFetchingNextPage && <Loader2 className="size-3.5 animate-spin" />}
            {t("more")}
          </button>
        )}
      </SettingsSection>

      <RetentionSection />
    </SettingsPage>
  );
}

function RetentionSection() {
  const t = useTranslations("settings.activity");
  const settings = useActivitySettings();
  const update = useUpdateActivitySettings();
  const days = settings.data?.retention_days;
  const choices = days && !RETENTION_CHOICES.includes(days) ? [...RETENTION_CHOICES, days].sort((a, b) => a - b) : RETENTION_CHOICES;
  return (
    <SettingsSection id="setting-activity-retention" title={t("retention.title")}>
      <SettingsRow label={t("retention.label")} description={t("retention.description")}>
        {days === undefined ? (
          <Loader2 className="size-4 animate-spin text-muted-foreground" />
        ) : (
          <select
            className={selectClass}
            value={days}
            disabled={update.isPending}
            aria-label={t("retention.label")}
            onChange={(e) =>
              update.mutate(Number(e.target.value), {
                onError: (err) => toast.error(errorMessage(err)),
              })
            }
            data-testid="activity-retention"
          >
            {choices.map((d) => (
              <option key={d} value={d}>
                {t("retention.days", { count: d })}
              </option>
            ))}
          </select>
        )}
      </SettingsRow>
    </SettingsSection>
  );
}
