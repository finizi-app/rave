"use client";

import { useMemo } from "react";
import { DropdownMenu, Popover } from "radix-ui";
import { Layers, MoreHorizontal, Plus, Users } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { BUSY_COLOR, EVENT_COLORS, getEventColorClasses } from "./calendarUtils";
import {
  useQuickCalendarActions,
  useQuickCalendarGroups,
  useQuickHiddenCalendars,
  type QuickCalendar,
  type QuickCalendarGroup,
} from "@/hooks/useCalendarQuickList";
import { useLeaveSharedCalendar, useUpdateCalendar, useUpdateSharedCalendar } from "@/hooks/useOwnCalendars";
import { useConfirm } from "@/components/ui/AlertDialog";
import type { SharedCalendar } from "@/types/calendar";
import { errorMessage } from "@/lib/apiErrors";
import { cn } from "@/lib/utils";
import { useTranslations } from "@/lib/i18n";
import { useDeleteOwnCalendar, useOwnCalendarEditor } from "./OwnCalendarDialog";
import { useCalendarShareEditor } from "./CalendarShareDialog";

const ITEM_CLASS = "flex cursor-pointer items-center gap-2 rounded px-2 py-1.5 text-sm outline-none data-[highlighted]:bg-accent";

/** The heading of a group: the account, or what the fixed groups are. */
function useGroupTitle() {
  const t = useTranslations("calendar.quickList");
  return (g: QuickCalendarGroup): string => {
    if (g.account) return g.account;
    switch (g.source) {
      case "rave":
        return t("myCalendars");
      case "shared":
        return t("sharedWithMe");
      case "subscriptions":
        return t("subscriptions");
      case "tasks":
        return t("tasks");
      default:
        return g.id;
    }
  };
}

/** A member's reminder choices for a shared calendar: as each event says, off, or minutes before. */
const SHARED_REMINDERS: readonly (number | null)[] = [null, -1, 10, 30, 60, 1440];

/**
 * ⋯ items of a calendar shared with the user: My colour, Reminders, Leave
 * (a free/busy calendar has neither colours nor reminders: Leave only).
 */
function SharedCalendarItems({ calendar, label }: { calendar: SharedCalendar; label: string }) {
  const t = useTranslations("calendar.sharing");
  const tc = useTranslations("calendar");
  const update = useUpdateSharedCalendar();
  const leave = useLeaveSharedCalendar();
  const confirm = useConfirm();
  const failed = { onError: (e: Error) => toast.error(t("saveFailed", { error: errorMessage(e) })) };
  const reminderLabel = (m: number | null) =>
    m === null ? t("remindAsEvent") : m === -1 ? t("remindOff") : m >= 1440 ? t("remindDays", { count: m / 1440 }) : m >= 60 ? t("remindHours", { count: m / 60 }) : t("remindMinutes", { count: m });
  const busyOnly = calendar.role === "freebusy";
  return (
    <>
      <DropdownMenu.Separator className="my-1 h-px bg-border" />
      {!busyOnly && (
        <DropdownMenu.Sub>
          <DropdownMenu.SubTrigger className={ITEM_CLASS} data-testid="shared-calendar-color">
            {t("myColor")}
          </DropdownMenu.SubTrigger>
          <DropdownMenu.Portal>
            <DropdownMenu.SubContent sideOffset={4} className="z-[71] min-w-40 rounded-md border border-border bg-popover p-1 text-popover-foreground shadow-md">
              <DropdownMenu.CheckboxItem
                checked={calendar.member_color === null}
                onSelect={() => update.mutate({ share: calendar.share, color: null }, failed)}
                className={ITEM_CLASS}
              >
                {t("ownersColor")}
              </DropdownMenu.CheckboxItem>
              {EVENT_COLORS.map((c) => (
                <DropdownMenu.CheckboxItem
                  key={c.value}
                  checked={calendar.member_color === c.value}
                  onSelect={() => update.mutate({ share: calendar.share, color: c.value }, failed)}
                  className={ITEM_CLASS}
                >
                  <span className={cn("size-2.5 shrink-0 rounded-full", c.dot)} aria-hidden />
                  {tc(`colors.${c.value}`)}
                </DropdownMenu.CheckboxItem>
              ))}
            </DropdownMenu.SubContent>
          </DropdownMenu.Portal>
        </DropdownMenu.Sub>
      )}
      {!busyOnly && (
        <DropdownMenu.Sub>
          <DropdownMenu.SubTrigger className={ITEM_CLASS} data-testid="shared-calendar-reminders">
            {t("reminders")}
          </DropdownMenu.SubTrigger>
          <DropdownMenu.Portal>
            <DropdownMenu.SubContent sideOffset={4} className="z-[71] min-w-44 rounded-md border border-border bg-popover p-1 text-popover-foreground shadow-md">
              {SHARED_REMINDERS.map((m) => (
                <DropdownMenu.CheckboxItem
                  key={String(m)}
                  checked={calendar.reminder === m}
                  onSelect={() => update.mutate({ share: calendar.share, reminder: m }, failed)}
                  className={ITEM_CLASS}
                >
                  {reminderLabel(m)}
                </DropdownMenu.CheckboxItem>
              ))}
            </DropdownMenu.SubContent>
          </DropdownMenu.Portal>
        </DropdownMenu.Sub>
      )}
      <DropdownMenu.Item
        onSelect={async () => {
          const ok = await confirm({
            title: t("leaveTitle", { name: label }),
            message: t("leaveMessage", { owner: calendar.owner_name || calendar.owner_login }),
            confirmLabel: t("leave"),
            destructive: true,
          });
          if (ok) leave.mutate(calendar.share, { onError: (e: Error) => toast.error(t("leaveFailed", { error: errorMessage(e) })) });
        }}
        className={cn(ITEM_CLASS, "text-destructive")}
      >
        {t("leaveItem")}
      </DropdownMenu.Item>
    </>
  );
}

