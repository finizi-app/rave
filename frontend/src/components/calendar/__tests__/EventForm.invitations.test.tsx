import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import type { CalendarEvent, OwnCalendar, SchedulingInfo, SharedCalendar } from "@/types/calendar";

vi.mock("framer-motion", () => ({
  AnimatePresence: ({ children }: { children: ReactNode }) => <>{children}</>,
  motion: { div: ({ children, ...props }: React.HTMLAttributes<HTMLDivElement>) => <div {...props}>{children}</div> },
}));

const { state, createEvent, updateEvent, editing, scheduling, own } = vi.hoisted(() => ({
  state: {
    showEventForm: true,
    editingEventId: null as string | null,
    closeEventForm: vi.fn(),
    selectedDate: new Date(2026, 11, 16, 18, 0),
  },
  createEvent: { isPending: false, mutate: vi.fn() },
  updateEvent: { isPending: false, mutate: vi.fn() },
  editing: { event: null as CalendarEvent | null },
  scheduling: { info: undefined as SchedulingInfo | undefined, asked: [] as unknown[] },
  own: { list: [] as OwnCalendar[], shared: [] as SharedCalendar[] },
}));

vi.mock("@/stores/useCalendarStore", () => ({
  useCalendarStore: (selector: (s: typeof state) => unknown) => selector(state),
}));
vi.mock("@/stores/useUiStore", () => ({
  useUiStore: (selector: (s: { effectiveAnimationMode: string }) => unknown) => selector({ effectiveAnimationMode: "off" }),
}));
vi.mock("@/hooks/useOwnCalendars", () => ({ useOwnCalendarList: () => own.list, useSharedCalendarList: () => own.shared }));
vi.mock("@/hooks/useGraphCalendars", () => ({ useGraphCalendars: () => ({ data: undefined }), graphOrigin: () => null }));
vi.mock("@/hooks/useCalDavAccounts", () => ({ useCalDavAccounts: () => ({ data: undefined }) }));
vi.mock("@/hooks/useCalendar", () => ({
  useGoogleCalendars: () => ({ data: undefined }),
  useCalendarEvent: () => ({ data: editing.event }),
  useCreateEvent: () => createEvent,
  useUpdateEvent: () => updateEvent,
  useSchedulingInfo: (target: unknown) => {
    scheduling.asked.push(target);
    return { data: target ? scheduling.info : undefined };
  },
}));

import { EventForm } from "../EventForm";

const rave = (over: Partial<SchedulingInfo> = {}): SchedulingInfo => ({
  by: "rave",
  from: { identity_id: 1, email: "alice@example.com", name: "Alice" },
  demo: false,
  limits: { per_hour: 200, per_day: 1000, guests: 100 },
  ...over,
});

function fill(guests: string) {
  fireEvent.change(screen.getByLabelText("Event title"), { target: { value: "Planning" } });
  fireEvent.click(screen.getByText("Add attendees"));
  fireEvent.change(document.getElementById("event-attendees")!, { target: { value: guests } });
}

function submit() {
  fireEvent.submit(screen.getByLabelText("Event title").closest("form")!);
}

