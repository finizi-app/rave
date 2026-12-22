import { act, renderHook, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { ReactNode } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Task } from "@/types/task";
import { withCalendarTaskList } from "../useDisplayPreferences";
import { calendarTasks, useHiddenCalendarTaskLists, useSetCalendarTaskList } from "../useCalendarTaskLists";

const api = vi.hoisted(() => ({ get: vi.fn(), put: vi.fn() }));
vi.mock("@/lib/api", () => ({ apiGet: api.get, apiPut: api.put, apiPost: vi.fn(), apiPatch: vi.fn(), apiDelete: vi.fn() }));

const task = (id: string, list_id: number) => ({ id, list_id }) as Task;

describe("task lists in the calendar", () => {
  beforeEach(() => vi.clearAllMocks());

  it("shows every list unless it is hidden", () => {
    const tasks = [task("a", 1), task("b", 2), task("c", 3)];
    expect(calendarTasks(tasks, new Set()).map((t) => t.id)).toEqual(["a", "b", "c"]);
    expect(calendarTasks(tasks, new Set([2])).map((t) => t.id)).toEqual(["a", "c"]);
  });

  it("hides and shows one list, leaving the others", () => {
    expect(withCalendarTaskList(undefined, { id: 7, shown: false })).toEqual([7]);
    expect(withCalendarTaskList([7], { id: 3, shown: false })).toEqual([3, 7]);
    expect(withCalendarTaskList([3, 7], { id: 3, shown: false })).toEqual([3, 7]);
    expect(withCalendarTaskList([3, 7], { id: 7, shown: true })).toEqual([3]);
    expect(withCalendarTaskList([3], { id: 9, shown: true })).toEqual([3]);
  });

  it("follows the saved choice at once and keeps the server's answer", async () => {
    let hidden: number[] = [];
    api.get.mockImplementation(async (path: string) => {
      if (path === "/health") return { status: "ok", capabilities: [] };
      return { theme: "system", calendar_hidden_task_lists: hidden };
    });
    let release: () => void = () => {};
    api.put.mockImplementation(async (_path: string, body: { calendar_task_list: { id: number; shown: boolean } }) => {
      await new Promise<void>((r) => (release = r));
      hidden = withCalendarTaskList(hidden, body.calendar_task_list);
      return { theme: "system", calendar_hidden_task_lists: hidden };
    });
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const wrapper = ({ children }: { children: ReactNode }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>;
    const { result } = renderHook(() => ({ hidden: useHiddenCalendarTaskLists(), set: useSetCalendarTaskList() }), { wrapper });
    await waitFor(() => expect(api.get).toHaveBeenCalledWith("/settings/display"));
    expect(result.current.hidden.size).toBe(0);

    act(() => result.current.set(5, false));
    await waitFor(() => expect(result.current.hidden.has(5)).toBe(true));
    expect(api.put).toHaveBeenCalledWith("/settings/display", { calendar_task_list: { id: 5, shown: false } });
    act(() => release());
    await waitFor(() => expect(api.put).toHaveBeenCalledTimes(1));
    expect([...result.current.hidden]).toEqual([5]);
  });
});
