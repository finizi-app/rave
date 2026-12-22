"use client";

import { useCallback, useMemo } from "react";
import { useDisplayPreferences, useUpdateDisplayPreferences } from "@/hooks/useDisplayPreferences";
import type { Task } from "@/types/task";

const NONE: readonly number[] = [];

/**
 * The task lists whose due tasks the calendar leaves out (issue #157), kept
 * with the user's display preferences so the choice follows them to every
 * device. Empty by default: every list, a new one too, shows.
 */
export function useHiddenCalendarTaskLists(): ReadonlySet<number> {
  const { data } = useDisplayPreferences();
  const hidden = data?.calendar_hidden_task_lists ?? NONE;
  return useMemo(() => new Set(hidden), [hidden]);
}

/** Shows or hides one task list's tasks in the calendar. */
export function useSetCalendarTaskList(): (id: number, shown: boolean) => void {
  const { mutate } = useUpdateDisplayPreferences();
  return useCallback((id: number, shown: boolean) => mutate({ calendar_task_list: { id, shown } }), [mutate]);
}

/** The tasks the calendar shows: those not on a hidden list. */
export function calendarTasks(tasks: readonly Task[], hidden: ReadonlySet<number>): Task[] {
  return hidden.size === 0 ? [...tasks] : tasks.filter((t) => !hidden.has(t.list_id));
}
