import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { renderWithIntl } from "@/test/intl";
import type { CalendarMember, CalendarShareLogEntry, OwnCalendar, SharedCalendar } from "@/types/calendar";
import { CalendarQuickList } from "../CalendarQuickList";
import { CalendarShareHost, logDetail, useCalendarShareEditor } from "../CalendarShareDialog";

const api = vi.hoisted(() => ({ get: vi.fn(), put: vi.fn(), post: vi.fn(), del: vi.fn() }));
vi.mock("@/lib/api", () => ({ apiGet: api.get, apiPut: api.put, apiPost: api.post, apiPatch: vi.fn(), apiDelete: api.del }));

const SHARE = "0123456789abcdef0123456789abcdef";

const mine = (id: number, name: string, isDefault = false, members = 0): OwnCalendar => ({
  id,
  uid: `u${id}`,
  name,
  color: isDefault ? "blue" : "green",
  default: isDefault,
  position: id,
  events: 0,
  members,
});

const shared = (over: Partial<SharedCalendar> = {}): SharedCalendar => ({
  share: SHARE,
  owner_login: "bob@example.com",
  owner_name: "Bob",
  name: "Family",
  color: "purple",
  member_color: null,
  role: "read",
  reminder: null,
  available: true,
  ...over,
});

function setup({
  own = [mine(1, "", true)],
  sharedWithMe = [] as SharedCalendar[],
  members = [] as CalendarMember[],
  log = [] as CalendarShareLogEntry[],
} = {}) {
  api.get.mockImplementation(async (path: string) => {
    if (path === "/health") return { status: "ok", capabilities: [] };
    if (path === "/settings/display") return { theme: "system", calendar_hidden_task_lists: [], calendar_quick_hidden: [] };
    if (path === "/calendar/google") return { configured: false, accounts: [] };
    if (path === "/calendar/caldav") return { available: false, accounts: [] };
    if (path === "/calendar/microsoft") return { available: false, accounts: [] };
    if (path === "/calendar/subscriptions") return { available: false, subscriptions: [] };
    if (path === "/tasks/lists") return { lists: [] };
    if (path === "/calendar/calendars") return { own, shared_with_me: sharedWithMe };
    if (/^\/calendar\/calendars\/\d+\/members$/.test(path)) return { members };
    if (/^\/calendar\/calendars\/\d+\/log$/.test(path)) return { log };
    throw new Error(`unexpected ${path}`);
  });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  renderWithIntl(
    <QueryClientProvider client={client}>
      <CalendarQuickList />
      <CalendarShareHost />
    </QueryClientProvider>,
  );
}

const openMenu = (name: string) => fireEvent.pointerDown(screen.getByRole("button", { name: `More for ${name}` }), { button: 0, ctrlKey: false });

describe("Shared with me in the quick list", () => {
  beforeEach(() => vi.clearAllMocks());

  it("lists calendars others share under their owner, in the member's colour", async () => {
    setup({ sharedWithMe: [shared(), shared({ share: "f".repeat(32), name: "", owner_name: "", owner_login: "carol@example.com" })] });
    const group = await screen.findByRole("region", { name: "Shared with me" });
    expect(within(group).getByRole("checkbox", { name: /Family/ })).toBeDefined();
    const owners = within(group).getAllByTestId("shared-calendar-owner").map((e) => e.textContent);
    expect(owners).toEqual(["Bob", "carol@example.com"]);
    // An unnamed (default) calendar of the owner's is named by the list.
    expect(within(group).getByRole("checkbox", { name: /^Calendar/ })).toBeDefined();
  });

  it("marks a calendar whose owner is disabled as unavailable", async () => {
    setup({ sharedWithMe: [shared({ available: false })] });
    expect((await screen.findByTestId("shared-calendar-owner")).textContent).toBe("Unavailable (Bob)");
  });

  it("leaves a shared calendar only after asking", async () => {
    setup({ sharedWithMe: [shared()] });
    api.del.mockResolvedValue({ status: "left" });
    await screen.findByRole("checkbox", { name: /Family/ });
    openMenu("Family");
    expect(await screen.findByRole("menuitem", { name: "My colour" })).toBeDefined();
    expect(screen.getByRole("menuitem", { name: "Reminders" })).toBeDefined();
    // Not the owner's to rename, share or delete.
    expect(screen.queryByRole("menuitem", { name: "Share…" })).toBeNull();
    expect(screen.queryByRole("menuitem", { name: "Rename or recolour…" })).toBeNull();
    fireEvent.click(screen.getByRole("menuitem", { name: "Leave…" }));
    expect(await screen.findByText(/Bob can share it with you again/)).toBeDefined();
    expect(api.del).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Leave" }));
    await waitFor(() => expect(api.del).toHaveBeenCalledWith(`/calendar/shared/${SHARE}`));
  });

  it("shows a free/busy calendar as the owner's availability, hatched, with Leave only", async () => {
    setup({ sharedWithMe: [shared({ role: "freebusy", name: "", color: "blue" })] });
    const group = await screen.findByRole("region", { name: "Shared with me" });
    expect(within(group).getByRole("checkbox", { name: /^Availability/ })).toBeDefined();
    expect(within(group).getByTestId("busy-calendar-dot").className).toMatch(/calendar-busy-hatch/);
    openMenu("Availability");
    expect(await screen.findByRole("menuitem", { name: "Leave…" })).toBeDefined();
    expect(screen.queryByRole("menuitem", { name: "My colour" })).toBeNull();
    expect(screen.queryByRole("menuitem", { name: "Reminders" })).toBeNull();
  });

  it("has no Shared with me group when nothing is shared", async () => {
    setup();
    await screen.findByRole("checkbox", { name: "Rave" });
    expect(screen.queryByRole("region", { name: "Shared with me" })).toBeNull();
  });
});