function QuickRow({
  calendar,
  shown,
  onToggle,
  onOnly,
  onEdit,
}: {
  calendar: QuickCalendar & { label: string };
  shown: boolean;
  onToggle: (shown: boolean) => void;
  onOnly: () => void;
  /** One of Rave's own calendars: rename and recolour it. */
  onEdit?: () => void;
}) {
  const t = useTranslations("calendar.quickList");
  const to = useTranslations("calendar.ownCalendars");
  const ts = useTranslations("calendar.sharing");
  const share = useCalendarShareEditor((s) => s.open);
  const own = calendar.own;
  const shared = calendar.shared;
  const owner = shared ? shared.owner_name || shared.owner_login : null;
  const setDefault = useUpdateCalendar();
  const deleteOwn = useDeleteOwnCalendar();
  return (
    <li className="flex items-center gap-1 rounded-md hover:bg-accent/60" data-testid="quick-calendar-row">
      <label className="flex min-h-9 min-w-0 flex-1 cursor-pointer items-center gap-2 px-2 text-sm">
        <input type="checkbox" checked={shown} onChange={(e) => onToggle(e.target.checked)} className="size-4 shrink-0" />
        <span
          className={cn("size-2.5 shrink-0 rounded-full", getEventColorClasses(shared?.role === "freebusy" ? BUSY_COLOR : calendar.color).dot)}
          aria-hidden
          data-testid={shared?.role === "freebusy" ? "busy-calendar-dot" : undefined}
        />
        <span className="flex min-w-0 flex-1 flex-col">
          <span className={cn("truncate", !shown && "text-muted-foreground")}>{calendar.label}</span>
          {shared && (
            <span className="truncate text-xs text-muted-foreground" data-testid="shared-calendar-owner">
              {shared.available ? owner : <em>{ts("unavailable", { owner: owner ?? "" })}</em>}
            </span>
          )}
        </span>
      </label>
      {own && own.members > 0 && (
        <span
          role="img"
          className="flex shrink-0 items-center text-muted-foreground"
          aria-label={ts("memberCount", { count: own.members })}
          title={ts("memberCount", { count: own.members })}
        >
          <Users className="size-3.5" aria-hidden />
        </span>
      )}
      <DropdownMenu.Root>
        <DropdownMenu.Trigger asChild>
          <button
            type="button"
            aria-label={t("more", { name: calendar.label })}
            title={t("more", { name: calendar.label })}
            className="flex size-8 shrink-0 items-center justify-center rounded-md text-muted-foreground hover:bg-accent hover:text-foreground"
          >
            <MoreHorizontal className="size-4" />
          </button>
        </DropdownMenu.Trigger>
        <DropdownMenu.Portal>
          <DropdownMenu.Content align="end" sideOffset={4} className="z-[70] min-w-44 rounded-md border border-border bg-popover p-1 text-popover-foreground shadow-md">
            <DropdownMenu.Item onSelect={onOnly} className={ITEM_CLASS}>
              {t("showOnly")}
            </DropdownMenu.Item>
            {own && onEdit && (
              <>
                <DropdownMenu.Separator className="my-1 h-px bg-border" />
                <DropdownMenu.Item onSelect={onEdit} className={ITEM_CLASS}>
                  {to("edit")}
                </DropdownMenu.Item>
                <DropdownMenu.Item onSelect={() => share(own)} className={ITEM_CLASS} data-testid="share-own-calendar">
                  {ts("shareItem")}
                </DropdownMenu.Item>
                {!own.default && (
                  <DropdownMenu.Item
                    onSelect={() =>
                      setDefault.mutate(
                        { id: own.id, default: true },
                        { onError: (e: Error) => toast.error(to("saveFailed", { error: errorMessage(e) })) },
                      )
                    }
                    className={ITEM_CLASS}
                  >
                    {to("makeDefault")}
                  </DropdownMenu.Item>
                )}
                {!own.default && (
                  <DropdownMenu.Item onSelect={() => void deleteOwn(own)} className={cn(ITEM_CLASS, "text-destructive")}>
                    {to("delete")}
                  </DropdownMenu.Item>
                )}
              </>
            )}
            {shared && <SharedCalendarItems calendar={shared} label={calendar.label} />}
          </DropdownMenu.Content>
        </DropdownMenu.Portal>
      </DropdownMenu.Root>
    </li>
  );
}

