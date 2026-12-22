"use client";

import { CalendarDays } from "lucide-react";
import { getEventColorClasses, resolveWeekStart } from "@/components/calendar/calendarUtils";
import { Switch } from "@/components/ui/switch";
import { useTaskLists } from "@/hooks/useTasks";
import { useHiddenCalendarTaskLists, useSetCalendarTaskList } from "@/hooks/useCalendarTaskLists";
import { cn } from "@/lib/utils";
import { formatWeekday } from "@/lib/i18n/format";
import { useCalendarSettings, useUpdateCalendarSettings } from "@/hooks/useCalendar";
import { useUiStore } from "@/stores/useUiStore";
import { useTranslations } from "@/lib/i18n";
import { SegmentedControl, SettingsPage, SettingsRow, SettingsSection } from "./SettingsUi";

/**
 * Which task lists' due tasks the calendar shows (all by default, so a new
 * list shows too); the same choice is in each list's settings in Tasks.
 */
function CalendarTaskLists() {
  const t = useTranslations("settings.calendars");
  const { data } = useTaskLists();
  const hidden = useHiddenCalendarTaskLists();
  const setShown = useSetCalendarTaskList();
  const lists = data?.lists ?? [];
  if (lists.length === 0) return null;
  return (
    <SettingsSection id="setting-calendar-tasks" title={t("tasksInCalendar")} description={t("tasksInCalendarDescription")}>
      {lists.map((l) => (
        <SettingsRow
          key={l.id}
          label={
            <span className="flex min-w-0 items-center gap-2">
              <span className={cn("size-2.5 shrink-0 rounded-full", getEventColorClasses(l.color).dot)} aria-hidden />
              <span className="min-w-0 truncate">{l.name}</span>
            </span>
          }
          description={l.account ?? undefined}
        >
          <Switch
            aria-label={t("showListInCalendar", { name: l.name })}
            checked={!hidden.has(l.id)}
            onChange={(on) => setShown(l.id, on)}
          />
        </SettingsRow>
      ))}
    </SettingsSection>
  );
}

/** How the calendar is shown. The calendars of Google accounts are under Accounts. */
export function CalendarSettings() {
  const t = useTranslations("settings.calendars");
  const tc = useTranslations("common");
  const { data: calSettings } = useCalendarSettings();
  const updateCalSettings = useUpdateCalendarSettings();

  return (
    <SettingsPage title={t("title")} description={t("description")}>
      <SettingsSection title={t("view")}>
        <SettingsRow id="setting-week-start" label={t("weekStart")}>
          <SegmentedControl
            ariaLabel={t("weekStart")}
            value={String(calSettings?.week_starts_on ?? -1)}
            options={[
              { value: "-1", label: t("weekStartAuto", { day: formatWeekday(resolveWeekStart(-1), "long") }) },
              { value: "1", label: t("monday") },
              { value: "0", label: t("sunday") },
            ]}
            onChange={(v) => updateCalSettings.mutate({ week_starts_on: Number(v) })}
          />
        </SettingsRow>
        <SettingsRow id="setting-week-numbers" label={t("weekNumbers")}>
          <SegmentedControl
            ariaLabel={t("weekNumbers")}
            value={(calSettings?.show_week_numbers ?? true) ? "show" : "hide"}
            options={[
              { value: "show", label: tc("show") },
              { value: "hide", label: tc("hide") },
            ]}
            onChange={(v) => updateCalSettings.mutate({ show_week_numbers: v === "show" })}
          />
        </SettingsRow>
      </SettingsSection>

      <CalendarTaskLists />

      <SettingsSection title={t("ownCalendars")} card={false}>
        <p className="text-sm text-muted-foreground" data-testid="own-calendars-hint">
          {t("ownCalendarsHint")}
        </p>
      </SettingsSection>

      <SettingsSection title={t("accountsMoved")} card={false}>
        <p className="text-sm text-muted-foreground">
          {t.rich("accountsMovedHint", {
            link: (chunks) => (
              <button
                type="button"
                className="inline-flex items-center gap-1 text-primary underline-offset-4 hover:underline"
                onClick={() => useUiStore.getState().setSettingsTab("accounts")}
              >
                <CalendarDays className="size-3.5" />
                {chunks}
              </button>
            ),
          })}
        </p>
      </SettingsSection>
    </SettingsPage>
  );
}
