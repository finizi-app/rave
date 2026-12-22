import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { forwardRef, type ReactNode } from "react";
import { useCalendarStore } from "@/stores/useCalendarStore";

const env = vi.hoisted(() => ({
  mode: "medium" as "rich" | "medium" | "subtle" | "off",
  reduced: false,
  mobile: true,
}));

vi.mock("framer-motion", () => ({
  AnimatePresence: ({ children }: { children: ReactNode }) => <>{children}</>,
  animate: vi.fn(() => Promise.resolve()),
  useReducedMotion: () => env.reduced,
}));

vi.mock("@/lib/motion/AnimatedDiv", () => ({
  AnimatedDiv: forwardRef<HTMLDivElement, Record<string, unknown>>(function AnimatedDiv(props, ref) {
    // eslint-disable-next-line @typescript-eslint/no-unused-vars
    const { variants, initial, animate, exit, ...rest } = props;
    return <div ref={ref} {...(rest as React.HTMLAttributes<HTMLDivElement>)} />;
  }),
}));

vi.mock("@/stores/useUiStore", () => ({
  useUiStore: (selector: (s: { effectiveAnimationMode: string }) => unknown) =>
    selector({ effectiveAnimationMode: env.mode }),
}));

vi.mock("@/hooks/useIsMobile", () => ({ useIsMobile: () => env.mobile }));
vi.mock("@/hooks/useCalendar", () => ({
  useCalendarSettings: () => ({ data: { week_starts_on: 1, show_week_numbers: true, time_format: "24h" } }),
}));

const ymd = (d: Date) => `${d.getFullYear()}-${d.getMonth() + 1}-${d.getDate()}`;
function pane(name: string) {
  function View({ date, background }: { date: Date; background?: boolean }) {
    return (
      <div data-testid={`view-${ymd(date)}`} data-background={String(!!background)}>
        {name} {ymd(date)}
      </div>
    );
  }
  return View;
}
vi.mock("../MonthView", () => ({ MonthView: pane("month") }));
vi.mock("../WeekView", () => ({ WeekView: pane("week") }));
vi.mock("../DayView", () => ({ DayView: pane("day") }));
vi.mock("../EventForm", () => ({ EventForm: () => null }));
vi.mock("../EventDetail", () => ({ EventDetail: () => null }));
vi.mock("@/components/shared/SyncWarnings", () => ({ SyncWarnings: () => null }));
vi.mock("../CalendarQuickList", () => ({ CalendarQuickList: () => null, CalendarQuickListButton: () => null }));
const held = vi.hoisted(() => ({ send: vi.fn(() => Promise.resolve()) }));
vi.mock("@/lib/calendarInvitations", () => ({ sendHeldInvitations: held.send }));

import { CalendarPanel } from "../CalendarPanel";

const WIDTH = 400;
const vibrate = vi.fn();

function touch(target: EventTarget, type: string, points: [number, number][] = []) {
  const e = new Event(type, { bubbles: true, cancelable: true });
  Object.defineProperty(e, "touches", { value: points.map(([clientX, clientY]) => ({ clientX, clientY })) });
  act(() => {
    target.dispatchEvent(e);
  });
  return e;
}

function setup(view: "month" | "week" | "day", date = new Date(2026, 11, 4, 12)) {
  useCalendarStore.setState({ viewMode: view, selectedDate: date });
  render(<CalendarPanel />);
  const area = screen.getByTestId("calendar-swipe-area");
  const track = () => screen.getByTestId("calendar-swipe-track");
  const current = () => track().querySelector<HTMLElement>('[data-calendar-pane="current"]')!;
  return { area, track, current };
}

