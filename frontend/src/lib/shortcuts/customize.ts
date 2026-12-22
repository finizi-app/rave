/**
 * The user's own keys on top of a shortcut set (Settings → Reading → Your
 * own keys, issue #39): recording a key from a keydown, the keys the
 * browser or the system keeps, conflicts with the other actions, and the
 * change sent to the server (only actions that differ from the set).
 */
import { isDigit, isLetter, isModifierKey, isSymbol, parseBinding, type Chord } from "./engine";
import {
  SHORTCUT_ACTIONS,
  presetBindings,
  resolveBindings,
  type ShortcutAction,
  type ShortcutBindings,
  type ShortcutOverrides,
  type ShortcutOverridesBySet,
  type ShortcutPresetId,
} from "./presets";

/** The most keys one action can have (the server holds the same limit). */
export const MAX_KEYS_PER_ACTION = 4;

/**
 * Keys that cannot be given to an action: the browser does not let a page
 * have them (new window or tab, close tab, switch tabs), the system takes
 * them first (Alt+Tab, Alt+F4, Spotlight, quit, hide and minimise on a Mac),
 * or they must keep their usual job everywhere (Tab moves the focus, copy,
 * cut and paste, reload, full screen, the developer tools). docs/keyboard-shortcuts.md
 * lists them for users.
 */
const RESERVED = [
  "Tab",
  "Shift+Tab",
  "Mod+c",
  "Mod+x",
  "Mod+v",
  "Mod+n",
  "Mod+Shift+N",
  "Mod+t",
  "Mod+Shift+T",
  "Mod+w",
  "Mod+Shift+W",
  "Mod+Tab",
  "Mod+Shift+Tab",
  "Ctrl+Tab",
  "Ctrl+Shift+Tab",
  "Mod+Space",
  "Alt+Tab",
  "Alt+F4",
  "F5",
  "F11",
  "F12",
  "Mod+Shift+I",
  "Mod+Shift+J",
];
/** On a Mac also ⌘Q (quit), ⌘H (hide) and ⌘M (minimise); Ctrl+Q elsewhere is Outlook's Mark as read. */
const RESERVED_MAC = ["Mod+q", "Mod+h", "Mod+m"];

export function reservedKeys(mac: boolean): string[] {
  return mac ? [...RESERVED, ...RESERVED_MAC] : RESERVED;
}

/**
 * A chord as one comparable text on this platform: "Mod" becomes ⌘ on a Mac
 * and Ctrl elsewhere, letters lose their case, and a symbol's Shift is left
 * out (symbols match by the character, see engine.chordMatches).
 */
function chordId(c: Chord, mac: boolean): string {
  const ctrl = c.ctrl || (c.mod && !mac);
  const meta = c.meta || (c.mod && mac);
  let key = c.key === " " ? "Space" : c.key === "Esc" ? "Escape" : c.key;
  if (isLetter(key)) key = key.toLowerCase();
  const shift = c.shift && !isSymbol(key);
  return [ctrl && "Ctrl", meta && "Meta", c.alt && "Alt", shift && "Shift", key].filter(Boolean).join("+");
}

/** A binding as comparable text ("g i", "Ctrl+Shift+r"): two that give the same are the same keys. */
export function bindingId(binding: string, mac: boolean): string {
  return parseBinding(binding)
    .map((c) => chordId(c, mac))
    .join(" ");
}

export function isReservedKey(binding: string, mac: boolean): boolean {
  const chords = parseBinding(binding);
  const reserved = new Set(reservedKeys(mac).map((r) => bindingId(r, mac)));
  // A sequence's first key counts too: the browser has it before the second.
  return reserved.has(chordId(chords[0], mac));
}

/** The keyboard event fields a recorded key is read from. */
export type KeyLike = Pick<KeyboardEvent, "key" | "code" | "ctrlKey" | "metaKey" | "altKey" | "shiftKey">;

/**
 * The binding text of one key press ("e", "Shift+I", "Mod+Enter", "#"), or
 * null for a press that is not a key of its own (a modifier, a dead key).
 * ⌘ on a Mac and Ctrl elsewhere are written "Mod", so the key works the
 * same on the user's other devices; Ctrl on a Mac stays Ctrl.
 */
export function chordFromEvent(e: KeyLike, mac: boolean): string | null {
  if (!e.key || isModifierKey(e.key)) return null;
  const command = e.ctrlKey || e.metaKey || e.altKey;
  const physicalLetter = /^Key([A-Z])$/.exec(e.code ?? "");
  const physicalDigit = /^Digit([0-9])$/.exec(e.code ?? "");
  // A dead key (an accent waiting for its letter) is a key only with Alt and
  // the like (⌥E on a Mac): then the key's own letter counts.
  const physical = command && (physicalLetter || physicalDigit);
  if (["Dead", "Unidentified", "Process"].includes(e.key) && !physical) return null;
  let key: string;
  let symbol = false;
  if (isLetter(e.key)) key = e.key;
  // With Alt (a Mac types a symbol) or Ctrl: the letter or digit on the key.
  else if (physicalLetter && command) key = physicalLetter[1];
  else if (physicalDigit && command) key = physicalDigit[1];
  else if (e.key === " ") key = "Space";
  else if (e.key.length === 1) {
    key = e.key;
    symbol = !isDigit(key);
  } else key = e.key;
  const shift = e.shiftKey && !symbol;
  if (isLetter(key)) key = shift ? key.toUpperCase() : key.toLowerCase();
  const mods: string[] = [];
  if (mac ? e.metaKey : e.ctrlKey) mods.push("Mod");
  if (mac && e.ctrlKey) mods.push("Ctrl");
  if (!mac && e.metaKey) mods.push("Meta");
  if (e.altKey) mods.push("Alt");
  if (shift) mods.push("Shift");
  return [...mods, key].join("+");
}

