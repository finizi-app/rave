import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useUiStore } from "@/stores/useUiStore";
import type { ActivityEntry } from "@/hooks/useActivityLog";
import type { ActivityFilters } from "@/lib/activityFilters";
import { ActivitySettings } from "../ActivitySettings";

const h = vi.hoisted(() => ({
  filters: [] as unknown[],
  entries: [] as unknown[],
  messageQueries: [] as string[],
  retention: vi.fn(),
}));

vi.mock("@/hooks/useActivityLog", () => ({
  useActivityLog: (f: unknown) => {
    h.filters.push(f);
    return { data: { pages: [{ entries: h.entries, next: null }] }, isLoading: false, isError: false, hasNextPage: false };
  },
  useActivitySources: () => ({ data: [{ source: "account", id: "3", name: "Work" }, { source: "account", id: "4", name: "Home" }] }),
  useActivityMessages: (_id: number, q: string, enabled: boolean) => {
    if (enabled) h.messageQueries.push(q);
    return {
      isLoading: false,
      data: [{ status: "moved", from_folder: "INBOX", to_folder: "Trash", subject: "Quarterly report", sender: "carol@example.com", date: "Mon, 1 Jan 2024", message_id: "<q@example.com>" }],
    };
  },
  useActivitySettings: () => ({ data: { retention_days: 14, max_retention_days: 365 } }),
  useUpdateActivitySettings: () => ({ mutate: h.retention, isPending: false }),
}));

const now = Math.floor(Date.now() / 1000);
const entry = (over: Partial<ActivityEntry>): ActivityEntry => ({
  id: 1,
  at: now - 60,
  last_at: now - 50,
  source: "account",
  source_id: "3",
  source_name: "Work",
  kind: "cleanup",
  trigger: "schedule",
  outcome: "ok",
  folder: null,
  summary: "",
  changes: 2,
  checks: 1,
  error_code: null,
  error: null,
  retry_at: null,
  details: { counts: { moved: 2, kept: 1 }, policy: { days: 30, trash: "Trash" } },
  messages: 2,
  ...over,
});

const list = () => within(screen.getByTestId("activity-list"));
const lastFilters = () => h.filters[h.filters.length - 1] as ActivityFilters;

function renderIt() {
  return render(
    <QueryClientProvider client={new QueryClient()}>
      <ActivitySettings />
    </QueryClientProvider>,
  );
}

