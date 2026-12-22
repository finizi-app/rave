import { fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import type { CalendarEvent } from "@/types/calendar";

vi.mock("framer-motion", () => ({
  AnimatePresence: ({ children }: { children: ReactNode }) => <>{children}</>,
  motion: { div: ({ children, ...props }: React.HTMLAttributes<HTMLDivElement>) => <div {...props}>{children}</div> },
}));

const { state, createEvent, updateEvent, editing, caldav } = vi.hoisted(() => ({
  state: {
    showEventForm: true,
    editingEventId: null as string | null,
    closeEventForm: vi.fn(),
    // Wednesday 16 December 2026, 18:00 local.
    selectedDate: new Date(2026, 11, 16, 18, 0),
  },
  createEvent: { isPending: false, mutate: vi.fn() },
  updateEvent: { isPending: false, mutate: vi.fn() },
  editing: { event: null as CalendarEvent | null },
  caldav: { data: undefined as unknown },
}));

vi.mock("@/stores/useCalendarStore", () => ({
  useCalendarStore: (selector: (s: typeof state) => unknown) => selector(state),
}));
vi.mock("@/stores/useUiStore", () => ({
  useUiStore: (selector: (s: { effectiveAnimationMode: string }) => unknown) => selector({ effectiveAnimationMode: "off" }),
}));
vi.mock("@/hooks/useOwnCalendars", () => ({ useOwnCalendarList: () => [], useSharedCalendarList: () => [] }));
vi.mock("@/hooks/useGraphCalendars", () => ({ useGraphCalendars: () => ({ data: undefined }), graphOrigin: () => null }));
vi.mock("@/hooks/useCalDavAccounts", () => ({ useCalDavAccounts: () => caldav }));
vi.mock("@/hooks/useCalendar", () => ({
  useGoogleCalendars: () => ({ data: undefined }),
  useCalendarEvent: () => ({ data: editing.event }),
  useCreateEvent: () => createEvent,
  useUpdateEvent: () => updateEvent,
}));

import { EventForm } from "../EventForm";

/** An occurrence of a weekly series in Rave's own calendar. */
function occurrence(rule = "FREQ=WEEKLY;BYDAY=WE;COUNT=10"): CalendarEvent {
  return {
    id: "m1_20261223T180000",
    title: "Choir",
    description: "",
    location: "",
    start_time: "2026-12-23T18:00:00",
    end_time: "2026-12-23T19:30:00",
    all_day: false,
    recurrence_rule: rule,
    attendees: "[]",
    organizer: "",
    status: "confirmed",
    source: "manual",
    source_uid: null,
    meeting_url: null,
    color: "green",
    reminder_minutes: null,
    created_at: "",
    updated_at: "",
    series_id: "m1",
    recurrence_id: "2026-12-23T18:00:00",
  };
}

function submit() {
  fireEvent.submit(screen.getByLabelText("Event title").closest("form")!);
}

describe("EventForm repeat", () => {
  beforeEach(() => {
    createEvent.mutate.mockClear();
    updateEvent.mutate.mockClear();
    state.editingEventId = null;
    editing.event = null;
    caldav.data = undefined;
  });

  it("creates a weekly event from the quick choices", () => {
    render(<EventForm />);
    fireEvent.change(screen.getByLabelText("Event title"), { target: { value: "Choir" } });
    fireEvent.click(screen.getByText("Repeat"));
    // Weekly on the start's weekday by default, in words below.
    const preset = screen.getByLabelText("Repeats") as HTMLSelectElement;
    expect(preset.value).toBe("weekly");
    expect(screen.getByTestId("repeat-summary").textContent).toBe("Weekly on Wednesday");
    fireEvent.change(preset, { target: { value: "monthlyWeekday" } });
    expect(screen.getByTestId("repeat-summary").textContent).toBe("Monthly on the third Wednesday");
    submit();
    expect(createEvent.mutate).toHaveBeenCalledTimes(1);
    expect(createEvent.mutate.mock.calls[0][0]).toMatchObject({ title: "Choir", recurrence_rule: "FREQ=MONTHLY;BYDAY=3WE" });
  });

  it("builds a custom rule and refuses an impossible one", () => {
    render(<EventForm />);
    fireEvent.change(screen.getByLabelText("Event title"), { target: { value: "Training" } });
    fireEvent.click(screen.getByText("Repeat"));
    fireEvent.change(screen.getByLabelText("Repeats"), { target: { value: "custom" } });
    fireEvent.change(screen.getByLabelText("Interval"), { target: { value: "2" } });
    fireEvent.click(screen.getByTitle("Monday"));
    fireEvent.click(screen.getByLabelText("After"));
    expect(screen.getByTestId("repeat-summary").textContent).toBe("Every 2 weeks on Monday and Wednesday, 10 times");
    fireEvent.change(screen.getByRole("spinbutton", { name: "After" }), { target: { value: "1001" } });
    expect(screen.getByRole("alert").textContent).toBe("The number of times must be 1 to 1000.");
    submit();
    expect(createEvent.mutate).not.toHaveBeenCalled();
    fireEvent.change(screen.getByRole("spinbutton", { name: "After" }), { target: { value: "6" } });
    submit();
    expect(createEvent.mutate.mock.calls[0][0].recurrence_rule).toBe("FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE;COUNT=6");
  });

  it("asks which occurrences a change applies to", () => {
    editing.event = occurrence();
    state.editingEventId = editing.event.id;
    render(<EventForm />);
    // The custom rule is shown as it is.
    expect(screen.getByTestId("repeat-summary").textContent).toBe("Weekly on Wednesday, 10 times");
    fireEvent.change(screen.getByLabelText("Event title"), { target: { value: "Choir (concert)" } });
    submit();
    expect(updateEvent.mutate).not.toHaveBeenCalled();
    const scope = screen.getByTestId("recurring-scope");
    expect(within(scope).getByLabelText("This event")).toBeTruthy();
    fireEvent.click(within(scope).getByLabelText("This and following events"));
    fireEvent.click(within(scope).getByText("Save"));
    const [body] = updateEvent.mutate.mock.calls[0];
    expect(body).toMatchObject({ id: "m1_20261223T180000", scope: "following", title: "Choir (concert)" });
    // The repetition was not touched: not sent.
    expect(body.recurrence_rule).toBeUndefined();
  });

  it("offers only following or all when the repetition changes", () => {
    editing.event = occurrence("FREQ=WEEKLY;BYDAY=WE");
    state.editingEventId = editing.event.id;
    render(<EventForm />);
    fireEvent.change(screen.getByLabelText("Repeats"), { target: { value: "daily" } });
    submit();
    const scope = screen.getByTestId("recurring-scope");
    expect(within(scope).queryByLabelText("This event")).toBeNull();
    fireEvent.click(within(scope).getByLabelText("All events"));
    fireEvent.click(within(scope).getByText("Save"));
    expect(updateEvent.mutate.mock.calls[0][0]).toMatchObject({ scope: "all", recurrence_rule: "FREQ=DAILY" });
  });

  it("ends the repetition with an empty rule", () => {
    editing.event = occurrence("FREQ=WEEKLY;BYDAY=WE");
    state.editingEventId = editing.event.id;
    render(<EventForm />);
    fireEvent.click(screen.getByLabelText("Do not repeat"));
    submit();
    fireEvent.click(within(screen.getByTestId("recurring-scope")).getByText("Save"));
    expect(updateEvent.mutate.mock.calls[0][0]).toMatchObject({ scope: "following", recurrence_rule: "" });
  });
});

describe("EventForm calendar choice", () => {
  beforeEach(() => {
    createEvent.mutate.mockClear();
    state.editingEventId = null;
    editing.event = null;
    try {
      localStorage.clear();
    } catch {
      // not kept
    }
  });

  it("offers the CalDAV calendars the server lets the user change", () => {
    const calendar = (id: number, name: string, can_write: boolean, visible = true) => ({ id, name, color: "blue", visible, reminder_minutes: null, events: 0, can_write });
    caldav.data = {
      available: true,
      accounts: [{ id: 4, name: "Home server", calendars: [calendar(11, "Family", true), calendar(12, "Shared", false), calendar(13, "Hidden", true, false)] }],
    };
    render(<EventForm />);
    const picker = screen.getByRole("combobox");
    const options = within(picker).getAllByRole("option").map((o) => o.textContent);
    expect(options).toEqual(["Rave (this server)", "Family"]);
    fireEvent.change(picker, { target: { value: "caldav:11" } });
    fireEvent.change(screen.getByLabelText("Event title"), { target: { value: "Dinner" } });
    submit();
    const body = createEvent.mutate.mock.calls[0][0];
    expect(body.caldav).toBe(11);
    expect(body.google).toBeUndefined();
  });
});
