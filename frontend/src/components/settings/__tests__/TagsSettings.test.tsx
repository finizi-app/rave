import { fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { TagsSettings } from "../TagsSettings";
import { useArchiveTagsStore } from "@/stores/useArchiveTagsStore";
import { renderWithIntl } from "@/test/intl";
import { answerConfirm } from "@/test/confirm";

const { update, sidebar, merge, restore, cancel, jobs, demo } = vi.hoisted(() => ({
  demo: { current: false },
  update: vi.fn(),
  sidebar: vi.fn(),
  merge: vi.fn(),
  restore: vi.fn(),
  cancel: vi.fn(),
  jobs: { current: [] as unknown[] },
}));

const tag = (id: string, name: string, message_count: number, show_in_sidebar = true) => ({
  id,
  name,
  color: "#3b82f6",
  keyword: name.toLowerCase().replace(/\//g, "_"),
  message_count,
  show_in_sidebar,
  created_at: "",
  updated_at: "",
});

const TAGS = [tag("t1", "Car", 3), tag("t2", "Car/Service", 5), tag("t3", "Work", 9, false), tag("t4", "Receipts", 1)];

vi.mock("@/hooks/useTags", () => ({
  useTags: () => ({ data: { tags: TAGS }, isLoading: false }),
  useUpdateTag: () => ({ mutate: update, isPending: false }),
  useDeleteTag: () => ({ mutate: vi.fn(), isPending: false }),
  useSetTagsInSidebar: () => ({ mutate: sidebar, isPending: false }),
}));

vi.mock("@/hooks/useTagJobs", () => ({
  useTagJobs: () => ({ data: { jobs: jobs.current } }),
  useCancelTagJob: () => ({ mutate: cancel, isPending: false }),
  useResumeTagJob: () => ({ mutate: vi.fn(), isPending: false }),
  useDismissTagJob: () => ({ mutate: vi.fn(), isPending: false }),
  useMergeTag: () => ({ mutate: merge, isPending: false }),
  useRestoreTag: () => ({ mutate: restore, isPending: false }),
  useArchivePreview: () => ({ data: undefined, isLoading: false, error: null }),
  useStartArchive: () => ({ mutate: vi.fn(), isPending: false }),
}));

vi.mock("@/hooks/useFolders", () => ({
  useFolders: () => ({
    data: {
      folders: [
        { name: "INBOX", attributes: [] },
        { name: "Archive", attributes: ["\\Archive"] },
        { name: "Sent Items", attributes: ["\\Sent"] },
        { name: "Projects", attributes: [] },
        { name: "Projects/Car", attributes: [] },
      ],
    },
  }),
}));

vi.mock("@/hooks/usePgp", () => ({
  useServerCapability: (cap: string) => cap === "demo" && demo.current,
}));

vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn(), info: vi.fn() } }));

const names = () => screen.getAllByTestId("tag-row").map((r) => r.textContent ?? "");