describe("the share dialog", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useCalendarShareEditor.getState().close();
  });

  const member = (login: string, role: "freebusy" | "read" | "write", share: string): CalendarMember => ({ share, login, role, created_at: 1, last_access_at: null });

  it("adds a member by typed login with a role and tells that members see every event", async () => {
    setup({ own: [mine(1, "", true), mine(7, "Club", false, 1)], members: [member("carol@example.com", "read", "c".repeat(32))] });
    api.post.mockResolvedValue(member("bob@example.com", "write", SHARE));
    await screen.findByRole("checkbox", { name: "Club" });
    expect(screen.getByRole("img", { name: "Shared with 1 person" })).toBeDefined();
    openMenu("Club");
    fireEvent.click(await screen.findByRole("menuitem", { name: "Share…" }));
    const dialog = await screen.findByTestId("calendar-share-dialog");
    expect(within(dialog).getByTestId("share-notice").textContent).toMatch(/see every event/);
    // No user directory: the login is typed.
    expect(within(dialog).queryByRole("listbox")).toBeNull();
    await within(dialog).findByText("carol@example.com");
    fireEvent.change(within(dialog).getByLabelText("Login"), { target: { value: " bob@example.com " } });
    fireEvent.change(within(dialog).getByRole("combobox", { name: "Role" }), { target: { value: "write" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Add" }));
    await waitFor(() => expect(api.post).toHaveBeenCalledWith("/calendar/calendars/7/members", { login: "bob@example.com", role: "write" }));
  });

  it("offers Free/busy only as a third role and explains what it shows", async () => {
    setup({ own: [mine(1, "", true), mine(7, "Club", false, 1)], members: [member("carol@example.com", "freebusy", "c".repeat(32))] });
    api.post.mockResolvedValue(member("bob@example.com", "freebusy", SHARE));
    await screen.findByRole("checkbox", { name: "Club" });
    openMenu("Club");
    fireEvent.click(await screen.findByRole("menuitem", { name: "Share…" }));
    const dialog = await screen.findByTestId("calendar-share-dialog");
    const pick = within(dialog).getByRole("combobox", { name: "Role" });
    expect(Array.from(pick.querySelectorAll("option")).map((o) => o.textContent)).toEqual(["Free/busy only", "Read", "Read and edit"]);
    // A member who has it shows it.
    const carols = await within(dialog).findByRole("combobox", { name: "Role of carol@example.com" });
    expect((carols as HTMLSelectElement).value).toBe("freebusy");
    fireEvent.change(pick, { target: { value: "freebusy" } });
    expect(within(dialog).getByTestId("share-notice").textContent).toMatch(/never titles, places, notes or guests/);
    fireEvent.change(within(dialog).getByLabelText("Login"), { target: { value: "bob@example.com" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Add" }));
    await waitFor(() => expect(api.post).toHaveBeenCalledWith("/calendar/calendars/7/members", { login: "bob@example.com", role: "freebusy" }));
  });

  it("changes a member's role and removes a member at once", async () => {
    const carol = "c".repeat(32);
    setup({ own: [mine(1, "", true), mine(7, "Club", false, 1)], members: [member("carol@example.com", "write", carol)] });
    api.put.mockResolvedValue(member("carol@example.com", "read", carol));
    api.del.mockResolvedValue({ status: "removed" });
    await screen.findByRole("checkbox", { name: "Club" });
    openMenu("Club");
    fireEvent.click(await screen.findByRole("menuitem", { name: "Share…" }));
    const dialog = await screen.findByTestId("calendar-share-dialog");
    const role = await within(dialog).findByRole("combobox", { name: "Role of carol@example.com" });
    fireEvent.change(role, { target: { value: "read" } });
    await waitFor(() => expect(api.put).toHaveBeenCalledWith(`/calendar/calendars/7/members/${carol}`, { role: "read" }));
    fireEvent.click(within(dialog).getByRole("button", { name: "Remove carol@example.com" }));
    await waitFor(() => expect(api.del).toHaveBeenCalledWith(`/calendar/calendars/7/members/${carol}`));
  });

  it("shows who was added, changed, removed or left in the log tab", async () => {
    setup({
      own: [mine(1, "Home", true)],
      log: [
        { at: 1_800_000_200, actor: "bob@example.com", event: "left", detail: null },
        { at: 1_800_000_100, actor: "alice@example.com", event: "role_changed", detail: "member=bob@example.com from=read to=write" },
        { at: 1_800_000_000, actor: "alice@example.com", event: "added", detail: "member=bob@example.com role=read" },
      ],
    });
    await screen.findByRole("checkbox", { name: "Home" });
    openMenu("Home");
    fireEvent.click(await screen.findByRole("menuitem", { name: "Share…" }));
    const dialog = await screen.findByTestId("calendar-share-dialog");
    fireEvent.click(within(dialog).getByRole("tab", { name: "Log" }));
    const log = await within(dialog).findByTestId("share-log");
    const lines = within(log).getAllByRole("listitem").map((li) => li.querySelector("span")?.textContent);
    expect(lines).toEqual([
      "bob@example.com left",
      "alice@example.com changed bob@example.com to Read and edit",
      "alice@example.com added bob@example.com (Read)",
    ]);
  });

  it("reads a log entry's detail", () => {
    expect(logDetail("member=bob@example.com from=read to=write")).toEqual({ member: "bob@example.com", from: "read", to: "write" });
    expect(logDetail(null)).toEqual({});
  });
});
