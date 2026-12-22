import { act, fireEvent, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { renderWithIntl } from "@/test/intl";
import type { SyncProblem } from "@/hooks/useStatus";

const h = vi.hoisted(() => ({ problems: [] as SyncProblem[], openSettings: vi.fn(), focus: vi.fn() }));
vi.mock("@/hooks/useStatus", () => ({ useSyncProblems: () => ({ data: h.problems }) }));
vi.mock("@/components/shared/TabDrawer", () => ({ openSettings: h.openSettings }));
vi.mock("@/lib/settingsTarget", () => ({ focusSettingsTarget: h.focus }));

import { SyncWarnings, visibleProblems } from "../SyncWarnings";

const problem = (p: Partial<SyncProblem>): SyncProblem => ({
  area: "calendar",
  source: "caldav",
  id: 1,
  name: "Work",
  reason: "failing",
  error: "connection refused",
  last_ok_at: 1_800_000_000,
  settings_target: "account-card-caldav-1",
  ...p,
});

beforeEach(() => {
  localStorage.clear();
  h.openSettings.mockReset();
  h.focus.mockReset();
});

describe("SyncWarnings", () => {
  it("shows only its view's problems and leads to the account", () => {
    h.problems = [problem({}), problem({ area: "contacts", id: 2 })];
    renderWithIntl(<SyncWarnings area="calendar" />);
    expect(screen.getAllByRole("alert")).toHaveLength(1);
    expect(screen.getByRole("alert").textContent).toContain("Calendars from Work have not synced since");
    fireEvent.click(screen.getByRole("button", { name: "Details" }));
    expect(h.openSettings).toHaveBeenCalledWith("accounts");
    expect(h.focus).toHaveBeenCalledWith("account-card-caldav-1");
  });

  it("asks to sign in again, without a way to dismiss it", () => {
    h.problems = [problem({ area: "tasks", source: "google", reason: "sign_in", name: "anna@example.com" })];
    renderWithIntl(<SyncWarnings area="tasks" />);
    expect(screen.getByTestId("sync-warning-sign_in").textContent).toContain("Task sync with anna@example.com has stopped");
    expect(screen.queryByTestId("sync-warning-dismiss")).toBeNull();
  });

  it("names a subscription that was never fetched", () => {
    h.problems = [problem({ source: "ics", name: "Holidays", last_ok_at: null })];
    renderWithIntl(<SyncWarnings area="calendar" />);
    expect(screen.getByRole("alert").textContent).toContain("The subscribed calendar Holidays could not be fetched.");
  });

  it("stays dismissed until the sync has worked and failed again", () => {
    h.problems = [problem({})];
    renderWithIntl(<SyncWarnings area="calendar" />);
    act(() => fireEvent.click(screen.getByTestId("sync-warning-dismiss")));
    expect(screen.queryByRole("alert")).toBeNull();
    const dismissed = JSON.parse(localStorage.getItem("rave:sync-warnings:dismissed:") ?? "{}");
    expect(visibleProblems([problem({})], "calendar", dismissed)).toHaveLength(0);
    expect(visibleProblems([problem({ last_ok_at: 1_800_100_000 })], "calendar", dismissed)).toHaveLength(1);
  });
});
