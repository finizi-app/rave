import { appLocale } from "@/lib/dateLocale";
import { capitalizeFirst, formatCalendarDate, formatClock, formatDateRange, formatWeekday } from "@/lib/i18n/format";
/**
 * Calendar utility functions for date manipulation and formatting.
 */

/**
 * Preset event colors: a tinted background with a coloured edge and dark (or,
 * in dark mode, light) text, so titles stay readable. `dot` is the full colour
 * for swatches and accents.
 */
export const EVENT_COLORS = [
  { value: "blue", bg: "bg-blue-500/20 border-l-[3px] border-blue-500", text: "text-blue-900 dark:text-blue-100", dot: "bg-blue-500" },
  { value: "red", bg: "bg-red-500/20 border-l-[3px] border-red-500", text: "text-red-900 dark:text-red-100", dot: "bg-red-500" },
  { value: "green", bg: "bg-green-500/20 border-l-[3px] border-green-500", text: "text-green-900 dark:text-green-100", dot: "bg-green-500" },
  { value: "yellow", bg: "bg-yellow-500/20 border-l-[3px] border-yellow-500", text: "text-yellow-900 dark:text-yellow-100", dot: "bg-yellow-500" },
  { value: "purple", bg: "bg-purple-500/20 border-l-[3px] border-purple-500", text: "text-purple-900 dark:text-purple-100", dot: "bg-purple-500" },
  { value: "pink", bg: "bg-pink-500/20 border-l-[3px] border-pink-500", text: "text-pink-900 dark:text-pink-100", dot: "bg-pink-500" },
  { value: "orange", bg: "bg-orange-500/20 border-l-[3px] border-orange-500", text: "text-orange-900 dark:text-orange-100", dot: "bg-orange-500" },
  { value: "teal", bg: "bg-teal-500/20 border-l-[3px] border-teal-500", text: "text-teal-900 dark:text-teal-100", dot: "bg-teal-500" },
] as const;

/**
 * Events Rave cannot change: from a read-only Google calendar, a calendar
 * subscription or a CalDAV calendar the server does not let the user write to.
 */
export function isReadOnlyEvent(ev: { source: string }): boolean {
  return (
    ev.source === "google-readonly" ||
    ev.source === "subscription" ||
    ev.source === "caldav-readonly" ||
    ev.source === "graph-readonly" ||
    ev.source === "shared-readonly" ||
    isBusyBlock(ev)
  );
}

/**
 * A busy block of a calendar another user shares "Free/busy only": its
 * times and whether it is tentative, nothing else (the server sends no
 * title, place, notes, guests or colour). Shown hatched as *Busy*.
 */
export function isBusyBlock(ev: { source: string }): boolean {
  return ev.source === "shared-freebusy";
}

/** The colour name busy blocks are given (see getEventColorClasses). */
export const BUSY_COLOR = "busy";

/** Neutral hatched look of a busy block (`.calendar-busy-hatch` in globals.css). */
const BUSY_CLASSES = {
  bg: "calendar-busy-hatch border-l-[3px] border-dashed border-muted-foreground",
  text: "text-foreground",
  dot: "calendar-busy-hatch border border-muted-foreground/60",
} as const;

/**
 * Busy blocks with their shown title (*Busy* / *Tentative*) and the busy
 * colour, the other events as they are (the same array when there are none).
 */
export function labelBusyBlocks<E extends { source: string; status: string; title: string; color: string | null }>(
  events: E[],
  labels: { busy: string; tentative: string },
): E[] {
  if (!events.some(isBusyBlock)) return events;
  return events.map((e) =>
    isBusyBlock(e) ? { ...e, title: e.status === "tentative" ? labels.tentative : labels.busy, color: BUSY_COLOR } : e,
  );
}

/** Whether an event is an occurrence of a repeating series. */
export function isRecurringEvent(ev: { series_id?: string; recurrence_rule?: string | null }): boolean {
  return !!(ev.series_id || ev.recurrence_rule);
}

