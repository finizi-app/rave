"use client";

import { useState } from "react";
import { toast } from "sonner";
import { create } from "zustand";
import { Button } from "@/components/ui/button";
import { Dialog } from "@/components/ui/Dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useConfirm } from "@/components/ui/AlertDialog";
import { useCreateCalendar, useDeleteCalendar, useUpdateCalendar } from "@/hooks/useOwnCalendars";
import { useIdentities } from "@/hooks/useIdentities";
import { errorMessage } from "@/lib/apiErrors";
import { useTranslations } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { OwnCalendar } from "@/types/calendar";
import { EVENT_COLORS } from "./calendarUtils";

/** Most characters of a calendar's name (the server's limit). */
const MAX_NAME = 100;

/**
 * A new calendar of the user's own, or one of them renamed and recoloured.
 * `calendar` null: a new one.
 */
export function OwnCalendarDialog({ calendar, onClose }: { calendar: OwnCalendar | null; onClose: () => void }) {
  const t = useTranslations("calendar.ownCalendars");
  const tc = useTranslations("calendar");
  const tq = useTranslations("calendar.quickList");
  const tcommon = useTranslations("common");
  const create = useCreateCalendar();
  const update = useUpdateCalendar();
  const [name, setName] = useState(calendar ? calendar.name || tq("raveCalendar") : "");
  const [color, setColor] = useState(calendar?.color ?? "green");
  // Who its meetings' invitations come from: one of the user's own addresses
  // (not a shared mailbox's); 0 is the default address.
  const { data: identities } = useIdentities();
  const own = (identities ?? []).filter((i) => !i.shared_mailbox_id);
  const [organizer, setOrganizer] = useState(calendar?.organizer_identity_id ?? 0);
  const pending = create.isPending || update.isPending;
  const save = () => {
    const trimmed = name.trim();
    if (!trimmed) return;
    const done = { onSuccess: onClose, onError: (e: Error) => toast.error(t("saveFailed", { error: errorMessage(e) })) };
    if (calendar) {
      const changedOrganizer = organizer !== (calendar.organizer_identity_id ?? 0);
      update.mutate({ id: calendar.id, name: trimmed, color, ...(changedOrganizer ? { organizer_identity_id: organizer } : {}) }, done);
    }
    else create.mutate({ name: trimmed, color }, done);
  };
  return (
    <Dialog
      title={calendar ? t("editTitle") : t("newTitle")}
      onClose={onClose}
      size="sm"
      testId="own-calendar-dialog"
      footer={
        <div className="flex justify-end gap-2">
          <Button type="button" variant="outline" onClick={onClose} disabled={pending}>
            {tcommon("cancel")}
          </Button>
          <Button type="submit" form="own-calendar-form" disabled={pending || !name.trim()}>
            {calendar ? t("save") : t("create")}
          </Button>
        </div>
      }
    >
      <form
        id="own-calendar-form"
        className="space-y-4"
        onSubmit={(e) => {
          e.preventDefault();
          save();
        }}
      >
        <div className="space-y-1.5">
          <Label htmlFor="own-calendar-name">{t("name")}</Label>
          <Input
            id="own-calendar-name"
            value={name}
            maxLength={MAX_NAME}
            placeholder={t("namePlaceholder")}
            onChange={(e) => setName(e.target.value)}
            autoFocus
          />
        </div>
        <div className="flex gap-1.5" role="group" aria-label={t("color")}>
          {EVENT_COLORS.map((c) => (
            <button
              key={c.value}
              type="button"
              onClick={() => setColor(c.value)}
              className={cn(
                "size-6 rounded-full transition-all",
                c.dot,
                color === c.value ? "ring-2 ring-foreground ring-offset-2 ring-offset-background" : "opacity-50 hover:opacity-100",
              )}
              title={tc(`colors.${c.value}`)}
              aria-label={tc(`colors.${c.value}`)}
              aria-pressed={color === c.value}
            />
          ))}
        </div>
        {calendar && own.length > 1 && (
          <div className="space-y-1.5">
            <Label htmlFor="own-calendar-organizer">{t("organizer")}</Label>
            <select
              id="own-calendar-organizer"
              value={organizer}
              onChange={(e) => setOrganizer(Number(e.target.value))}
              className="h-9 w-full rounded-md border border-input bg-background px-3 text-sm"
              data-testid="own-calendar-organizer"
            >
              <option value={0}>{t("organizerDefault")}</option>
              {own.map((i) => (
                <option key={i.id} value={i.id}>
                  {i.display_name ? `${i.display_name} <${i.email}>` : i.email}
                </option>
              ))}
            </select>
            <p className="text-xs text-muted-foreground">{t("organizerHint")}</p>
          </div>
        )}
      </form>
    </Dialog>
  );
}

/** Asks, then deletes one of the user's own calendars (never the default) with its events. */
export function useDeleteOwnCalendar() {
  const t = useTranslations("calendar.ownCalendars");
  const confirm = useConfirm();
  const remove = useDeleteCalendar();
  return async (calendar: OwnCalendar) => {
    if (calendar.default) return;
    const ok = await confirm({
      title: t("deleteTitle", { name: calendar.name }),
      message: t("deleteMessage", { count: calendar.events }),
      confirmLabel: t("deleteConfirm"),
      destructive: true,
    });
    if (!ok) return;
    remove.mutate(calendar.id, { onError: (e: Error) => toast.error(t("deleteFailed", { error: errorMessage(e) })) });
  };
}

/**
 * Which own calendar is being made or edited: kept outside the quick list,
 * which lives in a popover that closes as the dialog opens.
 */
export const useOwnCalendarEditor = create<{ editing: OwnCalendar | "new" | null; open: (c: OwnCalendar | "new") => void; close: () => void }>(
  (set) => ({
    editing: null,
    open: (editing) => set({ editing }),
    close: () => set({ editing: null }),
  }),
);

/** The dialog for the calendar being made or edited (mounted once, in the calendar). */
export function OwnCalendarEditorHost() {
  const editing = useOwnCalendarEditor((s) => s.editing);
  const close = useOwnCalendarEditor((s) => s.close);
  if (!editing) return null;
  return <OwnCalendarDialog key={editing === "new" ? "new" : editing.id} calendar={editing === "new" ? null : editing} onClose={close} />;
}
