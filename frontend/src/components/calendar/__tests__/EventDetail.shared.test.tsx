import { screen } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { describe, expect, it, vi } from "vitest";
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
vi.mock("@/hooks/useIsMobile", () => ({ useIsMobile: () => false }));
vi.mock("@/hooks/useFloatingWindow", () => ({
  useFloatingWindow: () => ({
    attachWindow: () => {},
    style: {},
    resizeHandle: null,
    dragProps: { onPointerDown: undefined, onDoubleClick: undefined, style: undefined },
  }),
}));
vi.mock("@/stores/useCalendarStore", () => ({
  useCalendarStore: (selector: (s: Record<string, unknown>) => unknown) =>
    selector({ selectedEvent: "share:x:e1", selectEvent: () => {}, openEventForm: () => {} }),
}));
vi.mock("@/stores/useUiStore", () => ({
  useUiStore: (selector: (s: { effectiveAnimationMode: string }) => unknown) => selector({ effectiveAnimationMode: "off" }),
}));
vi.mock("@/hooks/useCalendarSubscriptions", () => ({ useCalendarSubscriptions: () => ({ data: undefined }) }));
vi.mock("@/hooks/useCalDavAccounts", () => ({ useCalDavAccounts: () => ({ data: undefined }), caldavOrigin: () => null }));
vi.mock("@/hooks/useGraphCalendars", () => ({
  useGraphCalendars: () => ({ data: undefined }),
  graphOrigin: () => ({ account: "anna@outlook.example", calendar: "Calendar" }),
}));
const state = vi.hoisted(() => ({ event: null as unknown }));
vi.mock("@/hooks/useCalendar", () => ({
  useCalendarEvent: () => ({ data: state.event }),
  useDeleteEvent: () => ({ isPending: false, mutate: vi.fn() }),
  useRespondEvent: () => ({ isPending: false, mutate: vi.fn() }),
}));

import { EventDetail } from "../EventDetail";

const base: CalendarEvent = {
  id: `share:${"a".repeat(32)}:e1`,
  title: "Dentist",
  description: "",
  location: "",
  start_time: "2027-03-03T12:00:00Z",
  end_time: "2027-03-03T13:00:00Z",
  all_day: false,
  recurrence_rule: null,
  attendees: "[]",
  organizer: "",
  status: "confirmed",
  source: "shared-readonly",
  source_uid: null,
  meeting_url: null,
  color: "purple",
  reminder_minutes: null,
  created_at: "",
  updated_at: "",
  calendars: [`share:${"a".repeat(32)}`],
  shared: { share: "a".repeat(32), owner: "bob@example.com", owner_name: "Bob", role: "read", can_edit: false },
};

function renderIt() {
  return renderWithIntl(
    <QueryClientProvider client={new QueryClient()}>
      <EventDetail timeFormat="24h" />
    </QueryClientProvider>,
  );
}

describe("EventDetail for a shared calendar's event", () => {
  it("is read-only for a Read member: whose it is, and no Edit or Delete", () => {
    state.event = base;
    renderIt();
    expect(screen.getByTestId("shared-origin").textContent).toMatch(/Shared by Bob/);
    expect(screen.getByTestId("shared-read-only")).toBeDefined();
    expect(screen.queryByRole("button", { name: "Edit" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Delete" })).toBeNull();
  });

  it("can be edited by a Read and edit member, and tells who changed it last", () => {
    state.event = {
      ...base,
      source: "shared",
      updated_by: "carol@example.com",
      shared: { ...base.shared!, role: "write", can_edit: true },
    };
    renderIt();
    expect(screen.queryByTestId("shared-read-only")).toBeNull();
    expect(screen.getByRole("button", { name: "Edit" })).toBeDefined();
    expect(screen.getByRole("button", { name: "Delete" })).toBeDefined();
    expect(screen.getByTestId("shared-origin").textContent).toMatch(/Last changed by carol@example.com/);
  });

  it("keeps deleting to the organizer of a meeting with guests", () => {
    state.event = {
      ...base,
      source: "shared",
      attendees: '["dave@example.com"]',
      shared: { ...base.shared!, role: "write", can_edit: true, times_locked: true, organizer: "bob@example.com" },
    };
    renderIt();
    expect(screen.getByTestId("shared-times-locked").textContent).toMatch(/Only bob@example.com can change the time/);
    expect(screen.getByRole("button", { name: "Edit" })).toBeDefined();
    expect(screen.queryByRole("button", { name: "Delete" })).toBeNull();
  });

  it("shows a free/busy block as busy time only, without Edit or Delete", () => {
    state.event = {
      ...base,
      id: `share:${"a".repeat(32)}:busy-0123456789abcdef`,
      title: "Busy",
      source: "shared-freebusy",
      color: "busy",
      shared: { ...base.shared!, role: "freebusy", can_edit: false },
    };
    renderIt();
    expect(screen.getByText("Busy")).toBeDefined();
    expect(screen.getByTestId("shared-read-only").textContent).toBe("Only free/busy times are shared with you.");
    expect(screen.queryByRole("button", { name: "Edit" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Delete" })).toBeNull();
  });
});
