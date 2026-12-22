"use client";

import { useOwnCalendarList, useSharedCalendarList } from "@/hooks/useOwnCalendars";
import { useTranslations } from "@/lib/i18n";
import { cn } from "@/lib/utils";

/**
 * Which of Rave's calendars something goes into: "" (the default), "rave:<id>"
 * (another own calendar) or "shared:<share>" (a calendar another user shares
 * with Read and edit, when `shared` is on). Nothing shows while there is only
 * the default to choose.
 */
export function CalendarChoice({
  value,
  onChange,
  shared = false,
  className,
  testId,
}: {
  value: string;
  onChange: (value: string) => void;
  /** Also offer writable calendars shared with the user. */
  shared?: boolean;
  className?: string;
  testId?: string;
}) {
  const t = useTranslations("calendar.sharing");
  const tq = useTranslations("calendar.quickList");
  const own = useOwnCalendarList();
  const shares = useSharedCalendarList().filter((c) => shared && c.available && c.role === "write");
  if (own.length <= 1 && shares.length === 0) return null;
  return (
    <select
      aria-label={t("chooseCalendar")}
      value={value}
      onChange={(e) => onChange(e.target.value)}
      className={cn("rounded-md border border-border bg-background px-2 py-1 text-xs", className)}
      data-testid={testId}
    >
      <optgroup label={tq("myCalendars")}>
        {own.map((c) => (
          <option key={c.id} value={c.default ? "" : `rave:${c.id}`}>
            {c.name || tq("raveCalendar")}
          </option>
        ))}
      </optgroup>
      {shares.length > 0 && (
        <optgroup label={tq("sharedWithMe")}>
          {shares.map((c) => (
            <option key={c.share} value={`shared:${c.share}`}>
              {t("calendarOf", { name: c.name || t("ownersDefault"), owner: c.owner_name || c.owner_login })}
            </option>
          ))}
        </optgroup>
      )}
    </select>
  );
}

/** The create-event body fields for a `CalendarChoice` value. */
export function calendarChoiceBody(value: string): { calendar?: number; shared?: string } {
  if (value.startsWith("rave:")) return { calendar: Number(value.slice(5)) };
  if (value.startsWith("shared:")) return { shared: value.slice(7) };
  return {};
}
