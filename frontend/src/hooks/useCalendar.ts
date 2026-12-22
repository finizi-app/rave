"use client";

import { useCallback } from "react";
import { useQuery, useMutation, useQueryClient } from "@tanstack/react-query";
import { isBusyBlock, labelBusyBlocks } from "@/components/calendar/calendarUtils";
import { useTranslations } from "@/lib/i18n";
import { apiGet, apiPost, apiPut, apiDelete } from "@/lib/api";
import { reportInvitations } from "@/lib/calendarInvitations";
import type {
  CalendarEvent,
  CalendarEventsResponse,
  CalendarSettings,
  CreateEventRequest,
  UpdateEventRequest,
  RecurrenceScope,
  InvitationsOutcome,
  SchedulingInfo,
  MeetingTemplate,
  MeetingTemplatesResponse,
} from "@/types/calendar";

/**
 * Events in a range. `background`: a page shown only beside the current one
 * (the calendar's swipe neighbours) - fetched once and kept, not polled.
 */
export function useCalendarEvents(start: string, end: string, { background = false }: { background?: boolean } = {}) {
  const t = useTranslations("calendar.sharing");
  // Busy blocks of free/busy calendars come without a title: "Busy" / "Tentative" here.
  const select = useCallback(
    (data: CalendarEventsResponse): CalendarEventsResponse => {
      const events = labelBusyBlocks(data.events, { busy: t("busy"), tentative: t("tentative") });
      return events === data.events ? data : { ...data, events };
    },
    [t],
  );
  return useQuery({
    select,
    queryKey: ["calendar-events", start, end],
    queryFn: () =>
      apiGet<CalendarEventsResponse>(
        `/calendar/events?start=${encodeURIComponent(start)}&end=${encodeURIComponent(end)}`,
      ),
    enabled: !!start && !!end,
    // Google calendars are synced in the background on each fetch (at most once a minute).
    refetchInterval: background ? false : 60_000,
    staleTime: background ? 60_000 : undefined,
  });
}

/** Whether an event id names a busy block of a free/busy calendar (`share:<share>:busy-<hash>`). */
export function isBusyBlockId(id: string | null): boolean {
  return !!id && /^share:[0-9a-f]{32}:busy-/.test(id);
}

/**
 * One event. A busy block is not fetched (the server knows no such event):
 * it is taken from the listings already loaded.
 */
export function useCalendarEvent(id: string | null) {
  const queryClient = useQueryClient();
  const t = useTranslations("calendar.sharing");
  const busy = isBusyBlockId(id);
  const listed = useQuery({
    queryKey: ["calendar-event", id],
    queryFn: () => apiGet<CalendarEvent>(`/calendar/events/${id}`),
    enabled: !!id && !busy,
  });
  if (!busy) return listed;
  let found: CalendarEvent | undefined;
  for (const [, data] of queryClient.getQueriesData<CalendarEventsResponse>({ queryKey: ["calendar-events"] })) {
    found = data?.events.find((e) => e.id === id && isBusyBlock(e));
    if (found) break;
  }
  const data = found ? labelBusyBlocks([found], { busy: t("busy"), tentative: t("tentative") })[0] : undefined;
  return { ...listed, data } as typeof listed;
}

export function useCreateEvent() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: CreateEventRequest) =>
      apiPost<CalendarEvent & { invitations?: InvitationsOutcome }>(
        "/calendar/events",
        body as unknown as Record<string, unknown>,
      ),
    onSuccess: (data) => {
      queryClient.invalidateQueries({ queryKey: ["calendar-events"] });
      reportInvitations(data?.invitations);
    },
  });
}

export function useUpdateEvent() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ id, scope, quiet, ...body }: UpdateEventRequest & { id: string; scope?: RecurrenceScope; quiet?: boolean }) =>
      apiPut<CalendarEvent & { invitations?: InvitationsOutcome }>(
        `/calendar/events/${id}${eventQuery(scope, quiet)}`,
        body as unknown as Record<string, unknown>,
      ),
    onSuccess: (data) => reportInvitations(data?.invitations),
    // Also after a failure: a CalDAV conflict has reloaded the event.
    onSettled: () => {
      queryClient.invalidateQueries({ queryKey: ["calendar-events"] });
      queryClient.invalidateQueries({ queryKey: ["calendar-event"] });
    },
  });
}

