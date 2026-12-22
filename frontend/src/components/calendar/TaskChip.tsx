"use client";

import { useMemo } from "react";
import { useTasks, useUpdateTask } from "@/hooks/useTasks";
import { calendarTasks, useHiddenCalendarTaskLists } from "@/hooks/useCalendarTaskLists";
import { shownTasks, useQuickHiddenCalendars } from "@/hooks/useCalendarQuickList";
import { useUiStore } from "@/stores/useUiStore";
import { dueDay, dueTime } from "@/components/tasks/taskUtils";
import { formatTime } from "./calendarUtils";
import { cn } from "@/lib/utils";
import { useTranslations } from "@/lib/i18n";
import type { Task } from "@/types/task";

/**
 * Tasks due in `[from, to]` (dates), by day ("YYYY-MM-DD"). Completed ones are
 * kept (shown struck through on their day), so ticking one by mistake is
 * undone where it happened. Lists hidden from the calendar (Settings →
 * Calendars, or the list's settings in Tasks) are left out, and so are lists
 * hidden for now in the calendar's quick list.
 */
export function useTasksByDay(from: string, to: string, background = false): Map<string, Task[]> {
  const { data } = useTasks({ due_from: from, due_to: to, status: "all" }, !background && !!from && !!to);
  const hidden = useHiddenCalendarTaskLists();
  const quickHidden = useQuickHiddenCalendars();
  return useMemo(() => {
    const map = new Map<string, Task[]>();
    for (const t of shownTasks(calendarTasks(data?.tasks ?? [], hidden), quickHidden)) {
      const day = dueDay(t);
      if (!day) continue;
      map.set(day, [...(map.get(day) ?? []), t]);
    }
    return map;
  }, [data, hidden, quickHidden]);
}

/** A task on its day in the calendar: a checkbox (ticks it) and its title (opens it in Tasks). */
export function TaskChip({ task, size = "sm", timeFormat }: { task: Task; size?: "sm" | "md"; timeFormat?: string }) {
  const t = useTranslations("tasks");
  const update = useUpdateTask();
  const time = dueTime(task);
  const open = () => {
    const ui = useUiStore.getState();
    ui.setTaskSelection(task.list_id, task.id);
    ui.setViewMode("tasks");
  };
  // A wall time of the task's own day, shown as the calendar shows times.
  const shownTime = time ? formatTime(`2025-01-01T${time}:00`, timeFormat) : null;
  return (
    <div
      data-testid="calendar-task-chip"
      onClick={(e) => e.stopPropagation()}
      onDoubleClick={(e) => e.stopPropagation()}
      className={cn(
        "flex w-full min-w-0 items-center gap-1 rounded border border-dashed border-primary/50 bg-background/70 px-1 text-left leading-tight",
        size === "sm" ? "py-0.5 text-[10px]" : "py-1 text-xs",
        task.completed && "opacity-60",
      )}
    >
      <input
        type="checkbox"
        className={size === "sm" ? "size-2.5 shrink-0" : "size-3 shrink-0"}
        checked={task.completed}
        disabled={!task.can_write}
        aria-label={task.completed ? t("markOpen", { title: task.title }) : t("markDone", { title: task.title })}
        onChange={(e) => update.mutate({ id: task.id, patch: { completed: e.target.checked } })}
      />
      <button type="button" onClick={open} title={task.title} className={cn("min-w-0 flex-1 truncate text-left", task.completed && "line-through")}>
        {shownTime && <span className="mr-0.5 opacity-80">{shownTime}</span>}
        {task.title || t("untitled")}
      </button>
    </div>
  );
}
