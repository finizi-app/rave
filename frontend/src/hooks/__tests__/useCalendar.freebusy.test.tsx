import { renderHook, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";
import type { CalendarEvent } from "@/types/calendar";
import { getEventColorClasses, isBusyBlock, isReadOnlyEvent } from "@/components/calendar/calendarUtils";

const api = vi.hoisted(() => ({ get: vi.fn() }));
vi.mock("@/lib/api", () => ({ apiGet: api.get, apiPost: vi.fn(), apiPut: vi.fn(), apiDelete: vi.fn(), apiPatch: vi.fn() }));

import { isBusyBlockId, useCalendarEvent, useCalendarEvents } from "../useCalendar";

const SHARE = "a".repeat(32);

/** A busy block as the server sends it: times only. */
const block = (hash: string, status: string, start: string, end: string): CalendarEvent => ({
  id: `share:${SHARE}:busy-${hash}`,
  title: "",
  description: "",
  location: "",
  start_time: start,
  end_time: end,
  all_day: false,
  recurrence_rule: null,
  attendees: "[]",
  organizer: "",
  status,
  source: "shared-freebusy",
  source_uid: null,
  meeting_url: null,
  color: null,
  reminder_minutes: null,
  created_at: "",
  updated_at: "",
  calendars: [`share:${SHARE}`],
  shared: { share: SHARE, owner: "bob@example.com", owner_name: "Bob", role: "freebusy", can_edit: false },
});

const own: CalendarEvent = { ...block("x", "confirmed", "2027-03-01T08:00:00", "2027-03-01T08:30:00"), id: "e1", title: "Dentist", source: "local", color: "red", shared: undefined };

function wrapper(client: QueryClient) {
  return function Wrapper({ children }: { children: ReactNode }) {
    return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
  };
}

describe("busy blocks of free/busy calendars", () => {
  it("are titled Busy or Tentative and drawn in the busy colour; other events stay as they are", async () => {
    api.get.mockResolvedValue({
      events: [own, block("1111", "confirmed", "2027-03-01T09:00:00Z", "2027-03-01T10:00:00Z"), block("2222", "tentative", "2027-03-01T11:00:00Z", "2027-03-01T12:00:00Z")],
    });
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const { result } = renderHook(() => useCalendarEvents("2027-03-01T00:00:00", "2027-03-02T00:00:00"), { wrapper: wrapper(client) });
    await waitFor(() => expect(result.current.data).toBeDefined());
    const events = result.current.data!.events;
    expect(events.map((e) => [e.title, e.color])).toEqual([
      ["Dentist", "red"],
      ["Busy", "busy"],
      ["Tentative", "busy"],
    ]);
    expect(getEventColorClasses("busy").bg).toMatch(/calendar-busy-hatch/);
    expect(isBusyBlock(events[1]) && isReadOnlyEvent(events[1])).toBe(true);
    expect(isBusyBlock(events[0])).toBe(false);

    // One block is never fetched (the server has no such event): it comes from the listing.
    api.get.mockClear();
    const id = events[2].id;
    expect(isBusyBlockId(id) && !isBusyBlockId("e1") && !isBusyBlockId(`share:${SHARE}:e1`)).toBe(true);
    const one = renderHook(() => useCalendarEvent(id), { wrapper: wrapper(client) });
    expect(one.result.current.data?.title).toBe("Tentative");
    expect(api.get).not.toHaveBeenCalled();
  });
});