/** Whether a recorded key could be the first of a two-key sequence (no Ctrl, ⌘ or Alt). */
export function canStartSequence(binding: string): boolean {
  const [c] = parseBinding(binding);
  return !(c.mod || c.ctrl || c.meta || c.alt);
}

export interface ShortcutConflict {
  action: ShortcutAction;
  binding: string;
}

/**
 * The keys of other actions that `binding` would clash with: the same keys,
 * a single key that starts another action's sequence (the single key wins,
 * so the sequence would never run), or a sequence that starts with another
 * action's single key (the same, the other way round).
 */
export function findConflicts(bindings: ShortcutBindings, action: ShortcutAction, binding: string, mac: boolean): ShortcutConflict[] {
  const mine = parseBinding(binding).map((c) => chordId(c, mac));
  const out: ShortcutConflict[] = [];
  for (const other of SHORTCUT_ACTIONS) {
    if (other === action) continue;
    for (const b of bindings[other] ?? []) {
      const theirs = parseBinding(b).map((c) => chordId(c, mac));
      const same = mine.join(" ") === theirs.join(" ");
      const prefix = mine[0] === theirs[0] && (mine.length === 1) !== (theirs.length === 1);
      if (same || prefix) out.push({ action: other, binding: b });
    }
  }
  return out;
}

/** A change of one set's keys, as the server takes it (null = the set's own keys again). */
export interface ShortcutChange {
  preset: ShortcutPresetId;
  actions?: Partial<Record<ShortcutAction, readonly string[] | null>>;
  /** Drop all of the set's changes first. */
  reset?: boolean;
}

/** What giving an action a new list of keys means: the change to save and the keys it takes from others. */
export interface ShortcutPlan {
  change: ShortcutChange;
  conflicts: ShortcutConflict[];
}

const sameKeys = (a: readonly string[] | undefined, b: readonly string[] | undefined) =>
  (a ?? []).length === (b ?? []).length && (a ?? []).every((k, i) => k === (b ?? [])[i]);

/**
 * The change that gives `action` the keys `keys` in a set: other actions
 * lose the keys that clash with the new ones (see findConflicts), and an
 * action whose keys end up as the set's own is saved as null (no change).
 */
export function planKeys(
  preset: ShortcutPresetId,
  overrides: ShortcutOverrides | undefined,
  action: ShortcutAction,
  keys: readonly string[],
  mac: boolean,
): ShortcutPlan {
  const bindings = resolveBindings(preset, overrides);
  const before = new Set((bindings[action] ?? []).map((b) => bindingId(b, mac)));
  const conflicts = keys.filter((k) => !before.has(bindingId(k, mac))).flatMap((k) => findConflicts(bindings, action, k, mac));
  const defaults = presetBindings(preset);
  const next: Partial<Record<ShortcutAction, string[]>> = { [action]: [...keys] };
  for (const c of conflicts) {
    const current = next[c.action] ?? [...(bindings[c.action] ?? [])];
    next[c.action] = current.filter((b) => b !== c.binding);
  }
  const actions: Partial<Record<ShortcutAction, readonly string[] | null>> = {};
  for (const [a, list] of Object.entries(next) as [ShortcutAction, string[]][]) {
    actions[a] = sameKeys(list, defaults[a]) ? null : list;
  }
  return { change: { preset, actions }, conflicts };
}

/** The keys of an action after one key is replaced by `binding`, or `binding` is added (replacing null). */
export function withKey(current: readonly string[] | undefined, binding: string, replacing: string | null, mac: boolean): string[] {
  const list = [...(current ?? [])];
  const id = bindingId(binding, mac);
  const at = replacing === null ? -1 : list.indexOf(replacing);
  const rest = list.filter((b, i) => i !== at && bindingId(b, mac) !== id);
  if (at < 0) return [...rest, binding];
  // In the replaced key's place.
  const before = list.slice(0, at).filter((b) => bindingId(b, mac) !== id).length;
  rest.splice(before, 0, binding);
  return rest;
}

/** The overrides of every set after a change (what the server does with it, for the demo and at once on screen). */
export function withShortcutChange(all: ShortcutOverridesBySet, change: ShortcutChange): ShortcutOverridesBySet {
  const set: Partial<Record<ShortcutAction, readonly string[]>> = change.reset ? {} : { ...(all[change.preset] ?? {}) };
  for (const [action, keys] of Object.entries(change.actions ?? {}) as [ShortcutAction, readonly string[] | null][]) {
    if (keys === null) delete set[action];
    else set[action] = [...new Set(keys.map((k) => k.trim()))];
  }
  const out = { ...all };
  if (Object.keys(set).length > 0) out[change.preset] = set;
  else delete out[change.preset];
  return out;
}