describe("CalendarPanel swipe (phone)", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date(2026, 11, 4, 12));
    env.mode = "medium";
    env.reduced = false;
    env.mobile = true;
    vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockReturnValue(WIDTH);
    Object.defineProperty(window, "innerWidth", { value: WIDTH, configurable: true });
    Object.defineProperty(navigator, "vibrate", { value: vibrate, configurable: true });
    vibrate.mockClear();
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("renders the previous and next periods beside the current one, inert", () => {
    const { track } = setup("month");
    const panes = track().querySelectorAll<HTMLElement>("[data-calendar-pane]");
    expect([...panes].map((p) => p.dataset.calendarPane)).toEqual(["prev", "current", "next"]);
    expect(screen.getByTestId("view-2026-11-4").dataset.background).toBe("true");
    expect(screen.getByTestId("view-2026-12-4").dataset.background).toBe("false");
    expect(screen.getByTestId("view-2027-1-4").dataset.background).toBe("true");
    expect(panes[0].hasAttribute("inert")).toBe(true);
    expect(panes[1].hasAttribute("inert")).toBe(false);
    expect(panes[0].style.transform).toBe("translateX(-100%)");
    expect(panes[2].style.transform).toBe("translateX(100%)");
  });

  it("lets the pages follow the finger and buzzes once at the threshold", () => {
    const { area, track } = setup("week");
    touch(area, "touchstart", [[300, 300]]);
    touch(area, "touchmove", [[285, 301]]);
    expect(track().style.transform).toBe("translateX(-15px)");
    touch(area, "touchmove", [[200, 302]]);
    expect(track().style.transform).toBe("translateX(-100px)");
    expect(vibrate).not.toHaveBeenCalled();
    touch(area, "touchmove", [[150, 302]]);
    touch(area, "touchmove", [[140, 302]]);
    expect(vibrate).toHaveBeenCalledTimes(1);
    expect(vibrate).toHaveBeenCalledWith(10);
  });

  it("past the threshold slides the next period in, then changes the date and the title", () => {
    const { area, track, current } = setup("month");
    expect(screen.getByText("December 2026")).toBeTruthy();
    touch(area, "touchstart", [[300, 300]]);
    touch(area, "touchmove", [[290, 300]]);
    touch(area, "touchmove", [[160, 300]]);
    touch(area, "touchend");
    expect(track().style.transform).toBe("translateX(-100%)");
    expect(ymd(useCalendarStore.getState().selectedDate)).toBe("2026-12-4");
    act(() => vi.advanceTimersByTime(300));
    expect(ymd(useCalendarStore.getState().selectedDate)).toBe("2027-1-4");
    expect(track().style.transform).toBe("");
    expect(current().textContent).toContain("2027-1-4");
    expect(screen.getByText("January 2027")).toBeTruthy();
  });

  it("swiping right goes to the previous period (three days in the phone week view)", () => {
    const { area } = setup("week");
    touch(area, "touchstart", [[100, 300]]);
    touch(area, "touchmove", [[112, 300]]);
    touch(area, "touchmove", [[260, 300]]);
    touch(area, "touchend");
    act(() => vi.advanceTimersByTime(300));
    expect(ymd(useCalendarStore.getState().selectedDate)).toBe("2026-12-1");
  });

  it("a quick flick pages before the threshold", () => {
    const { area } = setup("day");
    touch(area, "touchstart", [[300, 300]]);
    vi.advanceTimersByTime(16);
    touch(area, "touchmove", [[285, 300]]);
    vi.advanceTimersByTime(16);
    touch(area, "touchmove", [[250, 300]]);
    touch(area, "touchend");
    act(() => vi.advanceTimersByTime(300));
    expect(ymd(useCalendarStore.getState().selectedDate)).toBe("2026-12-5");
  });

  it("springs back before the threshold", () => {
    const { area, track } = setup("week");
    touch(area, "touchstart", [[300, 300]]);
    touch(area, "touchmove", [[290, 300]]);
    touch(area, "touchmove", [[240, 300]]);
    touch(area, "touchend");
    expect(track().style.transform).toBe("");
    expect(track().style.transition).toContain("transform");
    act(() => vi.advanceTimersByTime(300));
    expect(ymd(useCalendarStore.getState().selectedDate)).toBe("2026-12-4");
  });

  it("leaves vertical scrolling, edge touches and two fingers alone", () => {
    const { area, track } = setup("week");
    touch(area, "touchstart", [[200, 300]]);
    touch(area, "touchmove", [[198, 340]]);
    touch(area, "touchmove", [[60, 360]]);
    touch(area, "touchend");
    expect(track().style.transform).toBe("");

    touch(area, "touchstart", [[6, 300]]);
    touch(area, "touchmove", [[200, 300]]);
    touch(area, "touchend");
    expect(track().style.transform).toBe("");

    touch(area, "touchstart", [[200, 300], [250, 300]]);
    touch(area, "touchmove", [[50, 300], [100, 300]]);
    touch(area, "touchend");
    act(() => vi.advanceTimersByTime(300));
    expect(track().style.transform).toBe("");
    expect(ymd(useCalendarStore.getState().selectedDate)).toBe("2026-12-4");
  });

  it("swallows the tap that ends a swipe", () => {
    const { area, current } = setup("week");
    const onClick = vi.fn();
    current().addEventListener("click", onClick);
    touch(area, "touchstart", [[300, 300]]);
    touch(area, "touchmove", [[290, 300]]);
    touch(area, "touchmove", [[250, 300]]);
    touch(area, "touchend");
    fireEvent.click(current());
    expect(onClick).not.toHaveBeenCalled();
  });

  it("the next button slides the neighbour in the same way", () => {
    const { track } = setup("month");
    fireEvent.click(screen.getByRole("button", { name: "Next" }));
    expect(track().style.transform).toBe("translateX(-100%)");
    act(() => vi.advanceTimersByTime(300));
    expect(ymd(useCalendarStore.getState().selectedDate)).toBe("2027-1-4");
    expect(track().style.transform).toBe("");
  });

  it("a second tap during the slide finishes it and slides on", () => {
    setup("day");
    const prev = screen.getByRole("button", { name: "Previous" });
    fireEvent.click(prev);
    fireEvent.click(prev);
    act(() => vi.advanceTimersByTime(300));
    expect(ymd(useCalendarStore.getState().selectedDate)).toBe("2026-12-2");
  });

  it("Today slides to today from a period further away", () => {
    const { track } = setup("month", new Date(2027, 4, 10));
    fireEvent.click(screen.getByText("Today"));
    expect(track().querySelector('[data-calendar-pane="prev"]')!.textContent).toContain("2026-12-4");
    expect(track().style.transform).toBe("translateX(100%)");
    act(() => vi.advanceTimersByTime(300));
    expect(ymd(useCalendarStore.getState().selectedDate)).toBe("2026-12-4");
  });

  it.each([
    ["the animation setting is off", () => { env.mode = "off"; }],
    ["the system asks for reduced motion", () => { env.reduced = true; }],
  ])("switches without sliding when %s", (_label, arrange) => {
    arrange();
    const { area, track } = setup("week");
    touch(area, "touchstart", [[300, 300]]);
    touch(area, "touchmove", [[290, 300]]);
    touch(area, "touchmove", [[150, 300]]);
    touch(area, "touchend");
    expect(ymd(useCalendarStore.getState().selectedDate)).toBe("2026-12-7");
    expect(track().style.transform).toBe("");
    fireEvent.click(screen.getByRole("button", { name: "Next" }));
    expect(ymd(useCalendarStore.getState().selectedDate)).toBe("2026-12-10");
  });

  it("desktop keeps a single page without the swipe track", () => {
    env.mobile = false;
    useCalendarStore.setState({ viewMode: "week", selectedDate: new Date(2026, 11, 4) });
    render(<CalendarPanel />);
    expect(screen.queryByTestId("calendar-swipe-track")).toBeNull();
    expect(screen.getAllByTestId(/^view-/)).toHaveLength(1);
  });
});

describe("CalendarPanel held invitations", () => {
  it("sends the invitations a phone left waiting once, when the calendar opens", () => {
    held.send.mockClear();
    setup("month");
    expect(held.send).toHaveBeenCalledTimes(1);
  });
});
