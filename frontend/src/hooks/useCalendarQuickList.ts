"use client";

import { useCallback, useMemo } from "react";
import { useDisplayPreferences, useUpdateDisplayPreferences } from "@/hooks/useDisplayPreferences";
import { calendarOn, useGoogleCalendars } from "@/hooks/useGoogleCalendars";
import { useCalDavAccounts } from "@/hooks/useCalDavAccounts";
import { useGraphCalendars } from "@/hooks/useGraphCalendars";
import { useCalendarSubscriptions } from "@/hooks/useCalendarSubscriptions";
import { useTaskLists } from "@/hooks/useTasks";
import { useHiddenCalendarTaskLists } from "@/hooks/useCalendarTaskLists";
import { nearestEventColor } from "@/components/calendar/calendarUtils";
import { useOwnCalendars } from "@/hooks/useOwnCalendars";
import type { CalendarEvent, OwnCalendar, SharedCalendar } from "@/types/calendar";
import type { Task } from "@/types/task";

/*
 * The calendar's quick list (issue #171): calendars and task lists hidden
 * from the calendar view for now, with a checkbox each, kept with the user's
 * display preferences so the choice follows them to every device. Turning a
 * calendar off in Settings takes it out of Rave instead; such calendars are
 * not listed here at all.
 *
 * Calendars are named by typed keys the server checks
 * (`db::display_preferences::valid_calendar_quick_key`): `rave:<calendar>`
 * (Rave's own calendars by id; `rave:1` is the default made from the one
 * calendar there was before), `google:<account>:<calendar id>`,
 * `cal:<calendar>` (CalDAV, Microsoft, subscriptions), `tasks:<list>`, and
 * `share:<share>` for calendars other users of this Rave share with the user.
 */

const NONE: readonly string[] = [];

/** Rave's default calendar in the quick list before the calendars have loaded (V155 made it id 1). */
export const RAVE_CALENDAR_KEY = "rave:1";

/** The quick-list key of one of Rave's own calendars. */
export function ownCalendarKey(id: number): string {
  return `rave:${id}`;
}

/** The quick-list key of a calendar shared with the user. */
export function sharedCalendarKey(share: string): string {
  return `share:${share}`;
}

/** Where a group of the quick list comes from; "shared" holds the calendars other users share with this one. */
export type QuickCalendarSource = "rave" | "shared" | "google" | "caldav" | "microsoft" | "subscriptions" | "tasks";

/** One calendar or task list in the quick list. */
export interface QuickCalendar {
  key: string;
  /** Its name; null for Rave's own calendar, which the list names itself. */
  name: string | null;
  /** Palette name ("blue", "green"...), as its events are coloured. */
  color: string;
  /** One of Rave's own calendars: it can be renamed, recoloured and (not the default) deleted here. */
  own?: OwnCalendar;
  /** A calendar another user shares with this one: its owner, the user's colour and reminders, Leave. */
  shared?: SharedCalendar;
}

/** A heading of the quick list (an account or a kind of calendar) and its calendars. */
export interface QuickCalendarGroup {
  /** Unique among the groups (`google:<account>`, `caldav:<account>`, ...). */
  id: string;
  source: QuickCalendarSource;
  /** The account's name or address; null for the fixed groups, which the list names itself. */
  account: string | null;
  calendars: QuickCalendar[];
}

/** The quick-list key of a task list. */
export function taskListKey(id: number): string {
  return `tasks:${id}`;
}

/**
 * The quick-list keys of the calendars an event is in: what the server says,
 * else what its id tells (`cal:<calendar>:...`), else Rave's own for an id
 * that is not another calendar's. An older server's Google event has none,
 * and so is never hidden.
 */
export function eventCalendarKeys(e: Pick<CalendarEvent, "id" | "calendars" | "calendar_id">): readonly string[] {
  if (e.calendars && e.calendars.length > 0) return e.calendars;
  const cal = /^cal:(\d+):/.exec(e.id);
  if (cal) return [`cal:${cal[1]}`];
  if (e.id.startsWith("google:")) return NONE;
  return [e.calendar_id ? ownCalendarKey(e.calendar_id) : RAVE_CALENDAR_KEY];
}

/** The events the calendar view shows: those in at least one calendar not hidden in the quick list. */
export function shownEvents(events: readonly CalendarEvent[], hidden: ReadonlySet<string>): CalendarEvent[] {
  if (hidden.size === 0) return events as CalendarEvent[];
  return events.filter((e) => {
    const keys = eventCalendarKeys(e);
    return keys.length === 0 || keys.some((k) => !hidden.has(k));
  });
}

