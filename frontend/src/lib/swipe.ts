/**
 * Swipe actions on message rows (phone layout): the settings values, the
 * gesture as a pure state machine, and which action a swipe really does in a
 * given folder. Kept free of React so the rules can be tested on their own.
 */

import type { MessageHeader } from "@/types/message";
import { translate } from "@/lib/i18n/runtime";

/** An object whose values are looked up (translated) when read, so they follow the language. */
function liveLabels<K extends string>(keys: readonly K[], label: (key: K) => string): Record<K, string> {
  const out = {} as Record<K, string>;
  for (const key of keys) Object.defineProperty(out, key, { enumerable: true, get: () => label(key) });
  return out;
}

/** What a swipe can do. Same list as SWIPE_ACTIONS in the backend. */
export const SWIPE_ACTIONS = ["none", "archive", "delete", "read", "star", "spam", "snooze"] as const;
export type SwipeAction = (typeof SWIPE_ACTIONS)[number];

export const DEFAULT_SWIPE_RIGHT: SwipeAction = "read";
export const DEFAULT_SWIPE_LEFT: SwipeAction = "archive";

/** Label of a swipe action (settings selects), in the language shown. */
export function swipeActionLabel(action: SwipeAction): string {
  return translate("swipe.actions")(action);
}

/** Labels for the settings selects (translated when read). */
export const SWIPE_ACTION_LABELS: Record<SwipeAction, string> = liveLabels(SWIPE_ACTIONS, swipeActionLabel);

export function parseSwipeAction(value: unknown, fallback: SwipeAction): SwipeAction {
  return SWIPE_ACTIONS.includes(value as SwipeAction) ? (value as SwipeAction) : fallback;
}

/** What a swipe on an opened message (phone reading view) can do. Same list as READER_SWIPE_ACTIONS in the backend. */
export const READER_SWIPE_ACTIONS = ["none", "back", "previous", "next"] as const;
export type ReaderSwipeAction = (typeof READER_SWIPE_ACTIONS)[number];

export const DEFAULT_READER_SWIPE_RIGHT: ReaderSwipeAction = "back";
export const DEFAULT_READER_SWIPE_LEFT: ReaderSwipeAction = "next";

export function readerSwipeActionLabel(action: ReaderSwipeAction): string {
  return translate("swipe.reader")(action);
}

/** Labels of the reader swipe actions (translated when read). */
export const READER_SWIPE_ACTION_LABELS: Record<ReaderSwipeAction, string> = liveLabels(
  READER_SWIPE_ACTIONS,
  readerSwipeActionLabel,
);

export function parseReaderSwipeAction(value: unknown, fallback: ReaderSwipeAction): ReaderSwipeAction {
  return READER_SWIPE_ACTIONS.includes(value as ReaderSwipeAction) ? (value as ReaderSwipeAction) : fallback;
}

/**
 * The item before or after the current one in a list (k / j order: "next" is
 * the row below). Null at either end, or when the current item is not in it.
 */
export function listNeighbour<T>(items: readonly T[], isCurrent: (item: T) => boolean, direction: "previous" | "next"): T | null {
  const i = items.findIndex(isCurrent);
  if (i < 0) return null;
  return items[direction === "next" ? i + 1 : i - 1] ?? null;
}

export interface ScrollBox {
  scrollLeft: number;
  scrollWidth: number;
  clientWidth: number;
}

/**
 * Which way a swipe may be taken over where content scrolls sideways (a wide
 * HTML mail): only towards a side where every horizontally scrollable box
 * under the finger is already at its edge. The finger moving right scrolls
 * towards the left edge, and the other way round.
 */
export function swipeSidesFreeOfScrolling(boxes: readonly ScrollBox[]): { right: boolean; left: boolean } {
  let right = true;
  let left = true;
  for (const b of boxes) {
    if (b.scrollWidth <= b.clientWidth + 1) continue;
    if (b.scrollLeft > 0.5) right = false;
    if (b.scrollLeft + b.clientWidth < b.scrollWidth - 1) left = false;
  }
  return { right, left };
}

