import type { Folder as FolderType } from "@/types/folder";
import { decodeImapUtf7 } from "@/lib/imapUtf7";
import { translate } from "@/lib/i18n";

/**
 * The folder list as a tree (the sidebar's FolderTree): the user's own
 * folders, and each shared mailbox's (Administration → Shared mailboxes) as
 * a tree of its own under its name.
 */

/** Returns true when the folder name refers to the Drafts mailbox. */
export function isDraftsFolder(name: string): boolean {
  const lower = name.toLowerCase();
  return lower === "drafts" || lower === "[gmail]/drafts";
}

/** A shared mailbox's folder kinds in the sidebar's order. */
const SHARED_ORDER: Record<string, number> = { inbox: 0, drafts: 1, sent: 2, junk: 3, trash: 4, archive: 5 };

/** Sort priority for well-known folders — lower value sorts higher. */
function folderSortOrder(folder: FolderType, displayName: string): number {
  if (folder.shared) return folder.shared.kind ? SHARED_ORDER[folder.shared.kind] : 6;
  if (folder.name.toLowerCase() === "inbox") return 0;
  // Use IMAP special-use attributes first — more reliable than name matching.
  const attrs = folder.attributes.map((a) => a.toLowerCase());
  if (attrs.includes("\\drafts")) return 1;
  if (attrs.includes("\\sent")) return 2;
  if (attrs.includes("\\junk")) return 3;
  if (attrs.includes("\\trash")) return 4;
  if (attrs.includes("\\archive") || attrs.includes("\\all")) return 5;
  // Name-based fallback for servers that don't set special-use attributes.
  const lower = displayName.toLowerCase();
  if (lower === "drafts" || lower === "draft") return 1;
  if (lower === "sent" || lower === "sent mail" || lower === "sent items") return 2;
  if (lower === "junk" || lower === "spam") return 3;
  if (lower === "trash" || lower === "deleted" || lower === "deleted items") return 4;
  if (lower === "archive" || lower === "all mail") return 5;
  // Snoozed mail, right after Inbox and Drafts.
  if (lower === "snoozed") return 1.5;
  return 6;
}

export type TreeNode = {
  folder: FolderType;
  /** Last path segment shown in the sidebar (e.g. "Work" for "Projects/Work"). */
  displayName: string;
  /**
   * Parent path prefix *including* the trailing delimiter (e.g. "Projects/").
   * Empty string for top-level folders.
   */
  parentPath: string;
  /** 0-based nesting depth. */
  depth: number;
  children: TreeNode[];
};

export function filterFolderTree(nodes: TreeNode[], pins: ReadonlySet<string>, active: string): TreeNode[] {
  return nodes.flatMap((node) => {
    const children = filterFolderTree(node.children, pins, active);
    const { name, unread_count, total_count } = node.folder;
    // Drafts counts its drafts, not unread mail (drafts are always read): one waiting shows it too.
    const drafts = isDraftsFolder(name) || node.folder.shared?.kind === "drafts";
    const waiting = unread_count > 0 || (drafts && total_count > 0);
    return children.length || waiting || name === active || pins.has(name)
      ? [{ ...node, children }] : [];
  });
}

/**
 * Converts a flat Folder[] (as returned by GET /api/folders) into a sorted tree.
 *
 * The tree respects the IMAP delimiter character (usually "/") stored on each
 * folder.  Folders without a matching parent in the list are treated as roots —
 * this handles edge cases where Dovecot doesn't emit a \Noselect ancestor.
 */