/** The calendar of a subscribed or CalDAV calendar's event (`cal:<calendar>:<event>`), or null. */
export function subscriptionCalendarId(id: string): number | null {
  const m = /^cal:(\d+):/.exec(id);
  return m ? Number(m[1]) : null;
}

/** Reminder options in minutes before the event (null: none). */
export const REMINDER_OPTIONS = [null, 5, 15, 30, 60, 1440] as const;

/** The palette's colours as RGB (Tailwind 500 shades, as the server's `calendar::store::PALETTE`). */
const PALETTE_RGB: ReadonlyArray<readonly [string, number, number, number]> = [
  ["blue", 0x3b, 0x82, 0xf6],
  ["red", 0xef, 0x44, 0x44],
  ["green", 0x22, 0xc5, 0x5e],
  ["yellow", 0xea, 0xb3, 0x08],
  ["purple", 0xa8, 0x55, 0xf7],
  ["pink", 0xec, 0x48, 0x99],
  ["orange", 0xf9, 0x73, 0x16],
  ["teal", 0x14, 0xb8, 0xa6],
];

/**
 * A palette colour name as it is, or the palette colour nearest to a
 * `#rrggbb` calendar colour (as the server colours a Google calendar's
 * events); "blue" for anything else.
 */
export function nearestEventColor(color: string | null | undefined): string {
  if (!color) return "blue";
  if (PALETTE_RGB.some(([name]) => name === color)) return color;
  const m = /^#?([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(color);
  if (!m) return "blue";
  const [r, g, b] = [m[1], m[2], m[3]].map((h) => parseInt(h, 16));
  let best = "blue";
  let bestDistance = Infinity;
  for (const [name, pr, pg, pb] of PALETTE_RGB) {
    const d = (r - pr) ** 2 + (g - pg) ** 2 + (b - pb) ** 2;
    if (d < bestDistance) {
      best = name;
      bestDistance = d;
    }
  }
  return best;
}

/** Get the color classes for an event by its color value. */
export function getEventColorClasses(color: string | null): {
  bg: string;
  text: string;
  dot: string;
} {
  if (color === BUSY_COLOR) return { ...BUSY_CLASSES };
  const found = EVENT_COLORS.find((c) => c.value === color) ?? EVENT_COLORS[0];
  return { bg: found.bg, text: found.text, dot: found.dot };
}

/** Get days in a month grid (including padding days from prev/next months). */
export function getMonthGrid(
  year: number,
  month: number,
  weekStartsOn: number,
): Date[] {
  const firstDay = new Date(year, month, 1);
  const lastDay = new Date(year, month + 1, 0);

  // Day of week for the first of the month (0=Sun, 6=Sat)
  let startOffset = firstDay.getDay() - weekStartsOn;
  if (startOffset < 0) startOffset += 7;

  const days: Date[] = [];

  // Previous month padding
  for (let i = startOffset - 1; i >= 0; i--) {
    const d = new Date(year, month, -i);
    days.push(d);
  }

  // Current month days
  for (let d = 1; d <= lastDay.getDate(); d++) {
    days.push(new Date(year, month, d));
  }

  // Next month padding to fill the grid (always show 6 rows = 42 cells)
  while (days.length < 42) {
    const nextDay = new Date(year, month + 1, days.length - startOffset - lastDay.getDate() + 1);
    days.push(nextDay);
  }

  return days;
}

/** Get the 7 days of a week that contains the given date. */
export function getWeekDays(date: Date, weekStartsOn: number): Date[] {
  const d = new Date(date);
  let dayOfWeek = d.getDay() - weekStartsOn;
  if (dayOfWeek < 0) dayOfWeek += 7;

  const start = new Date(d);
  start.setDate(d.getDate() - dayOfWeek);

  const days: Date[] = [];
  for (let i = 0; i < 7; i++) {
    const day = new Date(start);
    day.setDate(start.getDate() + i);
    days.push(day);
  }
  return days;
}

