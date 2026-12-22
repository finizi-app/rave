/**
 * The keyboard shortcut engine: bindings written as text, matched against
 * keydown events, with two-key sequences ("g i") that time out.
 *
 * A binding is one or more chords separated by spaces. A chord is modifiers and
 * a key joined by "+": "c", "Shift+I", "Mod+Enter", "Ctrl+Shift+R", "#", "g i",
 * "* a". "Mod" is ⌘ on a Mac and Ctrl elsewhere (either is accepted, so a
 * shortcut works the same on both). Keys are KeyboardEvent.key names
 * ("Enter", "Delete", "ArrowDown") or the character typed. Letters compare
 * without case and need Shift only when the chord says so; a symbol (#, !, ?,
 * [, *) is matched by the character, whatever Shift it takes on the keyboard.
 */

export interface Chord {
  key: string;
  mod: boolean;
  ctrl: boolean;
  meta: boolean;
  alt: boolean;
  shift: boolean;
}

/** Keys pressed on their own (they only modify the next one). */
const MODIFIER_KEYS = new Set(["Shift", "Control", "Alt", "Meta", "AltGraph", "CapsLock", "OS"]);

/** A key pressed on its own that only modifies the next one (Shift, Ctrl, ...). */
export function isModifierKey(key: string): boolean {
  return MODIFIER_KEYS.has(key);
}

/** A two-key sequence waits this long for its second key. */
export const SEQUENCE_TIMEOUT_MS = 1500;

export function parseChord(text: string): Chord {
  const parts = text.split("+");
  // "Ctrl++" would be a "+" key; no preset uses it, but keep it parseable.
  let key = parts.pop() ?? "";
  if (key === "" && parts.length > 0 && parts[parts.length - 1] === "") {
    parts.pop();
    key = "+";
  }
  const mods = new Set(parts.map((p) => p.toLowerCase()));
  return {
    key,
    mod: mods.has("mod"),
    ctrl: mods.has("ctrl"),
    meta: mods.has("meta") || mods.has("cmd"),
    alt: mods.has("alt"),
    shift: mods.has("shift"),
  };
}

export function parseBinding(binding: string): Chord[] {
  return binding.trim().split(/\s+/).map(parseChord);
}

export const isLetter = (k: string) => k.length === 1 && k.toLowerCase() !== k.toUpperCase();
export const isDigit = (k: string) => k.length === 1 && k >= "0" && k <= "9";
/** A printable symbol (not a letter or digit): its Shift is part of the character. */
export const isSymbol = (k: string) => k.length === 1 && !isLetter(k) && !isDigit(k) && k !== " ";

/** Whether a keydown event is this chord. */
export function chordMatches(chord: Chord, e: KeyboardEvent): boolean {
  const wantCtrl = chord.ctrl;
  const wantMeta = chord.meta;
  if (chord.mod) {
    if (!(e.ctrlKey || e.metaKey)) return false;
    if (wantCtrl && !e.ctrlKey) return false;
    if (wantMeta && !e.metaKey) return false;
  } else {
    if (e.ctrlKey !== wantCtrl || e.metaKey !== wantMeta) return false;
  }
  if (e.altKey !== chord.alt) return false;

  const key = chord.key;
  if (isLetter(key)) {
    if (e.shiftKey !== chord.shift) return false;
    if (e.key.toLowerCase() === key.toLowerCase()) return true;
    // With Alt (macOS types a symbol) or another layout: the physical key.
    return e.code === `Key${key.toUpperCase()}`;
  }
  if (isDigit(key)) {
    if (e.shiftKey !== chord.shift) return false;
    return e.key === key || e.code === `Digit${key}`;
  }
  if (isSymbol(key)) {
    // Shift makes the character on many keyboards (? # ! *); compare characters.
    if (chord.shift && !e.shiftKey) return false;
    return e.key === key;
  }
  // Named keys: Enter, Delete, ArrowDown, Escape, Space ( " " ) and so on.
  if (e.shiftKey !== chord.shift) return false;
  const want = key === "Space" ? " " : key;
  return e.key === want || (key === "Esc" && e.key === "Escape");
}

/** Whether a chord uses Ctrl, ⌘ or Alt (such shortcuts may fire while typing). */
export function hasCommandModifier(chord: Chord): boolean {
  return chord.mod || chord.ctrl || chord.meta || chord.alt;
}

/** Focus is somewhere text is typed: inputs, text areas, selects, rich text. */
export function isTypingTarget(el: Element | null): boolean {
  if (!el) return false;
  const tag = el.tagName.toLowerCase();
  if (tag === "textarea" || tag === "select") return true;
  if (tag === "input") {
    const type = (el as HTMLInputElement).type;
    return !["checkbox", "radio", "button", "submit", "reset", "range", "color", "file"].includes(type);
  }
  return (el as HTMLElement).isContentEditable === true;
}

export type BindingMap<A extends string> = Partial<Record<A, readonly string[]>>;

interface Compiled<A> {
  action: A;
  chords: Chord[];
  /** Shortcuts with Ctrl/⌘/Alt in their last chord may fire while typing (when allowed). */
  commandKey: boolean;
}