export function useDeleteEvent() {
  const queryClient = useQueryClient();
  return useMutation({
    /** An id, or an occurrence of a repeating event with which ones to delete. */
    mutationFn: (target: string | { id: string; scope?: RecurrenceScope; quiet?: boolean }) =>
      typeof target === "string"
        ? apiDelete<{ status: string; invitations?: InvitationsOutcome }>(`/calendar/events/${target}`)
        : apiDelete<{ status: string; invitations?: InvitationsOutcome }>(`/calendar/events/${target.id}${eventQuery(target.scope, target.quiet)}`),
    onSuccess: (data) => reportInvitations(data?.invitations),
    onSettled: () => {
      queryClient.invalidateQueries({ queryKey: ["calendar-events"] });
      queryClient.invalidateQueries({ queryKey: ["calendar-event"] });
    },
  });
}

/** `?scope=…&quiet=true` for a change or deletion ("" when neither). */
function eventQuery(scope?: RecurrenceScope, quiet?: boolean): string {
  const q = new URLSearchParams();
  if (scope) q.set("scope", scope);
  if (quiet) q.set("quiet", "true");
  const s = q.toString();
  return s ? `?${s}` : "";
}

/**
 * Who mails a calendar's guests and from which address: one of Rave's own
 * calendars (`calendar`, null: the default) or a CalDAV one (`caldav`).
 * `null`: nothing to ask (Google, Outlook).
 */
export function useSchedulingInfo(target: { calendar?: number | null; caldav?: number; shared?: boolean } | null) {
  const query = !target
    ? ""
    : target.shared
      ? "?shared=true"
      : target.caldav !== undefined
      ? `?caldav=${target.caldav}`
      : target.calendar != null
        ? `?calendar=${target.calendar}`
        : "";
  return useQuery({
    queryKey: ["calendar-scheduling", query],
    queryFn: () => apiGet<SchedulingInfo>(`/calendar/scheduling${query}`),
    enabled: !!target,
    staleTime: 60_000,
  });
}

export function useCalendarSettings() {
  return useQuery({
    queryKey: ["calendar-settings"],
    queryFn: () => apiGet<CalendarSettings>("/calendar/settings"),
  });
}

export function useUpdateCalendarSettings() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: Partial<CalendarSettings>) =>
      apiPut<CalendarSettings>(
        "/calendar/settings",
        body as Record<string, unknown>,
      ),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ["calendar-settings"] });
    },
  });
}

export function useMeetingTemplates() {
  return useQuery({
    queryKey: ["meeting-templates"],
    queryFn: () =>
      apiGet<MeetingTemplatesResponse>("/calendar/meeting-templates"),
  });
}

export function useCreateMeetingTemplate() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: {
      name: string;
      url_template: string;
      icon?: string;
    }) =>
      apiPost<MeetingTemplate>(
        "/calendar/meeting-templates",
        body as Record<string, unknown>,
      ),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ["meeting-templates"] });
    },
  });
}

export function useDeleteMeetingTemplate() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (id: number) =>
      apiDelete(`/calendar/meeting-templates/${id}`),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ["meeting-templates"] });
    },
  });
}

/** Google accounts and their calendars (Settings → Calendars). */
export interface GoogleCalendarsResponse {
  configured: boolean;
  accounts: {
    id: number;
    email: string;
    calendars: {
      calendar_id: string;
      summary: string;
      color: string | null;
      access_role: string;
      primary: boolean;
      selected: boolean;
    }[];
  }[];
}

export function useGoogleCalendars() {
  return useQuery({
    queryKey: ["google-calendars"],
    queryFn: () => apiGet<GoogleCalendarsResponse>("/calendar/google"),
    staleTime: 60_000,
  });
}

/** Extra details of a Google event (see `GET /calendar/events/{id}/details`). */
export interface GoogleEventDetails {
  html_link: string | null;
  conference: {
    name: string | null;
    entry_points: { kind: string; uri: string; label: string | null; pin: string | null }[];
  } | null;
  guests: {
    email: string;
    name: string | null;
    response: string;
    is_self: boolean;
    organizer: boolean;
    optional: boolean;
  }[];
  attachments: { url: string; title: string; mime_type: string | null; icon: string | null }[];
  my_response: string | null;
  ical_uid: string | null;
  summary: string;
  invitation: { folder: string; uid: number } | null;
}

export function useGoogleEventDetails(id: string | null) {
  return useQuery({
    queryKey: ["calendar-event-details", id],
    queryFn: () => apiGet<GoogleEventDetails>(`/calendar/events/${encodeURIComponent(id!)}/details`),
    enabled: !!id && id.startsWith("google:"),
    staleTime: 30_000,
  });
}

export function useRespondEvent() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ id, response }: { id: string; response: "accepted" | "tentative" | "declined" }) =>
      apiPost(`/calendar/events/${encodeURIComponent(id)}/respond`, { response }),
    onSuccess: (_, { id }) => {
      queryClient.invalidateQueries({ queryKey: ["calendar-event-details", id] });
      queryClient.invalidateQueries({ queryKey: ["calendar-events"] });
    },
  });
}
