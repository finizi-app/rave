import { describe, expect, it } from "vitest";
import type { Folder } from "@/types/folder";
import type { SharedFolder } from "@/types/generated/SharedFolder";
import { filterFolderTree, splitShared, type TreeNode } from "@/components/mail/folderTreeModel";
import { findSpecialFolder } from "@/lib/swipe";

const folder = (name: string, patch: Partial<Folder> = {}): Folder => ({
  id: name,
  name,
  delimiter: "/",
  attributes: [],
  is_subscribed: true,
  total_count: 0,
  unread_count: 0,
  recent_messages: [],
  ...patch,
});

const team = (rights: string, kind?: string): SharedFolder => ({ mailbox_id: 3, mailbox_name: "Team", rights, ...(kind ? { kind } : {}) });
const family = { mailbox_id: 4, mailbox_name: "Family", rights: "read", kind: "inbox" };

const folders: Folder[] = [
  folder("INBOX"),
  folder("Sent", { attributes: ["\\Sent"] }),
  folder("Trash", { attributes: ["\\Trash"] }),
  folder("Archive", { attributes: ["\\Archive"] }),
  folder("Projects"),
  folder("shared/team@example.com", { shared: team("send", "inbox") }),
  folder("shared/team@example.com/Trash", { shared: team("send", "trash") }),
  folder("shared/team@example.com/Sent", { shared: team("send", "sent") }),
  folder("shared/team@example.com/Junk", { shared: team("send", "junk") }),
  folder("shared/team@example.com/Customers", { shared: team("send") }),
  folder("shared/team@example.com/Customers/Acme", { shared: team("send") }),
  folder("shared/family@example.com", { shared: family }),
];

const names = (nodes: TreeNode[]): string[] => nodes.map((n) => n.folder.name);

describe("the folder tree with shared mailboxes", () => {
  it("keeps the user's own folders apart from the shared ones", () => {
    const { own } = splitShared(folders);
    expect(own.map((f) => f.name)).toEqual(["INBOX", "Sent", "Trash", "Archive", "Projects"]);
  });

  it("gives each mailbox a group, in name order, with its role", () => {
    const { shared } = splitShared(folders);
    expect(shared.map((g) => [g.name, g.readOnly])).toEqual([["Family", true], ["Team", false]]);
  });

  it("shows a mailbox's Inbox as one row among its folders, special ones first, at the top level", () => {
    const teamGroup = splitShared(folders).shared.find((g) => g.mailboxId === 3)!;
    expect(names(teamGroup.nodes)).toEqual([
      "shared/team@example.com",
      "shared/team@example.com/Sent",
      "shared/team@example.com/Junk",
      "shared/team@example.com/Trash",
      "shared/team@example.com/Customers",
    ]);
    expect(teamGroup.nodes.every((n) => n.depth === 0)).toBe(true);
    expect(teamGroup.nodes[0].children).toEqual([]);
    const customers = teamGroup.nodes[4];
    expect(customers.children.map((c) => [c.folder.name, c.depth])).toEqual([["shared/team@example.com/Customers/Acme", 1]]);
  });

  it("names a mailbox's own folders as the app does, not as the server does", () => {
    const teamGroup = splitShared(folders).shared.find((g) => g.mailboxId === 3)!;
    expect(teamGroup.nodes.map((n) => n.displayName)).toEqual(["Inbox", "Sent", "Spam", "Trash", "Customers"]);
  });

  it("shows a shared Drafts folder with drafts in it when only unread or pinned folders show", () => {
    const list = [folder("shared/team@example.com", { shared: team("send", "inbox") }), folder("shared/team@example.com/Drafts", { shared: team("send", "drafts"), total_count: 2 })];
    const nodes = splitShared(list).shared[0].nodes;
    expect(names(filterFolderTree(nodes, new Set(), ""))).toEqual(["shared/team@example.com/Drafts"]);
  });
});

describe("special folders with shared mailboxes", () => {
  it("are the shared mailbox's own for mail in it", () => {
    expect(findSpecialFolder(folders, "trash", "shared/team@example.com/Customers")).toBe("shared/team@example.com/Trash");
    expect(findSpecialFolder(folders, "spam", "shared/team@example.com")).toBe("shared/team@example.com/Junk");
  });

  it("are none when the shared mailbox lacks one: never the user's own", () => {
    expect(findSpecialFolder(folders, "archive", "shared/team@example.com")).toBeNull();
    expect(findSpecialFolder(folders, "trash", "shared/family@example.com")).toBeNull();
  });

  it("are never a shared mailbox's for the user's own mail", () => {
    expect(findSpecialFolder(folders, "trash", "INBOX")).toBe("Trash");
    expect(findSpecialFolder(folders.filter((f) => f.name !== "Trash"), "trash")).toBeNull();
  });
});