/** Actions that take the row out of the list (it slides away first). */
export function removesRow(action: SwipeAction): boolean {
  return action === "archive" || action === "delete" || action === "spam";
}

// ---------------------------------------------------------------------------
// Folders
// ---------------------------------------------------------------------------

export interface FolderLike {
  name: string;
  attributes?: string[];
  /** A shared mailbox's folder (GET /api/folders). */
  shared?: { mailbox_id: number; kind?: string } | null;
}

type SpecialKind = "archive" | "trash" | "spam";

const SPECIAL_USE: Record<SpecialKind, string> = {
  archive: "\\archive",
  trash: "\\trash",
  spam: "\\junk",
};

const SPECIAL_NAMES: Record<SpecialKind, string[]> = {
  archive: ["archive", "archives"],
  trash: ["trash", "[gmail]/trash", "deleted items", "deleted messages"],
  spam: ["spam", "junk", "[gmail]/spam", "junk e-mail"],
};

/**
 * The account's Archive / Trash / Spam folder: the plain name the rest of the
 * app uses first ("Archive", "Trash", "Spam"), then the special-use attribute,
 * then other common names. Null when the account has none. With `from`, a
 * folder of a shared mailbox: that mailbox's own (`shared.kind`).
 */
export function findSpecialFolder(all: FolderLike[], kind: SpecialKind, from?: string | null): string | null {
  // Mail in a shared mailbox goes to that mailbox's own folder, never across.
  const mailbox = from ? all.find((f) => f.name === from)?.shared?.mailbox_id : undefined;
  if (mailbox != null) {
    const want = kind === "spam" ? "junk" : kind;
    return all.find((f) => f.shared?.mailbox_id === mailbox && f.shared.kind === want)?.name ?? null;
  }
  const folders = all.filter((f) => !f.shared);
  const plain = { archive: "Archive", trash: "Trash", spam: "Spam" }[kind];
  if (folders.some((f) => f.name === plain)) return plain;
  const byFlag = folders.find((f) => f.attributes?.some((a) => a.toLowerCase() === SPECIAL_USE[kind]));
  if (byFlag) return byFlag.name;
  const byName = folders.find((f) => SPECIAL_NAMES[kind].includes(f.name.toLowerCase()));
  return byName?.name ?? null;
}

/**
 * Whether `folder` is the trash or the spam folder, which can be emptied in
 * one go: its special-use attribute, or else one of a few whole names when no
 * folder of the account (`folders`) carries that attribute (a leftover plain
 * "Trash" beside the flagged trash is not it). Null for any other. The server
 * decides the same way (`folder_kind::emptiable`).
 */
export function emptiableKind(folder: FolderLike, folders: readonly FolderLike[] = []): "trash" | "spam" | null {
  const attrs = (folder.attributes ?? []).map((a) => a.toLowerCase());
  if (attrs.includes(SPECIAL_USE.trash)) return "trash";
  if (attrs.includes(SPECIAL_USE.spam)) return "spam";
  const name = folder.name.toLowerCase();
  const kind = SPECIAL_NAMES.trash.includes(name) ? "trash" : SPECIAL_NAMES.spam.includes(name) ? "spam" : null;
  if (!kind) return null;
  const flagged = folders.some((f) => f.attributes?.some((a) => a.toLowerCase() === SPECIAL_USE[kind]));
  return flagged ? null : kind;
}

export interface SwipeFolders {
  archive: string | null;
  trash: string | null;
  spam: string | null;
  snoozed: string;
}

/**
 * What a configured action does on a row of `folder`: archive without an
 * archive folder deletes instead; actions that would leave the message where
 * it is (archive in Archive, spam in Spam, snooze in Trash) do nothing.
 */