/** The tasks the calendar view shows: those on a list not hidden in the quick list. */
export function shownTasks(tasks: readonly Task[], hidden: ReadonlySet<string>): Task[] {
  return hidden.size === 0 ? [...tasks] : tasks.filter((t) => !hidden.has(taskListKey(t.list_id)));
}

/** The calendars and task lists hidden in the quick list. */
export function useQuickHiddenCalendars(): ReadonlySet<string> {
  const { data } = useDisplayPreferences();
  const hidden = data?.calendar_quick_hidden ?? NONE;
  return useMemo(() => new Set(hidden), [hidden]);
}

/** The calendar view's events without those of calendars hidden in the quick list. */
export function useShownEvents(events: readonly CalendarEvent[] | undefined): CalendarEvent[] {
  const hidden = useQuickHiddenCalendars();
  return useMemo(() => shownEvents(events ?? [], hidden), [events, hidden]);
}

/** Shows or hides one calendar; "Show only this" and "Show all" replace the whole choice. */
export function useQuickCalendarActions() {
  const { mutate } = useUpdateDisplayPreferences();
  const setShown = useCallback((key: string, shown: boolean) => mutate({ calendar_quick: { key, shown } }), [mutate]);
  const setHidden = useCallback((keys: readonly string[]) => mutate({ calendar_quick_hidden: [...keys] }), [mutate]);
  return { setShown, setHidden };
}

/**
 * The groups of the quick list: Rave's own calendars, the calendars other
 * users share with this one, each Google, CalDAV and Microsoft account's
 * calendars, the subscriptions, then the task lists the calendar shows. Only
 * what is on in Settings: a calendar turned off there is not in Rave's
 * calendar at all.
 */
export function useQuickCalendarGroups(): QuickCalendarGroup[] {
  const { data: google } = useGoogleCalendars();
  const { data: caldav } = useCalDavAccounts();
  const { data: graph } = useGraphCalendars();
  const { data: subs } = useCalendarSubscriptions();
  const { data: tasks } = useTaskLists();
  const offTaskLists = useHiddenCalendarTaskLists();
  const { data: own } = useOwnCalendars();
  return useMemo(() => {
    // Rave's own calendars; an unnamed one (the default) is named by the list.
    const mine: QuickCalendar[] = own
      ? own.own.map((c) => ({ key: ownCalendarKey(c.id), name: c.name || null, color: c.color, own: c }))
      : [{ key: RAVE_CALENDAR_KEY, name: null, color: "blue" }];
    const groups: QuickCalendarGroup[] = [{ id: "rave", source: "rave", account: null, calendars: mine }];
    const shared = (own?.shared_with_me ?? []).map((c) => ({ key: sharedCalendarKey(c.share), name: c.name || null, color: c.color, shared: c }));
    if (shared.length > 0) groups.push({ id: "shared", source: "shared", account: null, calendars: shared });
    for (const a of google?.accounts ?? []) {
      if (!calendarOn(a)) continue;
      const calendars = a.calendars
        .filter((c) => c.selected)
        .map((c) => ({ key: `google:${a.id}:${c.calendar_id}`, name: c.summary, color: nearestEventColor(c.color) }));
      if (calendars.length > 0) groups.push({ id: `google:${a.id}`, source: "google", account: a.email, calendars });
    }
    for (const a of caldav?.accounts ?? []) {
      if (!a.calendars_enabled) continue;
      const calendars = a.calendars.filter((c) => c.visible).map((c) => ({ key: `cal:${c.id}`, name: c.name, color: nearestEventColor(c.color) }));
      if (calendars.length > 0) groups.push({ id: `caldav:${a.id}`, source: "caldav", account: a.name || a.username, calendars });
    }
    for (const a of graph?.accounts ?? []) {
      const calendars = a.calendars.filter((c) => c.visible).map((c) => ({ key: `cal:${c.id}`, name: c.name, color: nearestEventColor(c.color) }));
      if (calendars.length > 0) groups.push({ id: `microsoft:${a.id}`, source: "microsoft", account: a.email, calendars });
    }
    const subscribed = (subs?.subscriptions ?? [])
      .filter((s) => s.visible)
      .map((s) => ({ key: `cal:${s.calendar_id}`, name: s.name || s.host, color: nearestEventColor(s.color) }));
    if (subscribed.length > 0) groups.push({ id: "subscriptions", source: "subscriptions", account: null, calendars: subscribed });
    const lists = (tasks?.lists ?? [])
      .filter((l) => !offTaskLists.has(l.id))
      .map((l) => ({ key: taskListKey(l.id), name: l.name, color: nearestEventColor(l.color) }));
    if (lists.length > 0) groups.push({ id: "tasks", source: "tasks", account: null, calendars: lists });
    return groups;
  }, [google, caldav, graph, subs, tasks, offTaskLists, own]);
}