/** Abbreviated day names in the language shown ("Mon" / "Mån"), starting from the given week start. */
export function getDayNames(weekStartsOn: number): string[] {
  return Array.from({ length: 7 }, (_, i) => capitalizeFirst(formatWeekday(i + weekStartsOn, "short")));
}

/** Check if two dates are the same calendar day. */
export function isSameDay(a: Date, b: Date): boolean {
  return (
    a.getFullYear() === b.getFullYear() &&
    a.getMonth() === b.getMonth() &&
    a.getDate() === b.getDate()
  );
}

/** Check if a date is today. */
export function isToday(date: Date): boolean {
  return isSameDay(date, new Date());
}

/** Format a date as YYYY-MM-DD. */
export function formatDateISO(date: Date): string {
  const y = date.getFullYear();
  const m = String(date.getMonth() + 1).padStart(2, "0");
  const d = String(date.getDate()).padStart(2, "0");
  return `${y}-${m}-${d}`;
}

/** Format a date as YYYY-MM-DDTHH:mm. */
export function formatDateTimeLocal(date: Date): string {
  const y = date.getFullYear();
  const mo = String(date.getMonth() + 1).padStart(2, "0");
  const d = String(date.getDate()).padStart(2, "0");
  const h = String(date.getHours()).padStart(2, "0");
  const mi = String(date.getMinutes()).padStart(2, "0");
  return `${y}-${mo}-${d}T${h}:${mi}`;
}

/**
 * Format time from a datetime string using the browser locale.
 * "24h" forces a 24-hour clock; any other value (including the "12h"
 * DB default, which has no settings UI) follows the locale.
 */
export function formatTime(
  dateStr: string,
  format: string = "auto",
): string {
  const date = new Date(dateStr);
  if (isNaN(date.getTime())) return dateStr;
  return formatClock(date, format === "24h");
}

/** Month and year for the header: "December 2026" (capitalised in Swedish too). */
export function formatMonthYear(date: Date): string {
  return capitalizeFirst(formatCalendarDate(date, "monthYear"));
}

/** The day view's header: "Friday, December 4, 2026" / "Fredag 4 december 2026". */
export function formatDayHeader(date: Date): string {
  return capitalizeFirst(formatCalendarDate(date, "full"));
}

/** Get the start of the visible range for month view. */
export function getMonthViewRange(
  year: number,
  month: number,
  weekStartsOn: number,
): { start: string; end: string } {
  const grid = getMonthGrid(year, month, weekStartsOn);
  const first = grid[0];
  const last = grid[grid.length - 1];
  return {
    start: `${formatDateISO(first)}T00:00:00`,
    end: `${formatDateISO(last)}T23:59:59`,
  };
}

/** Get the visible range for a week view. */
export function getWeekViewRange(
  date: Date,
  weekStartsOn: number,
): { start: string; end: string } {
  const days = getWeekDays(date, weekStartsOn);
  return {
    start: `${formatDateISO(days[0])}T00:00:00`,
    end: `${formatDateISO(days[6])}T23:59:59`,
  };
}

/** Get the visible range for a day view. */
export function getDayViewRange(date: Date): { start: string; end: string } {
  const iso = formatDateISO(date);
  return {
    start: `${iso}T00:00:00`,
    end: `${iso}T23:59:59`,
  };
}

/** Hours array 0-23 for time grid. */
export function getHours(): number[] {
  return Array.from({ length: 24 }, (_, i) => i);
}

/** An event augmented with layout data from layoutEvents. */
export type LaidOutEvent<T> = T & {
  top: number;
  height: number;
  column: number;
  totalColumns: number;
};

/** A group of overflow events (column >= cap) with all events in their time band. */
export type OverflowGroup<T> = {
  /** Events hidden due to column cap. */
  hidden: LaidOutEvent<T>[];
  /** All events (visible + hidden) overlapping this group's time band - shown in the popover. */
  all: LaidOutEvent<T>[];
  /** Pixel top of the earliest hidden event - where to place the chip. */
  top: number;
};

