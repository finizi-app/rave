import { screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import { renderWithIntl } from "@/test/intl";
import type { CalendarEvent } from "@/types/calendar";

vi.mock("framer-motion", () => ({
  AnimatePresence: ({ children }: { children: ReactNode }) => <>{children}</>,
}));

vi.mock("@/lib/motion/AnimatedDiv", () => ({
  AnimatedDiv: ({ children, ...props }: React.HTMLAttributes<HTMLDivElement> & Record<string, unknown>) => {
    // eslint-disable-next-line @typescript-eslint/no-unused-vars
    const { variants, initial, animate, exit, ...rest } = props;
    return <div {...(rest as React.HTMLAttributes<HTMLDivElement>)}>{children}</div>;
  },
}));

const ev = (id: string, title: string, calendars?: string[], day = 4): CalendarEvent =>
  ({
    id,
    title,
    description: "",
    location: "",
    start_time: `2026-12-0${day}T10:00:00`,
    end_time: `2026-12-0${day}T11:00:00`,
    all_day: false,
    recurrence_rule: null,
    attendees: "[]",
    organizer: "",
    status: "confirmed",
    source: "local",
    source_uid: null,
    meeting_url: null,
    color: null,
    reminder_minutes: null,
    created_at: "",
    updated_at: "",
    calendars,
  }) as CalendarEvent;
const EVENTS = vi.hoisted(() => [] as CalendarEvent[]);

const env = vi.hoisted(() => ({ mobile: false }));
vi.mock("@/hooks/useIsMobile", () => ({ useIsMobile: () => env.mobile }));

const store = vi.hoisted(() => ({
  selectedDate: new Date(2026, 11, 4, 12),
  viewMode: "month" as "month" | "week" | "day",
  showEventForm: true,
  editingEventId: null as string | null,
  setViewMode: () => {},
  setDate: () => {},
  selectEvent: () => {},
  openEventForm: () => {},
  closeEventForm: () => {},
}));
vi.mock("@/stores/useCalendarStore", () => ({
  useCalendarStore: (selector: (s: typeof store) => unknown) => selector(store),
}));
vi.mock("@/stores/useUiStore", () => ({
  useUiStore: (selector: (s: { effectiveAnimationMode: string }) => unknown) => selector({ effectiveAnimationMode: "off" }),
}));
vi.mock("@/hooks/useGraphCalendars", () => ({ useGraphCalendars: () => ({ data: undefined }), graphOrigin: () => null }));
vi.mock("@/hooks/useTasks", () => ({ useTasks: () => ({ data: undefined }), useUpdateTask: () => ({ mutate: vi.fn() }) }));
vi.mock("@/hooks/useCalendarTaskLists", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/hooks/useCalendarTaskLists")>()),
  useHiddenCalendarTaskLists: () => new Set<number>(),
}));
vi.mock("@/hooks/useCalDavAccounts", () => ({ useCalDavAccounts: () => ({ data: undefined }) }));
vi.mock("../CalendarQuickList", () => ({ CalendarQuickList: () => null, CalendarQuickListButton: () => null }));
const quick = vi.hoisted(() => ({ hidden: new Set<string>() }));
vi.mock("@/hooks/useCalendarQuickList", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/hooks/useCalendarQuickList")>();
  return {
    ...actual,
    useQuickHiddenCalendars: () => quick.hidden,
    useShownEvents: (events: Parameters<typeof actual.shownEvents>[0] | undefined) => actual.shownEvents(events ?? [], quick.hidden),
  };
});
vi.mock("@/hooks/useCalendar", () => ({
  useCalendarEvents: () => ({ data: { events: EVENTS } }),
  useGoogleCalendars: () => ({ data: undefined }),
  useCalendarEvent: () => ({ data: null }),
  useCreateEvent: () => ({ isPending: false, mutate: vi.fn() }),
  useUpdateEvent: () => ({ isPending: false, mutate: vi.fn() }),
  useDeleteEvent: () => ({ isPending: false, mutate: vi.fn() }),
}));
vi.mock("@/hooks/useCalendarStickers", () => ({
  useCalendarStickers: () => ({ data: undefined }),
  usePutSticker: () => ({ mutate: vi.fn() }),
  useDeleteSticker: () => ({ mutate: vi.fn() }),
}));
vi.mock("../dayNotes", () => ({
  useCalendarDayNotes: () => ({ notes: new Map(), open: undefined }),
  useOpenDayNoteAction: () => undefined,
  DayNoteMark: () => null,
}));
vi.mock("@/hooks/useFloatingWindow", () => ({
  useFloatingWindow: () => ({
    attachWindow: () => {},
    style: {},
    resizeHandle: null,
    dragProps: { onPointerDown: undefined, onDoubleClick: undefined, style: undefined },
  }),
}));

import { MonthView } from "../MonthView";

beforeEach(() => {
  EVENTS.splice(0, EVENTS.length,
    ev("4f1c2a", "Dentist", ["rave:1"]),
    ev("cal:30:k1", "Home match"),
    ev("google:3:e1", "Lucia", ["google:3:holidays@example.com"]),
    ev("google:3:e2", "Team lunch", ["google:3:holidays@example.com", "google:3:alice@example.com"], 5),
  );
  quick.hidden = new Set();
});

describe("calendars hidden in the quick list", () => {
  it("shows every calendar's events while none is hidden", () => {
    renderWithIntl(<MonthView weekStartsOn={1} timeFormat="auto" />);
    for (const title of ["Dentist", "Home match", "Lucia", "Team lunch"]) expect(screen.getByText(title)).toBeTruthy();
  });

  it("leaves out a hidden calendar's events, keeping those also in a shown one", () => {
    quick.hidden = new Set(["cal:30", "google:3:holidays@example.com"]);
    renderWithIntl(<MonthView weekStartsOn={1} timeFormat="auto" />);
    expect(screen.queryByText("Home match")).toBeNull();
    expect(screen.queryByText("Lucia")).toBeNull();
    expect(screen.getByText("Team lunch")).toBeTruthy();
    expect(screen.getByText("Dentist")).toBeTruthy();
  });

  it("hides Rave's own events with Rave's calendar", () => {
    quick.hidden = new Set(["rave:1"]);
    renderWithIntl(<MonthView weekStartsOn={1} timeFormat="auto" />);
    expect(screen.queryByText("Dentist")).toBeNull();
    expect(screen.getByText("Home match")).toBeTruthy();
  });
});

describe("a calendar shared free/busy only", () => {
  it("shows its blocks hatched, titled as the listing labels them", () => {
    EVENTS.push({ ...ev(`share:${"a".repeat(32)}:busy-0123456789abcdef`, "Busy", [`share:${"a".repeat(32)}`], 6), source: "shared-freebusy", color: "busy" });
    renderWithIntl(<MonthView weekStartsOn={1} timeFormat="auto" />);
    const block = screen.getByText("Busy").closest("button");
    expect(block?.className).toMatch(/calendar-busy-hatch/);
    expect(screen.getByText("Dentist").closest("button")?.className).not.toMatch(/calendar-busy-hatch/);
  });
});