export function buildFolderTree(folders: FolderType[]): TreeNode[] {
  if (folders.length === 0) return [];

  // Use the first non-null delimiter found; fall back to "/".
  const delimiter = folders.find((f) => f.delimiter)?.delimiter ?? "/";

  // Build a node for every folder.
  const nodeMap = new Map<string, TreeNode>();
  for (const folder of folders) {
    const parts = folder.name.split(delimiter);
    const displayName = decodeImapUtf7(parts[parts.length - 1]);
    const parentPath =
      parts.length > 1 ? parts.slice(0, -1).join(delimiter) + delimiter : "";
    nodeMap.set(folder.name, {
      folder,
      displayName,
      parentPath,
      depth: parts.length - 1,
      children: [],
    });
  }

  // Link each node to its parent, or add it as a root.
  const roots: TreeNode[] = [];
  for (const folder of folders) {
    const delimIdx = folder.name.lastIndexOf(delimiter);
    if (delimIdx === -1) {
      roots.push(nodeMap.get(folder.name)!);
    } else {
      const parentName = folder.name.slice(0, delimIdx);
      const parent = nodeMap.get(parentName);
      if (parent) {
        parent.children.push(nodeMap.get(folder.name)!);
      } else {
        // Parent not in list — treat as a root (shouldn't normally happen with Dovecot).
        roots.push(nodeMap.get(folder.name)!);
      }
    }
  }

  // Sort all levels: well-known order first, then alphabetically within siblings.
  function sortNodes(nodes: TreeNode[]): TreeNode[] {
    return nodes
      .sort(
        (a, b) =>
          folderSortOrder(a.folder, a.displayName) - folderSortOrder(b.folder, b.displayName) ||
          a.displayName.localeCompare(b.displayName),
      )
      .map((n) => ({ ...n, children: sortNodes(n.children) }));
  }

  return sortNodes(roots);
}


/** A shared mailbox's folders, as a tree of their own. */
export interface SharedGroup {
  mailboxId: number;
  name: string;
  /** Read only: no moving, deleting or new folders (the member's role). */
  readOnly: boolean;
  /** The mailbox's Inbox and, under it, its other folders. */
  nodes: TreeNode[];
}

/** The `folders` keys of a shared mailbox's kinds (the sidebar's names for them). */
const KIND_LABEL = { inbox: "inbox", drafts: "drafts", sent: "sent", junk: "spam", trash: "trash", archive: "archive" } as const;

/** A folder's name to show: a shared mailbox's own folders get the app's label. */
export function sharedDisplayName(folder: FolderType): string | null {
  const kind = folder.shared?.kind;
  return kind && kind in KIND_LABEL ? translate("folders")(KIND_LABEL[kind as keyof typeof KIND_LABEL]) : null;
}

/**
 * The user's own folders, and the shared mailboxes' (by mailbox, in name
 * order): each mailbox's folders start one level deeper (`shared/<owner>`),
 * so they are lifted to the top level of their group.
 */
export function splitShared(folders: FolderType[]): { own: FolderType[]; shared: SharedGroup[] } {
  const own = folders.filter((f) => !f.shared);
  const byId = new Map<number, FolderType[]>();
  for (const f of folders) {
    if (!f.shared) continue;
    const list = byId.get(f.shared.mailbox_id) ?? [];
    list.push(f);
    byId.set(f.shared.mailbox_id, list);
  }
  // Up by `by` levels: the mailbox's Inbox is `shared/<owner>` (its other
  // folders are below it there), shown as one row among its folders.
  const lift = (n: TreeNode, by: number): TreeNode => ({
    ...n,
    displayName: sharedDisplayName(n.folder) ?? n.displayName,
    depth: Math.max(0, n.depth - by),
    children: n.children.map((c) => lift(c, by)),
  });
  const shared = [...byId.values()].map((list) => {
    const first = list[0].shared!;
    const nodes = buildFolderTree(list).flatMap((root) =>
      root.folder.shared?.kind === "inbox" ? [{ ...lift(root, 1), children: [] }, ...root.children.map((c) => lift(c, 2))] : [lift(root, 1)],
    );
    return { mailboxId: first.mailbox_id, name: first.mailbox_name, readOnly: first.rights !== "send", nodes };
  });
  shared.sort((a, b) => a.name.localeCompare(b.name));
  return { own, shared };
}