/**
 * The calendars and task lists the calendar view shows, grouped by account
 * or kind, each with its colour and a checkbox that shows or hides it at
 * once; ⋯ → *Show only this*, and *Show all* at the bottom. In the toolbar's
 * Calendars popover (wide screens) and the calendar's drawer (phones).
 */
export function CalendarQuickList({ className }: { className?: string }) {
  const t = useTranslations("calendar.quickList");
  const ts = useTranslations("calendar.sharing");
  const to = useTranslations("calendar.ownCalendars");
  const edit = useOwnCalendarEditor((s) => s.open);
  const groups = useQuickCalendarGroups();
  const hidden = useQuickHiddenCalendars();
  const { setShown, setHidden } = useQuickCalendarActions();
  const title = useGroupTitle();
  const allKeys = useMemo(() => groups.flatMap((g) => g.calendars.map((c) => c.key)), [groups]);
  const anyHidden = allKeys.some((k) => hidden.has(k));

  return (
    <div className={cn("flex flex-col gap-2", className)} data-testid="calendar-quick-list">
      {groups.map((g) => {
        const headingId = `quick-calendars-${g.id}`;
        return (
          <section key={g.id} aria-labelledby={headingId}>
            <h3 id={headingId} className="truncate px-2 pb-0.5 text-xs font-medium text-muted-foreground">
              {title(g)}
            </h3>
            <ul>
              {g.calendars.map((c) => (
                <QuickRow
                  key={c.key}
                  calendar={{ ...c, label: c.name ?? (c.shared?.role === "freebusy" ? ts("availability") : c.shared ? ts("ownersDefault") : t("raveCalendar")) }}
                  shown={!hidden.has(c.key)}
                  onToggle={(on) => setShown(c.key, on)}
                  onOnly={() => setHidden(allKeys.filter((k) => k !== c.key))}
                  onEdit={c.own ? () => edit(c.own!) : undefined}
                />
              ))}
            </ul>
            {g.source === "rave" && (
              <button
                type="button"
                onClick={() => edit("new")}
                className="flex min-h-8 w-full items-center gap-2 rounded-md px-2 text-sm text-muted-foreground hover:bg-accent/60 hover:text-foreground"
              >
                <Plus className="size-4" />
                {to("newCalendar")}
              </button>
            )}
          </section>
        );
      })}
      <div className="border-t border-border pt-1">
        <Button variant="ghost" size="sm" className="w-full justify-start" disabled={!anyHidden} onClick={() => setHidden([])}>
          {t("showAll")}
        </Button>
      </div>
    </div>
  );
}

/** *Calendars* in the calendar's toolbar (where the drawer is not): the quick list in a popover. */
export function CalendarQuickListButton({ className }: { className?: string }) {
  const t = useTranslations("calendar.quickList");
  const groups = useQuickCalendarGroups();
  const hidden = useQuickHiddenCalendars();
  const count = groups.reduce((n, g) => n + g.calendars.filter((c) => hidden.has(c.key)).length, 0);
  const label = count > 0 ? t("buttonHidden", { count }) : t("button");
  return (
    <Popover.Root>
      <Popover.Trigger asChild>
        <Button variant="outline" size="sm" className={cn("relative gap-1.5", className)} aria-label={label} title={label}>
          <Layers className="size-4" />
          <span>{t("button")}</span>
          {count > 0 && <span aria-hidden className="size-1.5 rounded-full bg-primary" data-testid="quick-hidden-dot" />}
        </Button>
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Content
          align="end"
          sideOffset={6}
          aria-label={t("button")}
          className="z-[60] max-h-[min(70vh,32rem)] w-72 overflow-y-auto rounded-lg border border-border bg-background p-2 shadow-lg"
        >
          <CalendarQuickList />
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
}
