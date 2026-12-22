"use client";

import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { CalendarDays, Check, HelpCircle, MapPin, X } from "lucide-react";
import { toast } from "sonner";
import { apiGet, apiPost } from "@/lib/api";
import { resolveFolderId } from "@/lib/folders";
import { formatIcsRange } from "@/lib/icsTime";
import { cn } from "@/lib/utils";
import { useTranslations } from "@/lib/i18n";
import { CalendarChoice, calendarChoiceBody } from "@/components/calendar/CalendarChoice";

interface InviteAttendee {
  email: string;
  name: string | null;
  partstat: string;
}

interface InviteResponse {
  invite: {
    method: string;
    uid: string;
    summary: string;
    location: string | null;
    start: string;
    end: string | null;
    tzid: string | null;
    all_day: boolean;
    organizer_email: string | null;
    organizer_name: string | null;
    attendees: InviteAttendee[];
    recurring: boolean;
  };
  me: { email: string; partstat: string } | null;
}

const ANSWERS = [
  { value: "ACCEPTED", label: "accept", icon: Check },
  { value: "TENTATIVE", label: "maybe", icon: HelpCircle },
  { value: "DECLINED", label: "decline", icon: X },
] as const;

/**
 * A meeting invitation in the open message: what, when, where and who, with
 * Accept / Maybe / Decline sent to the organizer as a calendar reply.
 */
export function InviteCard({ folder, uid }: { folder: string; uid: number }) {
  const queryClient = useQueryClient();
  const [sending, setSending] = useState<string | null>(null);
  const [answered, setAnswered] = useState<string | null>(null);
  // Which own calendar an accepted meeting goes into ("" the default, or where an earlier answer put it).
  const [calendar, setCalendar] = useState("");
  const t = useTranslations("invite");

  const { data } = useQuery({
    queryKey: ["invite", folder, uid],
    queryFn: () =>
      apiGet<InviteResponse>(`/messages/${encodeURIComponent(resolveFolderId(queryClient, folder))}/${uid}/invite`),
    retry: false,
    staleTime: 60_000,
  });
  if (!data) return null;

  const { invite, me } = data;
  const cancelled = invite.method === "CANCEL";
  const canAnswer = invite.method === "REQUEST" && !!me;
  const current = answered ?? me?.partstat ?? null;
  const organizer = invite.organizer_name || invite.organizer_email;
  const guests = invite.attendees.length;

  const reply = async (value: string) => {
    setSending(value);
    try {
      const res = await apiPost<{ via?: string }>(`/messages/${encodeURIComponent(resolveFolderId(queryClient, folder))}/${uid}/invite`, {
        response: value,
        calendar: calendarChoiceBody(calendar).calendar,
      });
      setAnswered(value);
      toast.success(
        res?.via === "google"
          ? t("answeredGoogle", { organizer: organizer ?? t("theOrganizer") })
          : t("replySent", { organizer: organizer ?? t("theOrganizer") }),
      );
      // The calendar shows the meeting (and its answer) at once.
      void queryClient.invalidateQueries({ queryKey: ["calendar-events"] });
      void queryClient.invalidateQueries({ queryKey: ["invite", folder, uid] });
    } catch (e) {
      toast.error(t("replyFailed", { error: (e as Error).message }));
    } finally {
      setSending(null);
    }
  };

  return (
    <div className="mx-4 mt-3 shrink-0 rounded-lg border border-border bg-muted/30 p-3">
      <div className="flex items-start gap-3">
        <CalendarDays className="mt-0.5 size-5 shrink-0 text-primary" />
        <div className="min-w-0 flex-1 space-y-0.5">
          <div className={cn("text-sm font-semibold", cancelled && "line-through")}>{invite.summary}</div>
          <div className="text-sm">
            {formatIcsRange(invite.start, invite.end, invite.tzid, invite.all_day)}
            {invite.recurring && <span className="text-muted-foreground"> · {t("repeats")}</span>}
          </div>
          {invite.location && (
            <div className="flex items-center gap-1 text-xs text-muted-foreground">
              <MapPin className="size-3 shrink-0" />
              <span className="truncate">{invite.location}</span>
            </div>
          )}
          <div className="text-xs text-muted-foreground">
            {organizer && <>{t("organizer", { name: organizer })}</>}
            {guests > 0 && <> · {t("guests", { count: guests })}</>}
          </div>
          {cancelled && <div className="text-xs font-medium text-destructive">{t("cancelled")}</div>}
          {invite.method === "REQUEST" && !me && (
            <div className="text-xs text-muted-foreground">{t("notInvited")}</div>
          )}
        </div>
      </div>

      {canAnswer && (
        <div className="mt-3 flex flex-wrap items-center gap-2">
          <span className="text-xs text-muted-foreground">{t("going")}</span>
          {ANSWERS.map(({ value, label, icon: Icon }) => (
            <button
              key={value}
              type="button"
              disabled={sending !== null}
              onClick={() => reply(value)}
              className={cn(
                "inline-flex items-center gap-1.5 rounded-md border px-3 py-1.5 text-xs font-medium transition-colors disabled:opacity-60",
                current === value
                  ? "border-primary bg-primary text-primary-foreground"
                  : "border-border bg-background hover:bg-accent",
              )}
            >
              <Icon className="size-3.5" />
              {sending === value ? t("sending") : t(label)}
            </button>
          ))}
          <CalendarChoice value={calendar} onChange={setCalendar} className="ml-auto" testId="invite-calendar-choice" />
        </div>
      )}
    </div>
  );
}