describe("ActivitySettings", () => {
  beforeEach(() => {
    h.filters = [];
    h.messageQueries = [];
    h.retention.mockReset();
    h.entries = [entry({})];
    useUiStore.setState({ viewMode: "settings", settingsTab: "activity", settingsQuery: "" });
  });

  it("opens filtered to the account a link named", () => {
    useUiStore.setState({ settingsQuery: "source=account:3" });
    renderIt();
    expect(lastFilters().source).toBe("account:3");
    expect((screen.getByTestId("activity-source") as HTMLSelectElement).value).toBe("account:3");
    // Filtered to one account: its name is not repeated on each row.
    expect(screen.queryByText("Work", { selector: "span" })).toBeNull();
  });

  it("keeps the filters in the tab's URL state", () => {
    renderIt();
    fireEvent.change(screen.getByTestId("activity-source"), { target: { value: "account:4" } });
    expect(useUiStore.getState().settingsQuery).toBe("source=account:4");
    fireEvent.change(screen.getByTestId("activity-kind"), { target: { value: "mirror" } });
    expect(useUiStore.getState().settingsQuery).toBe("source=account:4&kind=mirror");
    fireEvent.change(screen.getByTestId("activity-outcome"), { target: { value: "failed" } });
    fireEvent.click(screen.getByRole("button", { name: "Changes at source" }));
    expect(useUiStore.getState().settingsQuery).toBe("source=account:4&kind=mirror&outcome=failed&changes=1");
    expect(lastFilters()).toMatchObject({ source: "account:4", kinds: ["mirror"], outcomes: ["failed"], changes: true, quiet: false });
    fireEvent.click(screen.getByRole("button", { name: "Show quiet checks" }));
    expect(lastFilters().quiet).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: /Clear filters/ }));
    expect(useUiStore.getState().settingsQuery).toBe("");
  });

  it("searches messages by subject or sender after a pause", async () => {
    renderIt();
    fireEvent.change(screen.getByTestId("activity-search"), { target: { value: "quarterly" } });
    await waitFor(() => expect(useUiStore.getState().settingsQuery).toBe("q=quarterly"));
    expect(lastFilters().q).toBe("quarterly");
  });

  it("shows what a job did, with the policy then, and its messages when expanded", () => {
    renderIt();
    expect(list().getByText("Cleanup at source")).toBeDefined();
    expect(list().getByText("scheduled")).toBeDefined();
    expect(screen.getByText("2 messages moved to Trash · older than 30 days · 1 kept")).toBeDefined();
    expect(screen.queryByTestId("activity-messages")).toBeNull();
    fireEvent.click(list().getByText("Cleanup at source"));
    expect(screen.getByText("Quarterly report")).toBeDefined();
    expect(screen.getByText("INBOX → Trash")).toBeDefined();
    expect(screen.getByText(/days: 30/)).toBeDefined();
  });

  it("shows failures with their error and retry time, and quiet summaries", () => {
    h.entries = [
      entry({ id: 2, kind: "mirror", trigger: "auto", outcome: "failed", changes: 0, messages: 1, error_code: "FETCH_NO_TRASH", retry_at: now + 300, checks: 3, details: { policy: { level: "deleted" } } }),
      entry({ id: 3, kind: "quiet", trigger: "auto", folder: "INBOX", checks: 12, changes: 0, messages: 0, details: {} }),
    ];
    renderIt();
    expect(list().getByText("Failed")).toBeDefined();
    expect(screen.getByText(/Tries again at/)).toBeDefined();
    expect(screen.getByText(/3 attempts/)).toBeDefined();
    expect(screen.getByText(/^12 checks, nothing new/)).toBeDefined();
  });

  it("shows a retry that picked up a dropped connection as neutral, with the dropped connection in its details", () => {
    h.entries = [
      entry({
        id: 4,
        kind: "fetch",
        trigger: "retry",
        outcome: "recovered",
        folder: "INBOX",
        changes: 0,
        messages: 0,
        summary: "Reconnected after the connection dropped",
        details: { counts: { fetched: 0 }, dropped: { at: now - 65, error_code: "SERVER_UNREACHABLE", error: "Could not reach the mail server" } },
      }),
    ];
    renderIt();
    const badge = list().getByText("Reconnected");
    expect(badge.className).toContain("bg-muted");
    expect(badge.className).not.toContain("destructive");
    expect(list().queryByText("Failed")).toBeNull();
    expect(list().getByText("Nothing new")).toBeDefined();
    expect(screen.queryByText(/Tries again at/)).toBeNull();
    expect(list().getByText("Fetch").closest("li")!.querySelector(".text-destructive")).toBeNull();
    fireEvent.click(list().getByText("Fetch"));
    expect(screen.getByTestId("activity-dropped").textContent).toMatch(/^The connection dropped at .+: /);
  });

  it("can filter for reconnections apart from failures", () => {
    renderIt();
    const options = Array.from((screen.getByTestId("activity-outcome") as HTMLSelectElement).options).map((o) => o.value);
    expect(options).toEqual(expect.arrayContaining(["recovered", "failed"]));
    fireEvent.change(screen.getByTestId("activity-outcome"), { target: { value: "recovered" } });
    expect(useUiStore.getState().settingsQuery).toBe("outcome=recovered");
    expect(lastFilters().outcomes).toEqual(["recovered"]);
  });

  it("says when nothing matches", () => {
    h.entries = [];
    useUiStore.setState({ settingsQuery: "kind=spam" });
    renderIt();
    expect(screen.getByTestId("activity-empty").textContent).toBe("Nothing matches these filters.");
  });

  it("changes how long activity is kept", () => {
    renderIt();
    fireEvent.change(screen.getByTestId("activity-retention"), { target: { value: "30" } });
    expect(h.retention).toHaveBeenCalledWith(30, expect.anything());
  });
});
