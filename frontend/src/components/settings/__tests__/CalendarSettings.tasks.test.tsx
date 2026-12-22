import { fireEvent, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { renderWithIntl } from "@/test/intl";
import type { TaskList } from "@/types/task";
import { CalendarSettings } from "../CalendarSettings";

const api = vi.hoisted(() => ({ get: vi.fn(), put: vi.fn() }));
vi.mock("@/lib/api", () => ({ apiGet: api.get, apiPut: api.put, apiPost: vi.fn(), apiPatch: vi.fn(), apiDelete: vi.fn() }));

const features = { priority: true, due_time: true, reminders: true };
const list = (id: number, name: string, account: string | null): TaskList => ({
  id,
  name,
  color: "blue",
  kind: account ? "caldav" : "local",
  account_id: account ? 3 : null,
  account,
  can_write: true,
  open: 0,
  detached: false,
  features,
  view: "list",
});

function setup(hidden: number[]) {
  api.get.mockImplementation(async (path: string) => {
    if (path === "/tasks/lists") return { lists: [list(1, "Tasks", null), list(2, "Follow-ups", "Home server")] };
    if (path === "/settings/display") return { theme: "system", calendar_hidden_task_lists: hidden };
    if (path === "/calendar/settings") return { week_starts_on: 1, show_week_numbers: true };
    if (path === "/health") return { status: "ok", capabilities: [] };
    throw new Error(`unexpected ${path}`);
  });
  api.put.mockImplementation(async (_path: string, body: { calendar_task_list: { id: number; shown: boolean } }) => ({
    theme: "system",
    calendar_hidden_task_lists: body.calendar_task_list.shown ? [] : [body.calendar_task_list.id],
  }));
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  renderWithIntl(
    <QueryClientProvider client={client}>
      <CalendarSettings />
    </QueryClientProvider>,
  );
}

describe("Settings → Calendars: tasks in the calendar", () => {
  beforeEach(() => vi.clearAllMocks());

  it("lists the task lists with a switch each, on unless hidden", async () => {
    setup([2]);
    expect(await screen.findByText("Tasks in the calendar")).toBeDefined();
    const own = await screen.findByRole("switch", { name: "Show Tasks in the calendar" });
    const follow = screen.getByRole("switch", { name: "Show Follow-ups in the calendar" });
    await waitFor(() => expect(follow.getAttribute("aria-checked")).toBe("false"));
    expect(own.getAttribute("aria-checked")).toBe("true");
    expect(screen.getByText("Home server")).toBeDefined();
  });

  it("hides a list at once and saves it with the display preferences", async () => {
    setup([]);
    const own = await screen.findByRole("switch", { name: "Show Tasks in the calendar" });
    await waitFor(() => expect(api.get).toHaveBeenCalledWith("/settings/display"));
    fireEvent.click(own);
    await waitFor(() => expect(own.getAttribute("aria-checked")).toBe("false"));
    expect(api.put).toHaveBeenCalledWith("/settings/display", { calendar_task_list: { id: 1, shown: false } });
  });
});