/**
 * Given laid-out events and a column cap, returns groups of hidden events
 * (column >= cap) for rendering overflow "+N" chips.
 */
export function getOverflowGroups<T extends { start_time: string; end_time: string }>(
  laidOut: LaidOutEvent<T>[],
  cap: number,
): OverflowGroup<T>[] {
  const hidden = laidOut.filter((ev) => ev.column >= cap);
  if (hidden.length === 0) return [];

  // Connected components among hidden events (by pixel overlap)
  const visited = new Set<number>();
  const components: LaidOutEvent<T>[][] = [];

  for (let i = 0; i < hidden.length; i++) {
    if (visited.has(i)) continue;
    const comp: LaidOutEvent<T>[] = [];
    const stack = [i];
    while (stack.length) {
      const idx = stack.pop()!;
      if (visited.has(idx)) continue;
      visited.add(idx);
      comp.push(hidden[idx]);
      for (let j = 0; j < hidden.length; j++) {
        if (!visited.has(j)) {
          const a = hidden[idx], b = hidden[j];
          if (a.top < b.top + b.height && b.top < a.top + a.height) stack.push(j);
        }
      }
    }
    components.push(comp);
  }

  return components.map((comp) => {
    const minTop = Math.min(...comp.map((e) => e.top));
    const maxBottom = Math.max(...comp.map((e) => e.top + e.height));
    const all = laidOut.filter((ev) => ev.top < maxBottom && ev.top + ev.height > minTop);
    return { hidden: comp, all, top: minTop };
  });
}

/**
 * Assigns non-overlapping columns to a set of timed events for a single day.
 * Returns each event augmented with its pixel position, column index, and
 * total number of columns in its overlap group - enough to render side-by-side.
 */
export function layoutEvents<T extends { start_time: string; end_time: string }>(
  events: T[],
  day: Date,
): LaidOutEvent<T>[] {
  if (events.length === 0) return [];

  const positioned: LaidOutEvent<T>[] = events.map((ev) => ({
    ...ev,
    ...getEventPosition(ev.start_time, ev.end_time, day),
    column: 0,
    totalColumns: 1,
  }));

  // Sort by start time; longer events first when tied (more stable layout)
  positioned.sort((a, b) => a.top - b.top || b.height - a.height);

  // Greedy column assignment: columnEnds[i] = bottom pixel of last event in column i
  const columnEnds: number[] = [];
  for (const ev of positioned) {
    const col = columnEnds.findIndex(end => end <= ev.top);
    if (col === -1) {
      ev.column = columnEnds.length;
      columnEnds.push(ev.top + ev.height);
    } else {
      ev.column = col;
      columnEnds[col] = ev.top + ev.height;
    }
  }

  // totalColumns per event = highest column index among all events it overlaps + 1
  for (const ev of positioned) {
    let maxCol = ev.column;
    for (const other of positioned) {
      if (other !== ev && ev.top < other.top + other.height && other.top < ev.top + ev.height) {
        maxCol = Math.max(maxCol, other.column);
      }
    }
    ev.totalColumns = maxCol + 1;
  }

  return positioned;
}

/** Get 3 days starting from the given date (selected day + 2 forward). */
export function getThreeDays(date: Date): Date[] {
  return [0, 1, 2].map((i) => {
    const d = new Date(date);
    d.setDate(date.getDate() + i);
    return d;
  });
}

/** Get the visible range for a 3-day view. */
export function getThreeDayRange(date: Date): { start: string; end: string } {
  const days = getThreeDays(date);
  return {
    start: `${formatDateISO(days[0])}T00:00:00`,
    end: `${formatDateISO(days[2])}T23:59:59`,
  };
}

/** A 3-day range for the header in the language shown ("Jun 28 – 30" / "28–30 juni"). */
export function formatThreeDayRange(date: Date): string {
  const days = getThreeDays(date);
  return formatDateRange(days[0], days[2]);
}

