"use client";

import { useMemo } from "react";
import { Mail } from "lucide-react";
import { useCalendarEvent, useSchedulingInfo } from "@/hooks/useCalendar";
import { useTranslations } from "@/lib/i18n";
import type { CalendarEvent } from "@/types/calendar";
import { subscriptionCalendarId } from "./calendarUtils";

/** Which calendar the event is (or goes) in, for who mails its guests. */
export type SchedulingTarget = { calendar?: number | null; caldav?: number; shared?: boolean } | null;

/**
 * The calendar whose invitations Rave may send for an existing event: Rave's
 * own (`moveTo`: the one it is being moved to), or a CalDAV one (the server
 * tells whether it does that itself). Google and Outlook mail their guests
 * themselves; someone else's meeting is not the user's to send. In a
 * calendar shared with the user, only a meeting they made (from their own
 * account).
 */
export function eventSchedulingTarget(event: CalendarEvent | null | undefined, moveTo: number | null = null): SchedulingTarget {
  if (!event || event.source === "invite" || event.guest_copy) return null;
  if (event.shared) return event.shared.mails_guests ? { shared: true } : null;
  if (event.calendar_id !== undefined) return { calendar: moveTo ?? event.calendar_id };
  const caldavCalendar = event.source === "caldav" ? subscriptionCalendarId(event.id) : null;
  return caldavCalendar !== null ? { caldav: caldavCalendar } : null;
}

/** The guests' addresses of a stored event (its `attendees` JSON). */
export function storedGuests(event: CalendarEvent | null | undefined): string[] {
  if (!event) return [];
  try {
    const parsed: unknown = JSON.parse(event.attendees);
    return Array.isArray(parsed) ? parsed.filter((a): a is string => typeof a === "string" && a.includes("@")) : [];
  } catch {
    return [];
  }
}

/**
 * Under the guests of an event in a calendar Rave sends invitations for
 * (its own, a CalDAV one whose server does not): "Rave will email
 * invitations to 3 guests from alice@example.com", with a box to leave
 * this change unsent. When every guest was taken off (`removed`), the
 * cancellation they get, with the same box. Nothing for calendars whose
 * server tells the guests.
 */
export function InvitationNotice({
  target,
  guests,
  removed = [],
  editing,
  cancel = false,
  send,
  onSendChange,
}: {
  target: SchedulingTarget;
  /** The guests' addresses as typed. */
  guests: string[];
  /** Guests the event had that the form no longer has (they get a cancellation). */
  removed?: string[];
  editing: boolean;
  /** Deleting: the guests are emailed a cancellation. */
  cancel?: boolean;
  send: boolean;
  onSendChange: (send: boolean) => void;
}) {
  const t = useTranslations("calendar.invitations");
  const { data: info } = useSchedulingInfo(guests.length > 0 || removed.length > 0 ? target : null);
  if (!info || info.by !== "rave") return null;
  const from = info.from?.email ?? "";
  // The organizer among the guests is not mailed.
  const others = (list: string[]) => list.filter((g) => g.toLowerCase() !== from.toLowerCase()).length;
  const invited = others(guests);
  // No guest left: those taken off are told it is cancelled for them.
  const cancelling = cancel || (invited === 0 && others(removed) > 0);
  const count = invited > 0 ? invited : others(removed);
  if (count === 0) return null;
  if (info.demo) {
    return (
      <p className="flex items-start gap-2 text-xs text-muted-foreground" data-testid="invitation-notice">
        <Mail className="mt-0.5 size-3.5 shrink-0" />
        {t(cancelling ? "cancelDemo" : "demo")}
      </p>
    );
  }
  return (
    <div className="space-y-1 rounded-md bg-muted/50 p-2.5 text-xs" data-testid="invitation-notice">
      <p className="flex items-start gap-2 text-foreground">
        <Mail className="mt-0.5 size-3.5 shrink-0 text-muted-foreground" />
        <span className="min-w-0 break-words">
          {send ? t(cancelling ? "cancelNotice" : editing ? "noticeUpdate" : "notice", { count, from }) : t("notSending")}
        </span>
      </p>
      {!cancelling && count > info.limits.guests && <p className="text-destructive">{t("tooMany", { max: info.limits.guests })}</p>}
      <label className="flex items-center gap-2 pl-5 text-muted-foreground">
        <input
          type="checkbox"
          checked={send}
          onChange={(e) => onSendChange(e.target.checked)}
          className="size-3.5 accent-primary"
          data-testid="invitation-send"
        />
        {t("send")}
      </label>
    </div>
  );
}

/**
 * In the confirmation of deleting a meeting Rave sends invitations for: "Rave
 * will email a cancellation to 2 guests from alice@example.com", with a box
 * to delete it without telling them. Nothing for other events.
 */
export function CancellationNotice({
  event,
  send,
  onSendChange,
}: {
  event: CalendarEvent | null | undefined;
  send: boolean;
  onSendChange: (send: boolean) => void;
}) {
  const target = useMemo(() => eventSchedulingTarget(event), [event]);
  const guests = useMemo(() => storedGuests(event), [event]);
  return <InvitationNotice target={target} guests={guests} editing cancel send={send} onSendChange={onSendChange} />;
}

/** `CancellationNotice` for an event known only by its id (the calendar's context menu). */
export function CancellationNoticeFor({ eventId, send, onSendChange }: { eventId: string; send: boolean; onSendChange: (send: boolean) => void }) {
  const { data: event } = useCalendarEvent(eventId);
  return <CancellationNotice event={event} send={send} onSendChange={onSendChange} />;
}
