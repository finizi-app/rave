"use client";

import { EventDescription } from "./EventDescription";
import { useEffect, useMemo, useRef, useState } from "react";
import { AnimatePresence } from "framer-motion";
import {
  MapPin,
  Clock,
  Users,
  Video,
  Pencil,
  Trash2,
  ExternalLink,
  Repeat,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Chip } from "@/components/ui/Chip";
import { useCalendarStore } from "@/stores/useCalendarStore";
import { useUiStore } from "@/stores/useUiStore";
import { useAuthStore } from "@/stores/useAuthStore";
import { useCalendarEvent, useDeleteEvent } from "@/hooks/useCalendar";
import { formatTime, getEventColorClasses, isReadOnlyEvent, isRecurringEvent, subscriptionCalendarId } from "./calendarUtils";
import { RecurringScope } from "./RecurringScope";
import { useCalendarSubscriptions } from "@/hooks/useCalendarSubscriptions";
import { caldavOrigin, useCalDavAccounts } from "@/hooks/useCalDavAccounts";
import { graphOrigin, useGraphCalendars } from "@/hooks/useGraphCalendars";
import { InvitationAnswer } from "./InvitationAnswer";
import { CancellationNotice } from "./InvitationNotice";
import { GoogleEventExtras } from "./GoogleEventExtras";
import { useIsMobile } from "@/hooks/useIsMobile";
import { EventWindow } from "./EventWindow";
import { createScaleFadeVariants } from "@/lib/motion/variants";
import { AnimatedDiv } from "@/lib/motion/AnimatedDiv";
import { cn } from "@/lib/utils";
import { useTranslations } from "@/lib/i18n";
import { formatCalendarDate, formatDateRange as formatDayRange } from "@/lib/i18n/format";
import { describeRecurrence } from "@/lib/recurrence";
import { safeLink } from "@/lib/safeLink";

/** A guest's answer (iCalendar PARTSTAT) as a key of `calendar.invitations.partstat`. */
function partstatKey(partstat: string): "accepted" | "declined" | "tentative" | "delegated" | "needsAction" {
  switch (partstat.toUpperCase()) {
    case "ACCEPTED":
      return "accepted";
    case "DECLINED":
      return "declined";
    case "TENTATIVE":
      return "tentative";
    case "DELEGATED":
      return "delegated";
    default:
      return "needsAction";
  }
}

/** Props for the EventDetail component. */
type EventDetailProps = {
  timeFormat: string;
};