export function effectiveSwipeAction(action: SwipeAction, folder: string, folders: SwipeFolders): SwipeAction {
  switch (action) {
    case "archive":
      if (!folders.archive) return effectiveSwipeAction("delete", folder, folders);
      return folder === folders.archive ? "none" : "archive";
    case "spam":
      return !folders.spam || folder === folders.spam ? "none" : "spam";
    case "snooze":
      return folder === folders.trash ? "none" : "snooze";
    default:
      return action;
  }
}

/** Swipe actions of the phone layout, the same for every row of a list. */
export interface RowSwipe {
  /** The configured actions; each row works out what they mean in its folder. */
  right: SwipeAction;
  left: SwipeAction;
  folders: SwipeFolders;
  reducedMotion: boolean;
  onAction: (action: SwipeAction, message: MessageHeader) => Promise<unknown> | void;
}

// ---------------------------------------------------------------------------
// Gesture
// ---------------------------------------------------------------------------

/** Movement (px) before the gesture decides between swiping and scrolling. */
export const DIRECTION_LOCK_PX = 10;
/** Share of the row's width past which letting go performs the action. */
export const COMMIT_RATIO = 0.38;
/** Touches this close to a screen edge are left to the browser (edge back gesture). */
export const EDGE_GUARD_PX = 16;

export type SwipePhase =
  /** Not decided yet: less than DIRECTION_LOCK_PX of movement. */
  | "pending"
  /** Horizontal: the row follows the finger. */
  | "swiping"
  /** Vertical (or a side without an action): the list scrolls, the row stays. */
  | "ignored";

export interface SwipeState {
  phase: SwipePhase;
  startX: number;
  startY: number;
  /** Offset of the row; positive = swiped right. */
  dx: number;
  /** Past the threshold: letting go now performs the action. */
  armed: boolean;
}

export interface SwipeSides {
  /** Width of the row (px). */
  width: number;
  canSwipeRight: boolean;
  canSwipeLeft: boolean;
  /** Whether letting go can perform the action (default yes); false = the row moves but always springs back. */
  canCommitRight?: boolean;
  canCommitLeft?: boolean;
  /** Share of the width past which the swipe is armed (default COMMIT_RATIO). */
  commitRatio?: number;
}

export function swipeStart(x: number, y: number, viewportWidth: number): SwipeState {
  const nearEdge = x < EDGE_GUARD_PX || x > viewportWidth - EDGE_GUARD_PX;
  return { phase: nearEdge ? "ignored" : "pending", startX: x, startY: y, dx: 0, armed: false };
}

export function swipeThreshold(width: number, ratio: number = COMMIT_RATIO): number {
  return width * ratio;
}

export function swipeMove(state: SwipeState, x: number, y: number, sides: SwipeSides): SwipeState {
  if (state.phase === "ignored") return state;
  const rawDx = x - state.startX;
  if (state.phase === "pending") {
    const ady = Math.abs(y - state.startY);
    const adx = Math.abs(rawDx);
    if (Math.max(adx, ady) < DIRECTION_LOCK_PX) return state;
    const side = rawDx > 0 ? sides.canSwipeRight : sides.canSwipeLeft;
    if (adx <= ady || !side) return { ...state, phase: "ignored" };
  }
  // The row moves only towards a side that has an action, never past the row.
  let dx = rawDx;
  if (dx > 0 && !sides.canSwipeRight) dx = 0;
  if (dx < 0 && !sides.canSwipeLeft) dx = 0;
  dx = Math.max(-sides.width, Math.min(sides.width, dx));
  const commit = dx > 0 ? sides.canCommitRight !== false : sides.canCommitLeft !== false;
  return { ...state, phase: "swiping", dx, armed: commit && dx !== 0 && Math.abs(dx) >= swipeThreshold(sides.width, sides.commitRatio) };
}

/** On release: which side's action to perform, or null to spring back. */
export function swipeEnd(state: SwipeState): "right" | "left" | null {
  if (state.phase !== "swiping" || !state.armed) return null;
  return state.dx > 0 ? "right" : "left";
}
