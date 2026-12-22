"use client";

import { ChevronLeft, ChevronRight, Plus, Calendar, CalendarPlus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useCalendarStore } from "@/stores/useCalendarStore";
import { useSubscriptionDialog } from "@/hooks/useCalendarSubscriptions";
import { DrawerItem, TabDrawer } from "@/components/shared/TabDrawer";
import { CalendarQuickList, CalendarQuickListButton } from "./CalendarQuickList";
import {
  formatMonthYear,
  formatDayHeader,
  formatThreeDayRange,
} from "./calendarUtils";
import { useIsMobile } from "@/hooks/useIsMobile";
import { cn } from "@/lib/utils";
import { useTranslations } from "@/lib/i18n";

type CalendarHeaderProps = {
  onPrev: () => void;
  onNext: () => void;
  onToday: () => void;
};

export function CalendarHeader({ onPrev, onNext, onToday }: CalendarHeaderProps) {
  const selectedDate = useCalendarStore((s) => s.selectedDate);
  const viewMode = useCalendarStore((s) => s.viewMode);
  const setViewMode = useCalendarStore((s) => s.setViewMode);
  const openEventForm = useCalendarStore((s) => s.openEventForm);
  const isMobile = useIsMobile();
  const t = useTranslations("calendar");
  const tc = useTranslations("common");
  const tt = useTranslations("time");

  // Not memoized: the names follow the language (useTranslations re-renders on a change).
  const headerText =
    viewMode === "day"
      ? formatDayHeader(selectedDate)
      : viewMode === "week" && isMobile
        ? formatThreeDayRange(selectedDate)
        : formatMonthYear(selectedDate);

  const viewModes: Array<{ label: string; short: string; value: "month" | "week" | "day" }> = [
    { label: t("views.month"), short: t("views.monthShort"), value: "month" },
    { label: t("views.week"), short: t("views.weekShort"), value: "week" },
    { label: t("views.day"), short: t("views.dayShort"), value: "day" },
  ];

  return (
    <div className="flex items-center gap-2 border-b border-border px-3 py-2 md:px-4 md:py-3">
      {/* Where the nav rail is hidden: the calendars shown, subscriptions and Settings → Calendars. */}
      <TabDrawer title={t("title")} settingsTab="calendars" className="-my-2 -ml-2.5 md:-my-3">
        {(close) => (
          <>
            <CalendarQuickList className="mb-1 border-b border-sidebar-border pb-1" />
            <DrawerItem
              icon={<CalendarPlus className="size-4" />}
              label={t("subscriptions.dialogAdd")}
              onClick={() => {
                close();
                useSubscriptionDialog.getState().openNew();
              }}
            />
          </>
        )}
      </TabDrawer>
      {/* Calendar icon - desktop only shows label */}
      <div className="hidden items-center gap-2 md:flex">
        <Calendar className="size-5 text-primary" />
        <h1 className="text-base font-semibold text-foreground">{t("title")}</h1>
      </div>

      {/* Nav controls */}
      <div className="flex items-center gap-1">
        <Button variant="outline" size="sm" onClick={onToday} className="hidden md:inline-flex">
          {tt("today")}
        </Button>
        <Button variant="ghost" size="icon-sm" onClick={onPrev} aria-label={tc("previous")}>
          <ChevronLeft className="size-4" />
        </Button>
        <Button variant="ghost" size="icon-sm" onClick={onNext} aria-label={tc("next")}>
          <ChevronRight className="size-4" />
        </Button>
      </div>

      <span className="min-w-0 flex-1 truncate text-sm font-medium text-foreground">{headerText}</span>

      {/* View mode toggle */}
      <div className="flex rounded-md border border-input">
        {viewModes.map((m) => (
          <button
            key={m.value}
            type="button"
            onClick={() => setViewMode(m.value)}
            aria-label={m.label}
            aria-pressed={viewMode === m.value}
            className={cn(
              "h-8 px-2 text-xs font-medium transition-colors first:rounded-l-md last:rounded-r-md md:px-3",
              viewMode === m.value
                ? "bg-primary text-primary-foreground"
                : "bg-background text-muted-foreground hover:bg-accent",
            )}
          >
            <span className="md:hidden">{m.short}</span>
            <span className="hidden md:inline">{m.label}</span>
          </button>
        ))}
      </div>

      {/* Phones: back to today, as a calendar leaf with today's date. New
          events come from the floating button there, so the header's + is
          only shown on wider screens. */}
      <Button
        variant="outline"
        size="icon-sm"
        onClick={onToday}
        aria-label={tt("today")}
        title={tt("today")}
        className="relative md:hidden"
      >
        <Calendar className="size-5" />
        <span aria-hidden className="absolute inset-x-0 bottom-[7px] text-center text-[9px] font-bold leading-none">
          {new Date().getDate()}
        </span>
      </Button>

      {/* The calendars shown (where the drawer is not: it has the same list). */}
      <CalendarQuickListButton className="hidden lg:inline-flex" />

      {/* Add event */}
      <Button size="sm" onClick={() => openEventForm()} className="hidden gap-1.5 md:inline-flex" aria-label={t("newEvent")}>
        <Plus className="size-4" />
        <span>{t("eventButton")}</span>
      </Button>
    </div>
  );
}