export function EventDetail({ timeFormat }: EventDetailProps) {
  const t = useTranslations("calendar");
  const td = useTranslations("calendar.detail");
  const tf = useTranslations("calendar.form");
  const ts = useTranslations("calendar.subscriptions");
  const tsh = useTranslations("calendar.sharing");
  const me = useAuthStore((s) => s.activeAccount()?.email)?.toLowerCase();
  const tc = useTranslations("common");
  const ti = useTranslations("calendar.invitations");
  const selectedEvent = useCalendarStore((s) => s.selectedEvent);
  const selectEvent = useCalendarStore((s) => s.selectEvent);
  const isMobile = useIsMobile();
  const openEventForm = useCalendarStore((s) => s.openEventForm);
  const effectiveAnimationMode = useUiStore((s) => s.effectiveAnimationMode);
  const deleteConfirmMotion = useMemo(() => createScaleFadeVariants(effectiveAnimationMode), [effectiveAnimationMode]);

  const { data: event } = useCalendarEvent(selectedEvent);
  const { data: subscriptions } = useCalendarSubscriptions();
  const fromSubscription = event?.source === "subscription";
  const tdav = useTranslations("calendar.caldav");
  const { data: caldav } = useCalDavAccounts();
  const fromCalDav = event?.source === "caldav" || event?.source === "caldav-readonly";
  const caldavFrom = fromCalDav ? caldavOrigin(caldav?.accounts, subscriptionCalendarId(event.id)) : null;
  const { data: graph } = useGraphCalendars();
  const fromGraph = event?.source === "graph" || event?.source === "graph-readonly";
  const graphFrom = fromGraph ? graphOrigin(graph?.accounts, subscriptionCalendarId(event.id)) : null;
  const subscriptionName = fromSubscription
    ? subscriptions?.subscriptions.find((s) => s.calendar_id === subscriptionCalendarId(event.id))?.name
    : undefined;
  const deleteEvent = useDeleteEvent();

  const [deleteConfirmOpen, setDeleteConfirmOpen] = useState(false);
  // Whether deleting a meeting emails its guests a cancellation (where Rave sends them).
  const [sendCancel, setSendCancel] = useState(true);
  const quiet = sendCancel ? undefined : true;
  const deleteConfirmRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!deleteConfirmOpen) return;
    function handleClick(e: MouseEvent) {
      if (deleteConfirmRef.current && !deleteConfirmRef.current.contains(e.target as Node)) {
        setDeleteConfirmOpen(false);
      }
    }
    document.addEventListener("mousedown", handleClick);
    return () => document.removeEventListener("mousedown", handleClick);
  }, [deleteConfirmOpen]);

  const attendees = useMemo(() => {
    if (!event) return [];
    try {
      const parsed = JSON.parse(event.attendees);
      return Array.isArray(parsed) ? parsed : [];
    } catch {
      return [];
    }
  }, [event]);

  // Imported events carry any URL; only http(s) becomes a link.
  const meetingUrl = safeLink(event?.meeting_url);

  const handleEdit = () => {
    if (!event) return;
    selectEvent(null);
    openEventForm(event.id);
  };

  const formatDateRange = () => {
    if (!event) return "";
    const start = new Date(event.start_time);
    if (event.all_day) {
      // "Fri, Dec 4" or "Fri, Dec 4 – Sun, Dec 6" ("fre 4 dec.–sön 6 dec.")
      return formatDayRange(start, new Date(event.end_time), "weekdayDayMonth");
    }
    const dateStr = formatCalendarDate(start, "weekdayDayMonth");
    return `${dateStr}, ${formatTime(event.start_time, timeFormat)} – ${formatTime(event.end_time, timeFormat)}`;
  };

  if (typeof document === "undefined") return null;

  const isOpen = !!(selectedEvent && event);
  const colors = event ? getEventColorClasses(event.color) : null;

  return (
    // Desktop: the same movable window as the event form (same place and
    // size), so Edit only changes what the window shows.
    <EventWindow
      open={isOpen}
      onClose={() => selectEvent(null)}
      isMobile={isMobile}
      title={event?.title}
      titleClassName="line-clamp-2 pr-8 text-lg font-semibold text-foreground"
      colorClass={colors?.dot}
      testId="calendar-event-detail"
      padClassName="px-5"
      bodyClassName="pb-5"
      panelClassName="overflow-y-auto"
      mobileClassName="max-w-md"
      onEscapeKeyDown={(e) => {
        // The delete question first, then the event.
        if (!deleteConfirmOpen) return;
        e.preventDefault();
        setDeleteConfirmOpen(false);
      }}
    >
      {event && (
        <>
        {/* Details */}
        <div className="space-y-3">
          <div className="flex items-center gap-2 text-sm text-foreground">
            <Clock className="size-4 shrink-0 text-muted-foreground" />
            <span>{formatDateRange()}</span>
            {event!.all_day && <Chip variant="muted">{t("allDay")}</Chip>}
          </div>

          {event!.recurrence_rule && (
            <div className="flex items-center gap-2 text-sm text-foreground">
              <Repeat className="size-4 shrink-0 text-muted-foreground" aria-label={td("repeats")} />
              <span>{describeRecurrence(event!.recurrence_rule, new Date(event!.start_time))}</span>
            </div>
          )}

          {event!.location && (
            <div className="flex items-start gap-2 text-sm text-foreground">
              <MapPin className="mt-0.5 size-4 shrink-0 text-muted-foreground" />
              <span className="break-words">{event!.location}</span>
            </div>
          )}

          {meetingUrl && !event!.source.startsWith("google") && (
            <div className="flex items-center gap-2 text-sm">
              <Video className="size-4 shrink-0 text-muted-foreground" />
              <a
                href={meetingUrl}
                target="_blank"
                rel="noopener noreferrer"
                className="inline-flex items-center gap-1 truncate text-primary hover:underline"
              >
                {fromSubscription || fromCalDav ? ts("eventLink") : td("joinMeeting")}
                <ExternalLink className="size-3 shrink-0" />
              </a>
            </div>
          )}

          {event!.source.startsWith("google") && (
            <GoogleEventExtras id={event!.id} onClose={() => selectEvent(null)} />
          )}

          {(event!.guests?.length ?? 0) > 0 ? (
            // A meeting the user organizes in Rave's calendars: the guests' answers.
            <div className="flex items-start gap-2 text-sm text-foreground" data-testid="event-guests">
              <Users className="mt-0.5 size-4 shrink-0 text-muted-foreground" aria-label={ti("guests")} />
              <div className="min-w-0 space-y-0.5">
                {event!.guests!.map((g) => (
                  <div key={g.email} className="flex flex-wrap items-baseline gap-x-2 text-sm">
                    <span className="break-all">{g.email}</span>
                    <span className={cn("text-xs", g.partstat === "DECLINED" ? "text-destructive" : "text-muted-foreground")}>
                      {ti(`partstat.${partstatKey(g.partstat)}`)}
                    </span>
                  </div>
                ))}
              </div>
            </div>
          ) : attendees.length > 0 && !event!.source.startsWith("google") && (
            <div className="flex items-start gap-2 text-sm text-foreground">
              <Users className="mt-0.5 size-4 shrink-0 text-muted-foreground" />
              <div className="space-y-0.5">
                {attendees.map((email: string) => (
                  <div key={email} className="break-all text-sm">{email}</div>
                ))}
              </div>
            </div>
          )}

          {event!.organizer && (
            <div className="truncate text-xs text-muted-foreground">
              {td("organizer", { name: event!.organizer })}
            </div>
          )}

          {event!.description && (
            <div className="mt-3 max-h-40 overflow-y-auto rounded-md bg-muted/50 p-3 text-sm text-foreground whitespace-pre-wrap">
              <EventDescription text={event!.description} />
            </div>
          )}

          {event!.my_response && !event!.source.startsWith("google") && (
            <InvitationAnswer id={event!.id} current={event!.my_response} />
          )}

          {event!.guest_copy && (
            <div className="text-xs text-muted-foreground" data-testid="guest-copy-note">
              {tf("guestCopy")}
            </div>
          )}

          {event!.shared ? (
            <div className="space-y-0.5 text-xs text-muted-foreground" data-testid="shared-origin">
              <div>{tsh("from", { owner: event!.shared.owner_name || event!.shared.owner })}</div>
              {!event!.shared.can_edit && (
                <div data-testid="shared-read-only">{event!.shared.role === "freebusy" ? tsh("freebusyEvent") : tsh("readOnlyEvent")}</div>
              )}
              {event!.shared.can_edit && event!.shared.times_locked && (
                <div data-testid="shared-times-locked">{tsh("timesLocked", { organizer: event!.shared.organizer ?? event!.shared.owner })}</div>
              )}
              {event!.updated_by && event!.updated_by.toLowerCase() !== me && <div>{tsh("changedBy", { login: event!.updated_by })}</div>}
            </div>
          ) : event!.source === "google" || event!.source === "google-readonly" ? (
            <div className="text-xs text-muted-foreground">
              {event!.source === "google" ? td("inGoogle") : td("googleReadOnly")}
            </div>
          ) : fromGraph ? (
            <div className="space-y-0.5 text-xs text-muted-foreground" data-testid="graph-origin">
              <div>{graphFrom ? tdav("from", graphFrom) : tdav("fromAnAccount")}</div>
              {event!.source === "graph-readonly" && <div>{tdav("readOnly")}</div>}
            </div>
          ) : fromCalDav ? (
            <div className="space-y-0.5 text-xs text-muted-foreground" data-testid="caldav-origin">
              <div>{caldavFrom ? tdav("from", caldavFrom) : tdav("fromAnAccount")}</div>
              {event!.source === "caldav-readonly" && <div>{tdav("readOnly")}</div>}
            </div>
          ) : fromSubscription ? (
            <div className="space-y-0.5 text-xs text-muted-foreground">
              <div>{subscriptionName ? ts("fromSubscription", { name: subscriptionName }) : ts("fromASubscription")}</div>
              <div>{ts("readOnly")}</div>
            </div>
          ) : event!.source !== "manual" ? (
            <div className="text-xs text-muted-foreground">
              {td("source", { source: event!.source })}
            </div>
          ) : event!.updated_by && event!.updated_by.toLowerCase() !== me ? (
            <div className="text-xs text-muted-foreground">{tsh("changedBy", { login: event!.updated_by })}</div>
          ) : null}
        </div>

        {/* Actions (none for read-only Google calendars and subscriptions) */}
        {!isReadOnlyEvent(event!) && <div className="mt-4 flex justify-end gap-2">
          {!event!.guest_copy && (
            <Button variant="outline" size="sm" onClick={handleEdit} className="gap-1.5">
              <Pencil className="size-3.5" />
              {tc("edit")}
            </Button>
          )}
          {!event!.shared?.times_locked && <div ref={deleteConfirmRef} className="relative">
            <Button
              variant="destructive"
              size="sm"
              onClick={() => {
                setSendCancel(true);
                setDeleteConfirmOpen((v) => !v);
              }}
              className="gap-1.5"
              title={td("deleteEvent")}
            >
              <Trash2 className="size-3.5" />
              {tc("delete")}
            </Button>
            <AnimatePresence>
              {deleteConfirmOpen && (
                <AnimatedDiv
                  variants={deleteConfirmMotion}
                  initial="initial"
                  animate="animate"
                  exit="exit"
                  className={cn(
                    "absolute bottom-full right-0 z-20 mb-1 rounded-lg border border-border bg-background p-3 shadow-lg",
                    attendees.length > 0 ? "w-72" : isRecurringEvent(event!) ? "w-64" : "w-52",
                  )}
                >
                  {isRecurringEvent(event!) ? (
                    <RecurringScope
                      mode="delete"
                      pending={deleteEvent.isPending}
                      onCancel={() => setDeleteConfirmOpen(false)}
                      onChoose={(scope) => {
                        deleteEvent.mutate({ id: event!.id, scope, quiet }, { onSuccess: () => selectEvent(null) });
                        setDeleteConfirmOpen(false);
                      }}
                    >
                      <CancellationNotice event={event} send={sendCancel} onSendChange={setSendCancel} />
                    </RecurringScope>
                  ) : (
                  <>
                  <p className="mb-3 text-sm font-medium text-foreground">{td("confirmDelete")}</p>
                  <div className="mb-3 empty:hidden">
                    <CancellationNotice event={event} send={sendCancel} onSendChange={setSendCancel} />
                  </div>
                  <div className="flex justify-end gap-2">
                    <Button variant="outline" size="sm" onClick={() => setDeleteConfirmOpen(false)}>
                      {tc("cancel")}
                    </Button>
                    <Button
                      variant="destructive"
                      size="sm"
                      disabled={deleteEvent.isPending}
                      onClick={() => {
                        deleteEvent.mutate({ id: event!.id, quiet }, { onSuccess: () => selectEvent(null) });
                        setDeleteConfirmOpen(false);
                      }}
                    >
                      {deleteEvent.isPending ? td("deleting") : tc("delete")}
                    </Button>
                  </div>
                  </>
                  )}
                </AnimatedDiv>
              )}
            </AnimatePresence>
          </div>}
        </div>}
        </>
      )}
    </EventWindow>
  );
}