/** Calculate top position and height for an event in a time grid. */
export function getEventPosition(
  startTime: string,
  endTime: string,
  dayStart: Date,
): { top: number; height: number } {
  const start = new Date(startTime);
  const end = new Date(endTime);

  const dayStartMs = new Date(dayStart).setHours(0, 0, 0, 0);
  const dayEndMs = dayStartMs + 24 * 60 * 60 * 1000;

  const effectiveStart = Math.max(start.getTime(), dayStartMs);
  const effectiveEnd = Math.min(end.getTime(), dayEndMs);

  const startMinutes = (effectiveStart - dayStartMs) / (1000 * 60);
  const durationMinutes = (effectiveEnd - effectiveStart) / (1000 * 60);

  // Each hour = 60px
  const pixelsPerMinute = 60 / 60;
  return {
    top: startMinutes * pixelsPerMinute,
    height: Math.max(durationMinutes * pixelsPerMinute, 20),
  };
}

/** ISO 8601 week number (weeks start on Monday; week 1 holds the year's first Thursday). */
export function isoWeek(date: Date): number {
  const d = new Date(Date.UTC(date.getFullYear(), date.getMonth(), date.getDate()));
  const day = d.getUTCDay() || 7;
  d.setUTCDate(d.getUTCDate() + 4 - day);
  const yearStart = new Date(Date.UTC(d.getUTCFullYear(), 0, 1));
  return Math.ceil(((d.getTime() - yearStart.getTime()) / 86_400_000 + 1) / 7);
}

/**
 * A stored event time as the form's `datetime-local` value (`YYYY-MM-DDTHH:MM`).
 * Times with a zone (Google events are kept in UTC, `...Z`) are shown in the
 * reader's local time; Rav's own events are already local.
 */
export function toLocalInput(value: string): string {
  if (!/(Z|[+-]\d{2}:?\d{2})$/.test(value)) return value.slice(0, 16);
  const d = new Date(value);
  if (isNaN(d.getTime())) return value.slice(0, 16);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function parseLocalInput(v: string): Date | null {
  const m = v.match(/^(\d{4})-(\d{2})-(\d{2})(?:T(\d{2}):(\d{2}))?$/);
  if (!m) return null;
  return new Date(+m[1], +m[2] - 1, +m[3], m[4] ? +m[4] : 0, m[5] ? +m[5] : 0);
}

function formatLocalInput(d: Date, dateOnly: boolean): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  const date = `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
  return dateOnly ? date : `${date}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/**
 * The end after the start moved from `oldStart` to `newStart`: the event keeps
 * its length, so moving the start never leaves the end before it.
 */
export function shiftEnd(oldStart: string, oldEnd: string, newStart: string): string {
  const s0 = parseLocalInput(oldStart);
  const e0 = parseLocalInput(oldEnd);
  const s1 = parseLocalInput(newStart);
  if (!s0 || !e0 || !s1) return oldEnd;
  const length = Math.max(0, e0.getTime() - s0.getTime());
  return formatLocalInput(new Date(s1.getTime() + length), !newStart.includes("T"));
}

/**
 * The first day of the week from the setting (0 Sunday, 1 Monday, 6 Saturday),
 * or, for -1 (Automatic, the default), from the language and region: Monday in
 * Swedish and most of Europe, Sunday in en-US.
 */
export function resolveWeekStart(setting: number | undefined, locale: string = appLocale()): number {
  if (setting !== undefined && setting >= 0 && setting <= 6) return setting;
  try {
    const loc = new Intl.Locale(locale) as Intl.Locale & {
      getWeekInfo?: () => { firstDay: number };
      weekInfo?: { firstDay: number };
    };
    const first = loc.getWeekInfo?.().firstDay ?? loc.weekInfo?.firstDay;
    if (first) return first % 7;
  } catch {
    // Older engines: fall through.
  }
  return /^en(-(US|CA|PH))?$/i.test(locale) ? 0 : 1;
}
