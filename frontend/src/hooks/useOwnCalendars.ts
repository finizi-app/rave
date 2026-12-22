"use client";

import { useMutation, useQuery, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { apiDelete, apiGet, apiPost, apiPut } from "@/lib/api";
import type { CalendarMember, CalendarShareLogEntry, CalendarsResponse, OwnCalendar, SharedCalendar, ShareRole } from "@/types/calendar";

/*
 * Rave's own calendars (several per user): the default one, where new events
 * go and which cannot be deleted, and any the user makes. Changes come back
 * at once from every device through the realtime `CalendarChanged`.
 */

export const calendarKeys = {
  calendars: ["calendar-calendars"] as const,
  members: (id: number) => ["calendar-members", id] as const,
  log: (id: number) => ["calendar-share-log", id] as const,
};

export function useOwnCalendars() {
  return useQuery({
    queryKey: calendarKeys.calendars,
    queryFn: () => apiGet<CalendarsResponse>("/calendar/calendars"),
    staleTime: 60_000,
  });
}

/** The user's own calendars, the default first (empty while loading). */
export function useOwnCalendarList(): OwnCalendar[] {
  const { data } = useOwnCalendars();
  return data?.own ?? NONE;
}

const NONE: OwnCalendar[] = [];
const NO_SHARES: SharedCalendar[] = [];

/** The calendars other users of this Rave share with the user (empty while loading). */
export function useSharedCalendarList(): SharedCalendar[] {
  const { data } = useOwnCalendars();
  return data?.shared_with_me ?? NO_SHARES;
}

/** What the calendar view and lists load again after a change to the calendars. */
export function invalidateCalendars(qc: QueryClient): void {
  qc.invalidateQueries({ queryKey: calendarKeys.calendars });
  qc.invalidateQueries({ queryKey: ["calendar-members"] });
  qc.invalidateQueries({ queryKey: ["calendar-share-log"] });
  qc.invalidateQueries({ queryKey: ["calendar-events"] });
  qc.invalidateQueries({ queryKey: ["calendar-event"] });
}

/** The realtime event (`{"type":"CalendarChanged","data":{calendars,removed}}`). */
export interface CalendarChangedEvent {
  type: "CalendarChanged";
  data?: { calendars?: string[]; removed?: string[] };
}

export function applyCalendarChanged(qc: QueryClient): void {
  invalidateCalendars(qc);
}

export function useCreateCalendar() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (body: { name: string; color: string }) => apiPost<OwnCalendar>("/calendar/calendars", body),
    onSuccess: () => invalidateCalendars(qc),
  });
}

export function useUpdateCalendar() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ id, ...body }: { id: number; name?: string; color?: string; default?: boolean; organizer_identity_id?: number }) =>
      apiPut<OwnCalendar>(`/calendar/calendars/${id}`, body),
    onSuccess: () => invalidateCalendars(qc),
  });
}

export function useDeleteCalendar() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (id: number) => apiDelete(`/calendar/calendars/${id}`),
    onSuccess: () => invalidateCalendars(qc),
  });
}

/*
 * Sharing an own calendar with other users of this Rave (P1): the owner adds
 * members by login with a role, changes the role or removes them (at once);
 * each member keeps their own colour and reminders and can leave.
 */

export function useCalendarMembers(id: number | null) {
  return useQuery({
    queryKey: calendarKeys.members(id ?? 0),
    queryFn: () => apiGet<{ members: CalendarMember[] }>(`/calendar/calendars/${id}/members`),
    enabled: id !== null,
    select: (d) => d.members,
  });
}

export function useCalendarShareLog(id: number | null, enabled = true) {
  return useQuery({
    queryKey: calendarKeys.log(id ?? 0),
    queryFn: () => apiGet<{ log: CalendarShareLogEntry[] }>(`/calendar/calendars/${id}/log`),
    enabled: id !== null && enabled,
    select: (d) => d.log,
  });
}

export function useAddCalendarMember() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ id, login, role }: { id: number; login: string; role: ShareRole }) =>
      apiPost<CalendarMember>(`/calendar/calendars/${id}/members`, { login, role }),
    onSuccess: () => invalidateCalendars(qc),
  });
}

export function useSetCalendarMemberRole() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ id, share, role }: { id: number; share: string; role: ShareRole }) =>
      apiPut<CalendarMember>(`/calendar/calendars/${id}/members/${encodeURIComponent(share)}`, { role }),
    onSuccess: () => invalidateCalendars(qc),
  });
}

export function useRemoveCalendarMember() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ id, share }: { id: number; share: string }) => apiDelete(`/calendar/calendars/${id}/members/${encodeURIComponent(share)}`),
    onSuccess: () => invalidateCalendars(qc),
  });
}

/** The member's own colour (`null`: the calendar's) and reminders (`null` as each event says, -1 off, n minutes). */
export function useUpdateSharedCalendar() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ share, ...body }: { share: string; color?: string | null; reminder?: number | null }) =>
      apiPut(`/calendar/shared/${encodeURIComponent(share)}`, body),
    onSuccess: () => invalidateCalendars(qc),
  });
}

export function useLeaveSharedCalendar() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (share: string) => apiDelete(`/calendar/shared/${encodeURIComponent(share)}`),
    onSuccess: () => invalidateCalendars(qc),
  });
}
