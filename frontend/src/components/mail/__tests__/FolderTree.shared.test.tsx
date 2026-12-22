import { render, screen, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createElement } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import type { Folder, FolderId } from "@/types/folder";
import type { SharedFolder } from "@/types/generated/SharedFolder";
import { useUiStore } from "@/stores/useUiStore";
import { useAuthStore } from "@/stores/useAuthStore";

vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  apiGet: () => new Promise(() => {}),
}));

const folder = (name: string, shared?: SharedFolder): Folder => ({
  id: `id-${name}` as FolderId,
  name,
  delimiter: "/",
  attributes: [],
  is_subscribed: true,
  total_count: 0,
  unread_count: 0,
  recent_messages: [],
  ...(shared ? { shared } : {}),
});
const team = (kind?: string): SharedFolder => ({ mailbox_id: 3, mailbox_name: "Team", rights: "send", ...(kind ? { kind } : {}) });
const family = (kind?: string): SharedFolder => ({ mailbox_id: 4, mailbox_name: "Family", rights: "read", ...(kind ? { kind } : {}) });
const FOLDERS = {
  folders: [
    folder("INBOX"),
    folder("Projects"),
    folder("shared/team@example.com", team("inbox")),
    folder("shared/team@example.com/Customers", team()),
    folder("shared/family@example.com", family("inbox")),
    folder("shared/family@example.com/Trips", family()),
  ],
};

vi.mock("@/hooks/useFolders", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/hooks/useFolders")>()),
  useFolders: () => ({ data: FOLDERS, isLoading: false, isError: false, refetch: vi.fn() }),
}));
vi.mock("@/hooks/useQuota", () => ({ useQuota: () => ({ data: undefined }) }));
vi.mock("@/hooks/usePgp", () => ({ useServerCapability: () => false }));
vi.mock("@/hooks/useMessages", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/hooks/useMessages")>()),
  useMoveMessage: () => ({ mutate: vi.fn() }),
}));
vi.mock("@/components/accounts/AccountSwitcher", () => ({ AccountSwitcher: () => null }));
vi.mock("@/components/mail/TagSection", () => ({ TagSection: () => null }));
vi.mock("@/components/mail/SavedSearchSection", () => ({ SavedSearchSection: () => null }));
vi.mock("@/components/shared/OutboxFolderRow", () => ({ OutboxFolderRow: () => null }));

import { FolderTree } from "../FolderTree";

function renderTree() {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  queryClient.setQueryData(["folders"], FOLDERS);
  queryClient.setQueryData(["display-preferences"], {});
  render(createElement(QueryClientProvider, { client: queryClient }, createElement(FolderTree)));
}

describe("FolderTree: shared mailboxes", () => {
  beforeEach(() => {
    window.localStorage.clear();
    useUiStore.getState().setActiveFolder("INBOX");
    useUiStore.setState({ searchQuery: "", searchActive: false });
    useAuthStore.setState({
      accounts: [{ id: "a1", email: "bob@example.com", imapHost: "", smtpHost: "" }],
      activeAccountId: "a1",
    });
  });

  it("shows each shared mailbox under its name, with its Inbox and folders", () => {
    renderTree();
    const teamGroup = screen.getByRole("group", { name: /Team/ });
    expect(within(teamGroup).getByText("Inbox")).toBeTruthy();
    expect(within(teamGroup).getByText("Customers")).toBeTruthy();
    expect(within(teamGroup).queryByText("team@example.com")).toBeNull();
  });

  it("marks a mailbox the user only reads and offers no folder menus in it", () => {
    renderTree();
    const familyGroup = screen.getByRole("group", { name: /Family/ });
    const teamGroup = screen.getByRole("group", { name: /Team/ });
    expect(within(familyGroup).getByText(/read only/i)).toBeTruthy();
    expect(within(teamGroup).queryByText(/read only/i)).toBeNull();
    expect(within(familyGroup).queryAllByRole("button", { name: "Folder options" })).toHaveLength(0);
    expect(within(teamGroup).queryAllByRole("button", { name: "Folder options" }).length).toBeGreaterThan(0);
  });
});
