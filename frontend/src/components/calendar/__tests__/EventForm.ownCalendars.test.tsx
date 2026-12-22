import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import type { CalendarEvent, OwnCalendar, SharedCalendar } from "@/types/calendar";

vi.mock("framer-motion", () => ({
  AnimatePresence: ({ children }: { children: ReactNode }) => <>{children}</>,
  motion: { div: ({ children, ...props }: React.HTMLAttributes<HTMLDivElement>) => <div {...props}>{children}</div> },
}));

const { state, createEvent, updateEvent, editing, own } = vi.hoisted(() => ({
  state: {
    showEventForm: true,
    editingEventId: null as string | null,
    closeEventForm: vi.fn(),
    selectedDate: new Date(2026, 11, 16, 18, 0),
  },
  createEvent: { isPending: false, mutate: vi.fn() },
  updateEvent: { isPending: false, mutate: vi.fn() },
  editing: { event: null as CalendarEvent | null },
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
}));

import { EventForm } from "../EventForm";

const cal = (id: number, name: string, color: string, isDefault = false): OwnCalendar => ({
  id,
  uid: `u${id}`,
  name,
  color,
  default: isDefault,
  position: id,
  events: 0,
  members: 0,
});

function event(calendarId: number, color: string | null): CalendarEvent {
  return {
    id: "e1",
    title: "Dentist",
    description: "",
    location: "",
    start_time: "2026-12-23T09:00:00",
    end_time: "2026-12-23T10:00:00",
    all_day: false,
    recurrence_rule: null,
    attendees: "[]",
    organizer: "",
    status: "confirmed",
    source: "manual",
    source_uid: null,
    meeting_url: null,
    color,
    reminder_minutes: null,
    created_at: "",
    updated_at: "",
    calendar_id: calendarId,
  };
}

function submit() {
  fireEvent.submit(screen.getByLabelText("Event title").closest("form")!);
}

describe("EventForm with several own calendars", () => {
  beforeEach(() => {
    createEvent.mutate.mockClear();
    updateEvent.mutate.mockClear();
    state.editingEventId = null;
    editing.event = null;
    own.list = [];
    own.shared = [];
  });

  it("shows no calendar choice with only the default calendar", () => {
    own.list = [cal(1, "", "blue", true)];
    render(<EventForm />);
    expect(screen.queryByTestId("event-calendar-target")).toBeNull();
    fireEvent.change(screen.getByLabelText("Event title"), { target: { value: "Dentist" } });
    submit();
    expect(createEvent.mutate.mock.calls[0][0].calendar).toBeUndefined();
  });

  it("creates in the chosen calendar, taking its colour", () => {
    own.list = [cal(1, "", "blue", true), cal(7, "Family", "green")];
    render(<EventForm />);
    const picker = screen.getByTestId("event-calendar-target") as HTMLSelectElement;
    expect([...picker.options].map((o) => o.textContent)).toEqual(["Rave", "Family"]);
    fireEvent.change(picker, { target: { value: "rave:7" } });
    fireEvent.change(screen.getByLabelText("Event title"), { target: { value: "Dentist" } });
    submit();
    const [body] = createEvent.mutate.mock.calls[0];
    expect(body.calendar).toBe(7);
    // The calendar's own colour: none stored, so it follows the calendar.
    expect(body.color).toBe("");
  });

  it("moves an event to another own calendar", () => {
    own.list = [cal(1, "", "blue", true), cal(7, "Family", "green")];
    editing.event = event(1, null);
    state.editingEventId = "e1";
    render(<EventForm />);
    expect(screen.queryByTestId("event-calendar-target")).toBeNull();
    const move = screen.getByTestId("event-calendar-move") as HTMLSelectElement;
    expect(move.value).toBe("1");
    fireEvent.change(move, { target: { value: "7" } });
    submit();
    const [body] = updateEvent.mutate.mock.calls[0];
    expect(body).toMatchObject({ id: "e1", calendar_id: 7, color: "" });
  });

  it("sends no move when the calendar stays", () => {
    own.list = [cal(1, "", "blue", true), cal(7, "Family", "green")];
    editing.event = event(7, "red");
    state.editingEventId = "e1";
    render(<EventForm />);
    fireEvent.change(screen.getByLabelText("Event title"), { target: { value: "Dentist (moved)" } });
    submit();
    const [body] = updateEvent.mutate.mock.calls[0];
    expect(body.calendar_id).toBeUndefined();
    expect(body.color).toBe("red");
  });

  const share = (role: "read" | "write", available = true): SharedCalendar => ({
    share: "a".repeat(32),
    owner_login: "bob@example.com",
    owner_name: "Bob",
    name: "Family",
    color: "purple",
    member_color: null,
    role,
    reminder: null,
    available,
  });

  it("offers calendars shared with Read and edit, and leaves colour and reminders to each member", () => {
    localStorage.clear();
    own.list = [cal(1, "", "blue", true)];
    own.shared = [share("write"), { ...share("read"), share: "b".repeat(32), name: "Club" }, { ...share("write", false), share: "c".repeat(32), name: "Gone" }];
    render(<EventForm />);
    const picker = screen.getByTestId("event-calendar-target") as HTMLSelectElement;
    expect([...picker.options].map((o) => o.textContent)).toEqual([expect.stringMatching(/this server/), "Family (Bob)"]);
    fireEvent.change(picker, { target: { value: `shared:${"a".repeat(32)}` } });
    expect(screen.queryByRole("group", { name: /Colou?r/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /reminder/i })).toBeNull();
    fireEvent.change(screen.getByLabelText("Event title"), { target: { value: "Dentist" } });
    submit();
    const [body] = createEvent.mutate.mock.calls[0];
    expect(body.shared).toBe("a".repeat(32));
    expect(body.calendar).toBeUndefined();
    expect(body.google).toBeUndefined();
    expect(body.color).toBeUndefined();
    expect(body.reminder_minutes).toBeUndefined();
    localStorage.clear();
  });

  it("keeps the times and guests of a shared meeting someone else organizes", () => {
    own.list = [cal(1, "", "blue", true)];
    editing.event = {
      ...event(0, null),
      id: `share:${"a".repeat(32)}:e1`,
      calendar_id: undefined,
      source: "shared",
      attendees: '["dave@example.com"]',
      shared: { share: "a".repeat(32), owner: "bob@example.com", owner_name: "Bob", role: "write", can_edit: true, times_locked: true, organizer: "bob@example.com" },
    };
    state.editingEventId = editing.event.id;
    render(<EventForm />);
    expect(screen.getByTestId("event-times-locked")).toBeDefined();
    fireEvent.change(screen.getByLabelText("Event title"), { target: { value: "Dentist (Bob)" } });
    submit();
    const [body] = updateEvent.mutate.mock.calls[0];
    expect(body.title).toBe("Dentist (Bob)");
    for (const field of ["start_time", "end_time", "all_day", "attendees", "recurrence_rule", "color", "reminder_minutes", "calendar_id"]) {
      expect(body[field], field).toBeUndefined();
    }
  });
});
