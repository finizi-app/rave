import { renderHook, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createElement, type ReactNode } from "react";

const { mockApiGet } = vi.hoisted(() => ({ mockApiGet: vi.fn() }));

vi.mock("@/lib/api", () => ({ apiGet: mockApiGet }));
vi.mock("@/lib/ws-context", () => ({
  useWsStatus: () => ({ status: "connected", failCount: 0 }),
}));

import { useMessages } from "../useMessages";
import { useFolders } from "../useFolders";
import { applyConversationView, markReadDelayMs } from "@/lib/layoutPrefs";
import { useUiStore } from "@/stores/useUiStore";

const FOLDERS = {
  folders: [
    {
      id: "inbox-id",
      name: "INBOX",
      delimiter: "/",
      attributes: [],
      is_subscribed: true,
      total_count: 3,
      unread_count: 1,
      recent_messages: [{ uid: 3, thread_count: 2, unread_count: 1 }],
    },
  ],
};

function setup() {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const wrapper = ({ children }: { children: ReactNode }) =>
    createElement(QueryClientProvider, { client: queryClient }, children);
  return { queryClient, wrapper };
}

const page = (uids: number[]) => ({
  messages: uids.map((uid) => ({ uid, thread_count: 1, unread_count: 0, flags: "" })),
  total_count: uids.length,
  page: 0,
  per_page: 50,
  syncing: false,
});

describe("conversation view", () => {
  beforeEach(() => {
    useUiStore.setState({ conversationView: true });
  });
  afterEach(() => {
    mockApiGet.mockReset();
    useUiStore.setState({ conversationView: true });
  });

  it("lists conversations by default", async () => {
    const { queryClient, wrapper } = setup();
    queryClient.setQueryData(["folders"], FOLDERS);
    mockApiGet.mockResolvedValue(page([3]));

    const { result } = renderHook(() => useMessages("INBOX"), { wrapper });
    await waitFor(() => expect(result.current.isSuccess).toBe(true));

    const url = mockApiGet.mock.calls.at(-1)![0] as string;
    expect(url).toContain("/folders/inbox-id/messages?page=0&per_page=50");
    expect(url).not.toContain("threads");
  });

  it("asks for every message on its own row when it is off", async () => {
    useUiStore.setState({ conversationView: false });
    const { queryClient, wrapper } = setup();
    queryClient.setQueryData(["folders"], FOLDERS);
    mockApiGet.mockResolvedValue(page([3, 2, 1]));

    const { result } = renderHook(() => useMessages("INBOX"), { wrapper });
    await waitFor(() => expect(result.current.isSuccess).toBe(true));

    expect(mockApiGet.mock.calls.at(-1)![0]).toContain("&threads=false");
    expect(result.current.data?.pages[0].messages.map((m) => m.uid)).toEqual([3, 2, 1]);
  });

  it("does not fill the lists from the (threaded) folder previews when it is off", async () => {
    useUiStore.setState({ conversationView: false });
    const { queryClient, wrapper } = setup();
    mockApiGet.mockResolvedValue(FOLDERS);

    const { result } = renderHook(() => useFolders(), { wrapper });
    await waitFor(() => expect(result.current.isSuccess).toBe(true));

    expect(queryClient.getQueryData(["messages", "INBOX"])).toBeUndefined();
  });

  it("switching drops the cached lists and loads the open one again", async () => {
    const { queryClient, wrapper } = setup();
    queryClient.setQueryData(["folders"], FOLDERS);
    mockApiGet.mockResolvedValue(page([3]));
    const { result } = renderHook(() => useMessages("INBOX"), { wrapper });
    await waitFor(() => expect(result.current.isSuccess).toBe(true));
    queryClient.setQueryData(["messages", "Archive"], { pages: [page([9])], pageParams: [0] });

    mockApiGet.mockResolvedValue(page([3, 2, 1]));
    applyConversationView(queryClient, false);

    expect(useUiStore.getState().conversationView).toBe(false);
    expect(queryClient.getQueryData(["messages", "Archive"])).toBeUndefined();
    await waitFor(() => expect(result.current.data?.pages[0].messages).toHaveLength(3));
    expect(mockApiGet.mock.calls.at(-1)![0]).toContain("&threads=false");
  });

  it("switching to the mode already shown keeps the lists", () => {
    const { queryClient } = setup();
    queryClient.setQueryData(["messages", "INBOX"], { pages: [page([3])], pageParams: [0] });
    applyConversationView(queryClient, true);
    expect(queryClient.getQueryData(["messages", "INBOX"])).toBeDefined();
  });
});

describe("markReadDelayMs", () => {
  it("'when opened' is immediate for a message opened on purpose", () => {
    expect(markReadDelayMs(0, false)).toBe(0);
    expect(markReadDelayMs(0, false, "open")).toBe(0);
    expect(markReadDelayMs(0, true, "open")).toBe(0);
  });

  it("'when opened' waits a moment for a message stepped to on a computer, not on phones", () => {
    expect(markReadDelayMs(0, false, "step")).toBe(1500);
    expect(markReadDelayMs(0, true, "step")).toBe(0);
  });

  it("waits the chosen seconds on every device, however the message was opened", () => {
    for (const how of ["open", "step"] as const) {
      expect(markReadDelayMs(2, false, how)).toBe(2000);
      expect(markReadDelayMs(10, true, how)).toBe(10_000);
    }
  });

  it("never marks read automatically for -1", () => {
    for (const how of ["open", "step"] as const) {
      expect(markReadDelayMs(-1, false, how)).toBeNull();
      expect(markReadDelayMs(-1, true, how)).toBeNull();
    }
  });
});
