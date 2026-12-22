import { QueryClient } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@/lib/ws-context", () => ({
  useWsStatus: () => ({ status: "connected", failCount: 0 }),
}));

import { selectAfterRemoval } from "../useMessages";
import { shownListKey } from "@/lib/messageLists";
import { useUiStore } from "@/stores/useUiStore";

// Settings → Reading, "After Delete or Junk": which message the reader shows
// once the open one leaves the list.

function setup() {
  const queryClient = new QueryClient();
  useUiStore.setState({ activeFolder: "INBOX", activeTagId: null, activeYear: null, listFilters: [] });
  const messages = [1, 2, 3].map((uid) => ({ uid, folder_name: "INBOX" }));
  queryClient.setQueryData(shownListKey("INBOX"), { pages: [{ messages }], pageParams: [0] });
  useUiStore.getState().selectMessage(2);
  expect(useUiStore.getState().openedBy).toBe("open");
  return queryClient;
}

describe("after Delete or Junk", () => {
  beforeEach(() => useUiStore.getState().setAfterDelete("next"));

  it("opens the next message by default, for every removal", () => {
    for (const removal of ["delete", "junk", undefined] as const) {
      const queryClient = setup();
      selectAfterRemoval(queryClient, "INBOX", 2, removal);
      expect(useUiStore.getState().selectedMessageUid).toBe(3);
      // Reached, not picked: with "On open" it waits a moment before it is marked read.
      expect(useUiStore.getState().openedBy).toBe("step");
    }
  });

  it("opens the previous one at the end of the list", () => {
    const queryClient = setup();
    useUiStore.getState().selectMessage(3);
    selectAfterRemoval(queryClient, "INBOX", 3, "delete");
    expect(useUiStore.getState().selectedMessageUid).toBe(2);
  });

  it("returns to the list after Delete and Junk when chosen", () => {
    useUiStore.getState().setAfterDelete("list");
    for (const removal of ["delete", "junk"] as const) {
      const queryClient = setup();
      selectAfterRemoval(queryClient, "INBOX", 2, removal);
      expect(useUiStore.getState().selectedMessageUid).toBeNull();
      // On a phone that is the list again.
      expect(useUiStore.getState().mobilePanelView).toBe("list");
    }
  });

  it("other moves (archive, move to a folder) still open the next message", () => {
    useUiStore.getState().setAfterDelete("list");
    const queryClient = setup();
    selectAfterRemoval(queryClient, "INBOX", 2);
    expect(useUiStore.getState().selectedMessageUid).toBe(3);
  });

  it("leaves another open message alone", () => {
    useUiStore.getState().setAfterDelete("list");
    const queryClient = setup();
    selectAfterRemoval(queryClient, "INBOX", 1, "delete");
    expect(useUiStore.getState().selectedMessageUid).toBe(2);
  });
});
