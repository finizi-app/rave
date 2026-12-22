import { fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import type { CalendarEvent, SchedulingInfo } from "@/types/calendar";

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
    selector({ selectedEvent: "ev-1", selectEvent: () => {}, openEventForm: () => {}, setDate: () => {} }),
}));
vi.mock("@/stores/useUiStore", () => ({
  useUiStore: (selector: (s: { effectiveAnimationMode: string }) => unknown) => selector({ effectiveAnimationMode: "off" }),
}));
vi.mock("@/hooks/useCalendarSubscriptions", () => ({ useCalendarSubscriptions: () => ({ data: undefined }) }));
vi.mock("@/hooks/useCalDavAccounts", () => ({ useCalDavAccounts: () => ({ data: undefined }), caldavOrigin: () => null }));
vi.mock("@/hooks/useGraphCalendars", () => ({ useGraphCalendars: () => ({ data: undefined }), graphOrigin: () => null }));

const state = vi.hoisted(() => ({
  event: null as unknown,
  info: undefined as unknown,
  asked: [] as unknown[],
  remove: { isPending: false, mutate: vi.fn() },
}));
vi.mock("@/hooks/useCalendar", () => ({
  useCalendarEvent: () => ({ data: state.event }),
  useDeleteEvent: () => state.remove,
  useRespondEvent: () => ({ isPending: false, mutate: vi.fn() }),
  useSchedulingInfo: (target: unknown) => {
    state.asked.push(target);
    return { data: target ? state.info : undefined };
  },
}));

import { EventDetail } from "../EventDetail";
import { CalendarContextMenu } from "../CalendarContextMenu";

const rave = (over: Partial<SchedulingInfo> = {}): SchedulingInfo => ({
  by: "rave",
  from: { identity_id: 1, email: "alice@example.com", name: "Alice" },
  demo: false,
  limits: { per_hour: 200, per_day: 1000, guests: 100 },
  ...over,
});

const meeting = (over: Partial<CalendarEvent> = {}): CalendarEvent => ({
  id: "ev-1",
  title: "Planning",
  description: "",
  location: "",
  start_time: "2027-03-01T09:00:00",
  end_time: "2027-03-01T10:00:00",
  all_day: false,
  recurrence_rule: null,
  attendees: '["bob@example.com","carol@example.com"]',
  organizer: "alice@example.com",
  status: "confirmed",
  source: "local",
  source_uid: null,
  meeting_url: null,
  color: "blue",
  reminder_minutes: null,
  created_at: "",
  updated_at: "",
  calendar_id: 1,
  ...over,
});

const CANCEL_TEXT = "Rave will email a cancellation to 2 guests from alice@example.com.";

function openDetailDelete() {
  render(<EventDetail timeFormat="24h" />);
  fireEvent.click(screen.getByTitle("Delete event"));
}

/** The confirm button of the open delete popover (the second "Delete"). */
function confirmButton() {
  const all = screen.getAllByRole("button", { name: "Delete" });
  return all[all.length - 1];
}

describe("deleting a meeting with guests", () => {
  beforeEach(() => {
    state.event = meeting();
    state.info = rave();
    state.asked = [];
    state.remove.mutate.mockClear();
  });

  it("says the guests get a cancellation and sends one by default", () => {
    openDetailDelete();
    expect(screen.getByTestId("invitation-notice").textContent).toContain(CANCEL_TEXT);
    expect((screen.getByTestId("invitation-send") as HTMLInputElement).checked).toBe(true);
    expect(state.asked).toContainEqual({ calendar: 1 });
    fireEvent.click(confirmButton());
    expect(state.remove.mutate.mock.calls[0][0]).toEqual({ id: "ev-1", quiet: undefined });
  });

  it("can delete without emailing the guests", () => {
    openDetailDelete();
    fireEvent.click(screen.getByTestId("invitation-send"));
    expect(screen.getByTestId("invitation-notice").textContent).toContain("The guests are not emailed this time.");
    fireEvent.click(confirmButton());
    expect(state.remove.mutate.mock.calls[0][0]).toEqual({ id: "ev-1", quiet: true });
  });

  it("offers the choice for a repeating meeting, with the occurrences to delete", () => {
    state.event = meeting({ recurrence_rule: "FREQ=WEEKLY" });
    openDetailDelete();
    const scope = screen.getByTestId("recurring-scope");
    expect(within(scope).getByTestId("invitation-notice").textContent).toContain(CANCEL_TEXT);
    fireEvent.click(within(scope).getByLabelText("All events"));
    fireEvent.click(within(scope).getByTestId("invitation-send"));
    fireEvent.click(within(scope).getByRole("button", { name: "Delete" }));
    expect(state.remove.mutate.mock.calls[0][0]).toEqual({ id: "ev-1", scope: "all", quiet: true });
  });

  it("ticks the box again the next time the confirmation opens", () => {
    openDetailDelete();
    fireEvent.click(screen.getByTestId("invitation-send"));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    fireEvent.click(screen.getByTitle("Delete event"));
    expect((screen.getByTestId("invitation-send") as HTMLInputElement).checked).toBe(true);
  });

  it("says nothing where the server or provider tells the guests, or without guests", () => {
    state.info = rave({ by: "server" });
    const { unmount } = render(<EventDetail timeFormat="24h" />);
    fireEvent.click(screen.getByTitle("Delete event"));
    expect(screen.queryByTestId("invitation-notice")).toBeNull();
    fireEvent.click(confirmButton());
    expect(state.remove.mutate.mock.calls[0][0]).toEqual({ id: "ev-1", quiet: undefined });
    unmount();

    state.info = rave();
    state.event = meeting({ attendees: "[]" });
    openDetailDelete();
    expect(screen.queryByTestId("invitation-notice")).toBeNull();
  });

  it("tells the demo sends no cancellations", () => {
    state.info = rave({ demo: true });
    openDetailDelete();
    expect(screen.getByTestId("invitation-notice").textContent).toContain("The demo sends no cancellations.");
    expect(screen.queryByTestId("invitation-send")).toBeNull();
  });

  it("has the same choice in the calendar's context menu", () => {
    const menu = { x: 10, y: 10, type: "event" as const, eventId: "ev-1", eventTitle: "Planning" };
    const { unmount } = render(<CalendarContextMenu state={menu} onClose={vi.fn()} timeFormat="24h" />);
    fireEvent.click(screen.getByText("Delete"));
    expect(screen.getByTestId("invitation-notice").textContent).toContain(CANCEL_TEXT);
    fireEvent.click(screen.getByTestId("invitation-send"));
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    expect(state.remove.mutate.mock.calls[0][0]).toEqual({ id: "ev-1", quiet: true });
    unmount();

    state.remove.mutate.mockClear();
    render(<CalendarContextMenu state={{ ...menu, recurring: true }} onClose={vi.fn()} timeFormat="24h" />);
    fireEvent.click(screen.getByText("Delete"));
    expect(screen.getByTestId("invitation-notice").textContent).toContain(CANCEL_TEXT);
    fireEvent.click(screen.getByText("This event"));
    expect(state.remove.mutate.mock.calls[0][0]).toEqual({ id: "ev-1", scope: "this", quiet: undefined });
  });
});