describe("EventForm invitations", () => {
  beforeEach(() => {
    createEvent.mutate.mockClear();
    updateEvent.mutate.mockClear();
    state.editingEventId = null;
    editing.event = null;
    scheduling.info = rave();
    scheduling.asked = [];
    own.list = [];
    own.shared = [];
    try {
      localStorage.removeItem("rav-calendar-target");
    } catch {
      // no storage
    }
  });

  it("says Rave will email the guests and from which address", () => {
    render(<EventForm />);
    fill("bob@example.com, carol@example.com");
    expect(screen.getByTestId("invitation-notice").textContent).toContain(
      "Rave will email invitations to 2 guests from alice@example.com.",
    );
    // Rave's default calendar is asked about.
    expect(scheduling.asked).toContainEqual({ calendar: null });
    submit();
    expect(createEvent.mutate.mock.calls[0][0].quiet).toBeUndefined();
  });

  it("leaves the organizer out of the count", () => {
    render(<EventForm />);
    fill("bob@example.com, Alice@example.com");
    expect(screen.getByTestId("invitation-notice").textContent).toContain("to 1 guest from");
  });

  it("can save without emailing the guests this time", () => {
    render(<EventForm />);
    fill("bob@example.com");
    fireEvent.click(screen.getByTestId("invitation-send"));
    expect(screen.getByTestId("invitation-notice").textContent).toContain("The guests are not emailed this time.");
    submit();
    expect(createEvent.mutate.mock.calls[0][0]).toMatchObject({ attendees: '["bob@example.com"]', quiet: true });
  });

  it("says nothing for a calendar whose server tells the guests, or without guests", () => {
    scheduling.info = rave({ by: "server" });
    const { unmount } = render(<EventForm />);
    fill("bob@example.com");
    expect(screen.queryByTestId("invitation-notice")).toBeNull();
    unmount();
    scheduling.info = rave();
    render(<EventForm />);
    fill("");
    expect(screen.queryByTestId("invitation-notice")).toBeNull();
  });

  it("tells the demo sends nothing", () => {
    scheduling.info = rave({ demo: true });
    render(<EventForm />);
    fill("bob@example.com");
    expect(screen.getByTestId("invitation-notice").textContent).toContain("The demo sends no invitations");
    expect(screen.queryByTestId("invitation-send")).toBeNull();
  });

  it("warns above the guest limit", () => {
    scheduling.info = rave({ limits: { per_hour: 200, per_day: 1000, guests: 2 } });
    render(<EventForm />);
    fill("bob@example.com, carol@example.com, dave@example.com");
    expect(screen.getByTestId("invitation-notice").textContent).toContain("At most 2 guests can be invited by email.");
  });

  it("says an update goes to the guests and sends quiet when unticked", () => {
    editing.event = {
      id: "e1",
      title: "Planning",
      description: "",
      location: "",
      start_time: "2026-12-23T09:00:00",
      end_time: "2026-12-23T10:00:00",
      all_day: false,
      recurrence_rule: null,
      attendees: '["bob@example.com"]',
      organizer: "alice@example.com",
      status: "confirmed",
      source: "manual",
      source_uid: null,
      meeting_url: null,
      color: null,
      reminder_minutes: null,
      created_at: "",
      updated_at: "",
      calendar_id: 3,
    };
    state.editingEventId = "e1";
    render(<EventForm />);
    expect(scheduling.asked).toContainEqual({ calendar: 3 });
    expect(screen.getByTestId("invitation-notice").textContent).toContain("Rave will email this change to 1 guest");
    fireEvent.click(screen.getByTestId("invitation-send"));
    submit();
    expect(updateEvent.mutate.mock.calls[0][0]).toMatchObject({ id: "e1", quiet: true });
  });

  it("tells the guests taken off get a cancellation, with the box to keep quiet", () => {
    editing.event = {
      id: "e3",
      title: "Planning",
      description: "",
      location: "",
      start_time: "2026-12-23T09:00:00",
      end_time: "2026-12-23T10:00:00",
      all_day: false,
      recurrence_rule: null,
      attendees: '["bob@example.com","carol@example.com"]',
      organizer: "alice@example.com",
      status: "confirmed",
      source: "manual",
      source_uid: null,
      meeting_url: null,
      color: null,
      reminder_minutes: null,
      created_at: "",
      updated_at: "",
      calendar_id: 3,
    };
    state.editingEventId = "e3";
    const { unmount } = render(<EventForm />);
    // Every guest typed away.
    fireEvent.change(document.getElementById("event-attendees")!, { target: { value: "" } });
    expect(screen.getByTestId("invitation-notice").textContent).toContain("Rave will email a cancellation to 2 guests from alice@example.com.");
    fireEvent.click(screen.getByTestId("invitation-send"));
    submit();
    expect(updateEvent.mutate.mock.calls[0][0]).toMatchObject({ id: "e3", attendees: "[]", quiet: true });
    unmount();
    // The attendees field taken away: the same notice.
    updateEvent.mutate.mockClear();
    render(<EventForm />);
    fireEvent.click(screen.getByLabelText("Remove attendees"));
    expect(screen.getByTestId("invitation-notice").textContent).toContain("Rave will email a cancellation to 2 guests");
    submit();
    expect(updateEvent.mutate.mock.calls[0][0].quiet).toBeUndefined();
  });

  it("does not offer to send for someone else's meeting", () => {
    editing.event = {
      id: "e2",
      title: "Board meeting",
      description: "",
      location: "",
      start_time: "2026-12-23T09:00:00",
      end_time: "2026-12-23T10:00:00",
      all_day: false,
      recurrence_rule: null,
      attendees: '["alice@example.com","bob@example.com"]',
      organizer: "dave@example.org",
      status: "confirmed",
      source: "invite",
      source_uid: "board@example.org",
      meeting_url: null,
      color: null,
      reminder_minutes: null,
      created_at: "",
      updated_at: "",
      calendar_id: 1,
    };
    state.editingEventId = "e2";
    render(<EventForm />);
    expect(screen.queryByTestId("invitation-notice")).toBeNull();
  });
  it("a new meeting in a calendar shared with the user goes from the user's own account", () => {
    own.list = [{ id: 1, uid: "u1", name: "", color: "blue", default: true, position: 1, events: 0, members: 0 } as OwnCalendar];
    own.shared = [
      { share: "a".repeat(32), owner_login: "bob@example.com", owner_name: "Bob", name: "Family", color: "purple", member_color: null, role: "write", reminder: null, available: true },
    ];
    render(<EventForm />);
    fireEvent.change(screen.getByTestId("event-calendar-target"), { target: { value: `shared:${"a".repeat(32)}` } });
    fill("guest@example.org");
    expect(scheduling.asked).toContainEqual({ shared: true });
    expect(screen.getByTestId("invitation-notice").textContent).toContain("Rave will email invitations to 1 guest from alice@example.com.");
  });

  it("in a shared calendar, offers to send only for a meeting the user made", () => {
    const shared = (mails: boolean): CalendarEvent => ({
      id: `share:${"a".repeat(32)}:e3`,
      title: "Party",
      description: "",
      location: "",
      start_time: "2026-12-23T09:00:00",
      end_time: "2026-12-23T10:00:00",
      all_day: false,
      recurrence_rule: null,
      attendees: '["guest@example.org"]',
      organizer: "",
      status: "confirmed",
      source: "shared",
      source_uid: null,
      meeting_url: null,
      color: null,
      reminder_minutes: null,
      created_at: "",
      updated_at: "",
      shared: { share: "a".repeat(32), owner: "bob@example.com", owner_name: "Bob", role: "write", can_edit: true, ...(mails ? { mails_guests: true } : {}) },
    });
    editing.event = shared(true);
    state.editingEventId = editing.event.id;
    const { unmount } = render(<EventForm />);
    expect(scheduling.asked).toContainEqual({ shared: true });
    expect(screen.getByTestId("invitation-notice").textContent).toContain("Rave will email this change to 1 guest");
    unmount();
    editing.event = shared(false);
    render(<EventForm />);
    expect(screen.queryByTestId("invitation-notice")).toBeNull();
  });
});