export interface MatchOptions<A> {
  /** Actions that may fire while typing in a text field (with a Ctrl/⌘/Alt chord). */
  allowWhileTyping?: ReadonlySet<A>;
  timeoutMs?: number;
  now?: () => number;
}

export type MatchResult<A> = { kind: "action"; action: A } | { kind: "pending" } | { kind: "none" };

/**
 * A matcher for one set of bindings. `match` is fed every keydown and says
 * whether it completed a shortcut, started a sequence (the key should then be
 * swallowed) or is nothing of ours.
 */
export function createMatcher<A extends string>(bindings: BindingMap<A>, options: MatchOptions<A> = {}) {
  const compiled: Compiled<A>[] = [];
  for (const [action, list] of Object.entries(bindings) as [A, readonly string[] | undefined][]) {
    for (const b of list ?? []) {
      const chords = parseBinding(b);
      if (chords.length === 0 || chords.some((c) => !c.key)) continue;
      compiled.push({ action, chords, commandKey: hasCommandModifier(chords[chords.length - 1]) });
    }
  }
  const timeout = options.timeoutMs ?? SEQUENCE_TIMEOUT_MS;
  const now = options.now ?? (() => Date.now());
  const allowWhileTyping = options.allowWhileTyping ?? new Set<A>();

  // The chords typed so far of a sequence, and when the last one was.
  let pending: Compiled<A>[] = [];
  let step = 0;
  let lastAt = 0;

  const reset = () => {
    pending = [];
    step = 0;
  };

  function match(e: KeyboardEvent, typing: boolean): MatchResult<A> {
    if (MODIFIER_KEYS.has(e.key)) return pending.length ? { kind: "pending" } : { kind: "none" };
    const t = now();
    if (pending.length && t - lastAt > timeout) reset();

    if (pending.length) {
      const next = pending.filter((c) => chordMatches(c.chords[step], e));
      const done = next.find((c) => c.chords.length === step + 1);
      if (done) {
        reset();
        return { kind: "action", action: done.action };
      }
      if (next.length) {
        pending = next;
        step += 1;
        lastAt = t;
        return { kind: "pending" };
      }
      // Not the second key of anything: start over with this key.
      reset();
    }

    const candidates = compiled.filter((c) => {
      if (typing && !(c.commandKey && c.chords.length === 1 && allowWhileTyping.has(c.action))) return false;
      return chordMatches(c.chords[0], e);
    });
    // A whole one-key shortcut wins over a sequence starting with the same key.
    const single = candidates.find((c) => c.chords.length === 1);
    if (single) return { kind: "action", action: single.action };
    if (candidates.length) {
      pending = candidates;
      step = 1;
      lastAt = t;
      return { kind: "pending" };
    }
    return { kind: "none" };
  }

  return { match, reset, isPending: () => pending.length > 0 };
}

export function isMacPlatform(): boolean {
  if (typeof navigator === "undefined") return false;
  const nav = navigator as Navigator & { userAgentData?: { platform?: string } };
  const platform = nav.userAgentData?.platform || nav.platform || nav.userAgent || "";
  return /mac|iphone|ipad|ipod/i.test(platform);
}

const KEY_LABELS: Record<string, string> = {
  ArrowDown: "↓",
  ArrowUp: "↑",
  ArrowLeft: "←",
  ArrowRight: "→",
  Escape: "Esc",
  Esc: "Esc",
  Delete: "Delete",
  Backspace: "Backspace",
  Enter: "Enter",
  Insert: "Insert",
  " ": "Space",
  Space: "Space",
};

/**
 * The keys of a binding as shown to the user: one array of key caps per chord
 * ("g i" → [["G"], ["I"]], "Mod+Enter" → [["Ctrl", "Enter"]] or [["⌘", "Enter"]]).
 */
export function formatBinding(binding: string, mac: boolean): string[][] {
  return parseBinding(binding).map((c) => {
    const caps: string[] = [];
    if (c.mod) caps.push(mac ? "⌘" : "Ctrl");
    if (c.ctrl) caps.push(mac ? "⌃" : "Ctrl");
    if (c.meta) caps.push(mac ? "⌘" : "Meta");
    if (c.alt) caps.push(mac ? "⌥" : "Alt");
    if (c.shift) caps.push(mac ? "⇧" : "Shift");
    caps.push(KEY_LABELS[c.key] ?? (c.key.length === 1 ? c.key.toUpperCase() : c.key));
    return caps;
  });
}

/** A binding as plain text ("Shift+I", "Ctrl+Enter", "G I") for tooltips and messages. */
export function bindingText(binding: string, mac: boolean): string {
  return formatBinding(binding, mac)
    .map((caps) => caps.join("+"))
    .join(" ");
}

/** Whether a keydown is one of these one-chord bindings (for keys handled where they apply, like Send). */
export function eventMatchesAny(bindings: readonly string[] | undefined, e: KeyboardEvent): boolean {
  return (bindings ?? []).some((b) => {
    const chords = parseBinding(b);
    return chords.length === 1 && chordMatches(chords[0], e);
  });
}