describe("Settings → Tags", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    jobs.current = [];
    demo.current = false;
    useArchiveTagsStore.getState().close();
  });

  it("lists the tags as a tree with counts, by name or by messages", () => {
    render(<TagsSettings />);
    expect(names().map((n) => n.replace(/\s+/g, " ").trim())).toEqual(["Car3", "Service5", "Receipts1", "Work9"]);
    fireEvent.click(screen.getByRole("button", { name: /Messages/ }));
    // Car's branch has 8 messages, Work 9.
    expect(names().map((n) => n.match(/^[A-Za-z]+/)?.[0])).toEqual(["Work", "Car", "Service", "Receipts"]);
  });

  it("collapses a branch", () => {
    render(<TagsSettings />);
    fireEvent.click(screen.getByRole("button", { name: "Collapse Car" }));
    expect(names().some((n) => n.startsWith("Service"))).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Expand Car" }));
    expect(names().some((n) => n.startsWith("Service"))).toBe(true);
  });

  it("switches a tag in or out of the sidebar", () => {
    render(<TagsSettings />);
    const work = screen.getByRole("switch", { name: "Show Work in the sidebar" });
    expect(work.getAttribute("aria-checked")).toBe("false");
    fireEvent.click(work);
    expect(sidebar).toHaveBeenCalledWith({ ids: ["t3"], show: true });
  });

  it("renaming a parent asks whether its branch goes along: both answers rename, Cancel does not", async () => {
    render(<TagsSettings />);
    const row = screen.getAllByTestId("tag-row")[0];
    fireEvent.click(within(row).getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Rename" }));
    fireEvent.change(screen.getByLabelText("New name"), { target: { value: "Auto" } });
    const save = screen.getByRole("button", { name: "Save" });

    fireEvent.click(save);
    expect(await answerConfirm("Cancel")).toContain("Also rename the tag below “Car”");
    expect(update).not.toHaveBeenCalled();
    // The form stays open to change the name.
    expect(screen.getByLabelText("New name")).toBeTruthy();

    fireEvent.click(save);
    await answerConfirm("Only this tag");
    expect(update).toHaveBeenLastCalledWith({ id: "t1", name: "Auto", color: "#3b82f6", branch: false }, expect.anything());

    fireEvent.click(save);
    await answerConfirm("Rename it too");
    expect(update).toHaveBeenLastCalledWith({ id: "t1", name: "Auto", color: "#3b82f6", branch: true }, expect.anything());
  });

  it("merges a tag into another", async () => {
    render(<TagsSettings />);
    const row = screen.getAllByTestId("tag-row").find((r) => r.textContent?.startsWith("Receipts"))!;
    fireEvent.click(within(row).getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Merge into…" }));
    fireEvent.change(screen.getByLabelText("Merge “Receipts” into"), { target: { value: "t3" } });
    fireEvent.click(screen.getByRole("button", { name: "Merge" }));
    expect(await answerConfirm("Merge")).toMatch(/^Give the \d+ messages tagged “Receipts” the tag/);
    expect(merge).toHaveBeenCalledWith({ id: "t4", into: "t3" }, expect.anything());
  });

  it("offers only folders that can be archived as tags, and opens the dialog", () => {
    render(<TagsSettings />);
    const select = screen.getByLabelText("Folder") as HTMLSelectElement;
    expect([...select.options].map((o) => o.value)).toEqual(["Projects", "Projects/Car"]);
    fireEvent.click(screen.getByRole("button", { name: "Archive as tags…" }));
    expect(useArchiveTagsStore.getState().folder).toBe("Projects");
  });

  it("shows a running job with its progress and can cancel it", () => {
    jobs.current = [
      {
        id: "j1", kind: "archive_folder", state: "running", title: "Projects", total: 200, done: 50, failed: 2,
        current: "Projects/Car", error: null, failures: [{ folder: "Projects", uid: 7, error: "NO keyword refused" }],
        cancel_requested: false, created_at: "", finished_at: null,
      },
    ];
    render(<TagsSettings />);
    const job = screen.getByTestId("tag-job");
    expect(job.textContent).toContain("Archiving “Projects” as tags");
    expect(job.textContent).toContain("50 of 200 messages");
    expect(job.textContent).toContain("2 left in place");
    fireEvent.click(within(job).getByRole("button", { name: "Show what was left in place" }));
    expect(job.textContent).toContain("Projects #7: NO keyword refused");
    fireEvent.click(within(job).getByRole("button", { name: "Cancel" }));
    expect(cancel).toHaveBeenCalledWith("j1");
  });

  it("shows the jobs the public demo refuses disabled, with why", () => {
    demo.current = true;
    jobs.current = [
      {
        id: "j1", kind: "merge", state: "failed", title: "Car", total: 10, done: 4, failed: 0,
        current: null, error: "Connection lost", failures: [], cancel_requested: false, created_at: "", finished_at: null,
      },
    ];
    render(<TagsSettings />);
    const row = screen.getAllByTestId("tag-row").find((r) => r.textContent?.startsWith("Receipts"))!;
    fireEvent.click(within(row).getByRole("button", { name: "More actions" }));
    const merge = screen.getAllByRole("menuitem").find((m) => m.textContent?.startsWith("Merge into…"))!;
    expect(merge.getAttribute("aria-disabled")).toBe("true");
    expect(document.getElementById(merge.getAttribute("aria-describedby")!)?.textContent).toContain("Not available in the demo");
    fireEvent.click(merge);
    // Nothing happens: no merge form, the menu stays open.
    expect(merge.isConnected).toBe(true);
    const restoreItem = screen.getAllByRole("menuitem").find((m) => m.textContent?.startsWith("Restore as folder…"))!;
    expect(restoreItem.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(restoreItem);
    expect(restore).not.toHaveBeenCalled();
    const archive = screen.getByRole("button", { name: "Archive as tags…" });
    expect(archive.getAttribute("aria-disabled")).toBe("true");
    expect(archive.getAttribute("aria-describedby")).toBeTruthy();
    const job = screen.getByTestId("tag-job");
    expect(within(job).queryByRole("button", { name: "Resume" })).toBeNull();
    expect(within(job).getByRole("button", { name: "Dismiss" })).toBeTruthy();
  });

  it("is translated", () => {
    renderWithIntl(<TagsSettings />, { locale: "sv" });
    expect(screen.getByRole("switch", { name: "Visa Work i sidofältet" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Arkivera som taggar…" })).toBeTruthy();
  });
});
