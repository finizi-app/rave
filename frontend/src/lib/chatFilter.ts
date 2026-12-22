/**
 * The chat list's filter syntax: what is typed in the field over the chats.
 *
 * - Free words filter the chats by name (and search the messages, two letters
 *   or more), as before.
 * - List filters narrow the chats: `network:` (`net:`), `account:`, `is:`
 *   and `in:` (a chat's name). The same operator twice means either
 *   (`network:whatsapp network:signal`); `-` in front leaves out
 *   (`-is:muted`).
 * - Search filters only narrow the message search: `from:`, `after:`,
 *   `before:`, `filename:`, `has:` (the server reads them, see
 *   backend/src/search/chat.rs).
 *
 * Operators are syntax (always English); the help lists them (CHAT_FILTER_TIPS).
 */
import { filterRooms, foldName, networkName, roomNetwork, roomTitle, type ChatFilter } from "@/lib/chat";
import { roomNotify } from "@/lib/chatBadge";
import type { ChatRoom } from "@/types/chat";

export interface ChatFilterTerm {
  op: "network" | "account" | "is" | "in";
  value: string;
  negated: boolean;
}

export interface ParsedChatFilter {
  /** Free words (the chats' names, and the message search). */
  words: string;
  /** List filters. */
  terms: ChatFilterTerm[];
  /** Search-only operators as typed (`from:anna`, `has:file`, ...). */
  searchOps: string[];
}

const LIST_OPS: Record<string, ChatFilterTerm["op"]> = {
  network: "network",
  net: "network",
  account: "account",
  is: "is",
  in: "in",
};
const SEARCH_OPS = new Set(["from", "after", "before", "filename", "has"]);

/** `is:` values and what they keep. */
export const IS_VALUES = ["unread", "read", "muted", "snoozed", "group", "dm", "lowpriority"] as const;
const IS_ALIASES: Record<string, (typeof IS_VALUES)[number]> = {
  unread: "unread",
  read: "read",
  muted: "muted",
  mute: "muted",
  snoozed: "snoozed",
  group: "group",
  groups: "group",
  dm: "dm",
  direct: "dm",
  person: "dm",
  people: "dm",
  lowpriority: "lowpriority",
  low: "lowpriority",
};

export const fold = (s: string) => s.toLowerCase().normalize("NFD").replace(/\p{M}/gu, "");

/** Words, with quoted parts kept whole (`in:"Family group"` is one word). */
function words(q: string): string[] {
  const out: string[] = [];
  let cur = "";
  let quoted = false;
  for (const ch of q) {
    if (ch === '"') {
      quoted = !quoted;
      cur += ch;
    } else if (/\s/.test(ch) && !quoted) {
      if (cur) out.push(cur);
      cur = "";
    } else {
      cur += ch;
    }
  }
  if (cur) out.push(cur);
  return out;
}

export function parseChatFilter(q: string): ParsedChatFilter {
  const free: string[] = [];
  const terms: ChatFilterTerm[] = [];
  const searchOps: string[] = [];
  for (const w of words(q)) {
    const negated = w.startsWith("-") || w.startsWith("!");
    const bare = negated ? w.slice(1) : w;
    const colon = bare.indexOf(":");
    const op = colon > 0 ? bare.slice(0, colon).toLowerCase() : "";
    const value = colon > 0 ? bare.slice(colon + 1).replace(/^"|"$/g, "") : "";
    if (op && /^[a-z]+$/.test(op) && value) {
      if (op in LIST_OPS) {
        terms.push({ op: LIST_OPS[op], value, negated });
        continue;
      }
      if (SEARCH_OPS.has(op)) {
        searchOps.push(w);
        continue;
      }
    }
    free.push(w.replace(/^"|"$/g, ""));
  }
  return { words: free.join(" "), terms, searchOps };
}

/** The message search's query: free words and the search-only operators. */
export function chatSearchText(p: ParsedChatFilter): string {
  return [p.words, ...p.searchOps].filter(Boolean).join(" ");
}

/** Login key (`whatsapp:46700000000`, as rooms list them) → the name Settings shows. */
export type LoginNames = Map<string, string>;

function matchesIs(room: ChatRoom, value: string, now: number): boolean {
  switch (IS_ALIASES[value.toLowerCase()]) {
    case "unread":
      return room.unread > 0 || room.notifications > 0 || !!room.marked_unread;
    case "read":
      return !(room.unread > 0 || room.notifications > 0 || room.marked_unread);
    case "muted":
      return roomNotify(room) === "off" || (room.snoozed_until ?? 0) > now;
    case "snoozed":
      return (room.snoozed_until ?? 0) > now;
    case "group":
      return room.is_group;
    case "dm":
      return !room.is_group;
    case "lowpriority":
      return !!room.low_priority;
    default:
      // An unknown value keeps nothing (a typo shows "no matches", not everything).
      return false;
  }
}

function matchesTerm(room: ChatRoom, t: ChatFilterTerm, logins: LoginNames, now: number): boolean {
  const v = fold(t.value);
  switch (t.op) {
    case "network": {
      const n = roomNetwork(room);
      return n === v || fold(networkName(n)).startsWith(v);
    }
    case "account":
      return (
        (room.logins ?? []).some((l) => fold(l).includes(v) || fold(logins.get(l.toLowerCase()) ?? "").includes(v)) ||
        (room.account ?? "main") === v ||
        (!!room.homeserver && fold(room.homeserver).includes(v))
      );
    case "in":
      return fold(roomTitle(room)).includes(v);
    case "is":
      return matchesIs(room, t.value, now);
  }
}

/**
 * The names a room is found by when typed: its title (look-alike letters as the letter they look like,
 * so `ʇoɯɐs` is found as "tomas"), and for the user's own chat on a network (Slack's chat with
 * yourself, WhatsApp's "Message yourself") the names of the login it belongs to too: the title is
 * then the user's own name on that network, which may be spelled any way.
 */
function roomNames(room: ChatRoom, logins: LoginNames): string[] {
  const names = [roomTitle(room)];
  if (room.own_chat) for (const l of room.logins ?? []) names.push(logins.get(l.toLowerCase()) ?? "");
  return names.filter(Boolean).map(foldName);
}

/** Whether a room is kept by the typed filter (all operators; the same one twice: either). */
export function matchesChatFilter(room: ChatRoom, p: ParsedChatFilter, logins: LoginNames = new Map(), now = Date.now()): boolean {
  const q = foldName(p.words.trim());
  if (q && !roomNames(room, logins).some((n) => n.includes(q))) return false;
  const byOp = new Map<string, ChatFilterTerm[]>();
  for (const t of p.terms) {
    if (t.negated) {
      if (matchesTerm(room, t, logins, now)) return false;
      continue;
    }
    // `is:` values each have to hold (is:unread is:group); the others: one of them.
    const key = t.op === "is" ? `is:${t.value}` : t.op;
    byOp.set(key, [...(byOp.get(key) ?? []), t]);
  }
  for (const group of byOp.values()) {
    if (!group.some((t) => matchesTerm(room, t, logins, now))) return false;
  }
  return true;
}

/** A chip as filter text, so a saved filter holds the chip too. */
export function chipQuery(chip: ChatFilter | null): string {
  if (!chip) return "";
  if (chip === "people") return "is:dm";
  if (chip === "groups") return "is:group";
  if (chip.startsWith("net:")) return `network:${chip.slice(4)}`;
  if (chip.startsWith("login:")) return `account:${quote(chip.slice(6))}`;
  return "";
}

const quote = (v: string) => (/\s/.test(v) ? `"${v}"` : v);

/** The chip and the typed text as one filter (what "Save filter" keeps). */
export function combinedFilter(chip: ChatFilter | null, typed: string): string {
  return [chipQuery(chip), typed.trim()].filter(Boolean).join(" ");
}

/** The one positive network a filter names, for the message search's `network`. */
export function filterNetwork(p: ParsedChatFilter): string | undefined {
  const nets = p.terms.filter((t) => t.op === "network" && !t.negated);
  return nets.length === 1 ? fold(nets[0].value) : undefined;
}

/** The chat an `in:` names, for the message search's `room`: an exact name first, else the only one that contains it. */
export function filterRoom(p: ParsedChatFilter, rooms: ChatRoom[]): string | undefined {
  const ins = p.terms.filter((t) => t.op === "in" && !t.negated);
  if (ins.length !== 1) return undefined;
  const v = fold(ins[0].value);
  const exact = rooms.find((r) => fold(roomTitle(r)) === v);
  if (exact) return exact.id;
  const some = rooms.filter((r) => fold(roomTitle(r)).includes(v));
  return some.length === 1 ? some[0].id : undefined;
}

/** The help: operator, example (inserted on a click) and its description's key in chat.filterTip. */
export type ChatFilterTipKey =
  | "network"
  | "account"
  | "unread"
  | "group"
  | "muted"
  | "snoozed"
  | "lowpriority"
  | "in"
  | "from"
  | "has"
  | "filename"
  | "date"
  | "negate";

export const CHAT_FILTER_TIPS: { operator: string; example: string; desc: ChatFilterTipKey; search?: boolean }[] = [
  { operator: "network:", example: "network:whatsapp", desc: "network" },
  { operator: "account:", example: "account:work", desc: "account" },
  { operator: "is:unread", example: "is:unread", desc: "unread" },
  { operator: "is:group / is:dm", example: "is:group", desc: "group" },
  { operator: "is:muted", example: "is:muted", desc: "muted" },
  { operator: "is:snoozed", example: "is:snoozed", desc: "snoozed" },
  { operator: "is:lowpriority", example: "is:lowpriority", desc: "lowpriority" },
  { operator: "in:", example: 'in:"Family"', desc: "in" },
  { operator: "from:", example: "from:anna", desc: "from", search: true },
  { operator: "has:", example: "has:file", desc: "has", search: true },
  { operator: "filename:", example: "filename:offer", desc: "filename", search: true },
  { operator: "after: / before:", example: "after:2026-01-01", desc: "date", search: true },
  { operator: "-operator:", example: "-is:muted", desc: "negate" },
];

/** The rooms a chip and the typed filter keep. */
export function applyChatFilter(rooms: ChatRoom[], chip: ChatFilter | null, typed: string, logins: LoginNames = new Map(), now = Date.now()): ChatRoom[] {
  const p = parseChatFilter(typed);
  return filterRooms(rooms, chip, "").filter((r) => matchesChatFilter(r, p, logins, now));
}

/** A network's logins when it has more than one (each gets a chip of its own), else []. */
export function networkLogins(
  bridges: { network: string | null; id: string; logins: { id: string; name: string; mute_key?: string }[] | null }[] | undefined,
  network: string,
): { key: string; name: string }[] {
  const logins = (bridges ?? [])
    .filter((b) => String(b.network ?? b.id).toLowerCase() === network)
    .flatMap((b) => b.logins ?? [])
    .map((l) => ({ key: (l.mute_key ?? `${network}:${l.id}`).toLowerCase(), name: l.name || l.id }));
  return logins.length > 1 ? logins : [];
}
