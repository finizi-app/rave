/**
 * The contacts list's filter: one chip (All, Favourites, a source, a chat
 * network or a group) and what is typed in the search field.
 *
 * - Free words search names, addresses, company, phones, postal addresses
 *   and notes, as before.
 * - Operators narrow the list: `is:favourite` (`is:starred`), `in:` (a
 *   source: `rave`, `google`, a book's name or account), `network:` (`net:`,
 *   a chat network), `group:` and `has:` (`phone`, `email`, `address`,
 *   `birthday`, `notes`, `photo`, `chat`). Quotes keep a value with spaces
 *   whole (`group:"Book club"`). Different operators must all hold; the
 *   same one twice means either (`in:rave in:google`), except `is:` and
 *   `has:`, which each have to hold; `-` in front leaves out (`-has:email`).
 *
 * Operators are syntax (always English, as mail's and chat's); the help lists
 * them (CONTACT_FILTER_TIPS).
 */
import { bookLabel } from "@/components/contacts/ContactSource";
import { networkName } from "@/lib/chat";
import { fold } from "@/lib/chatFilter";
import type { IndexedContact } from "@/hooks/useAllContacts";
import type { Contact, ContactBook, ContactGroup } from "@/types/contact";

// ---------------------------------------------------------------------------
// The chip
// ---------------------------------------------------------------------------

/** The one chip chosen over the list. */
export type ContactChip =
  | "all"
  | "favorites"
  | { source: "rave" | number }
  | { network: string }
  | { group: string };

const CHIP_KEY = "rave-contacts-filter";
// The two rows' keys before there was one (read once, then dropped).
const OLD_SOURCE_KEY = "rave-contacts-source";
const OLD_GROUP_KEY = "rave-contacts-group";

/** A chip as stored: `favorites`, `rave`, `book:<id>`, `net:<network>`, `group:<id>`. */
export function chipKey(chip: ContactChip): string {
  if (chip === "all" || chip === "favorites") return chip;
  if ("source" in chip) return chip.source === "rave" ? "rave" : `book:${chip.source}`;
  if ("network" in chip) return `net:${chip.network}`;
  return `group:${chip.group}`;
}

/** A stored chip, `all` for nothing or what is not one. */
export function parseChipKey(v: string | null | undefined): ContactChip {
  if (!v) return "all";
  if (v === "favorites") return "favorites";
  if (v === "rave") return { source: "rave" };
  if (v.startsWith("book:")) {
    const id = Number(v.slice(5));
    return Number.isInteger(id) && v.length > 5 ? { source: id } : "all";
  }
  if (v.startsWith("net:") && v.length > 4) return { network: v.slice(4) };
  if (v.startsWith("group:") && v.length > 6) return { group: v.slice(6) };
  return "all";
}

/**
 * The chip chosen on this device (`all` when none, or storage is off). A
 * choice of the two old rows carries over once: the group row's (Favourites
 * or a group) before the source row's.
 */
export function readContactChip(): ContactChip {
  try {
    const v = localStorage.getItem(CHIP_KEY);
    if (v !== null) return parseChipKey(v);
    const oldGroup = localStorage.getItem(OLD_GROUP_KEY);
    const oldSource = localStorage.getItem(OLD_SOURCE_KEY);
    if (oldGroup === null && oldSource === null) return "all";
    const fromGroup = parseChipKey(oldGroup);
    const chip = fromGroup !== "all" ? fromGroup : parseChipKey(oldSource);
    localStorage.removeItem(OLD_GROUP_KEY);
    localStorage.removeItem(OLD_SOURCE_KEY);
    storeContactChip(chip);
    return chip;
  } catch {
    return "all";
  }
}

export function storeContactChip(chip: ContactChip) {
  try {
    // "all" is kept too, so the old keys are not read again.
    localStorage.setItem(CHIP_KEY, chipKey(chip));
  } catch {
    // Storage off (private window): the choice lasts this visit only.
  }
}

export function sameChip(a: ContactChip, b: ContactChip): boolean {
  return chipKey(a) === chipKey(b);
}

// ---------------------------------------------------------------------------
// The typed filter
// ---------------------------------------------------------------------------

export type ContactFilterOp = "is" | "in" | "network" | "group" | "has";

export interface ContactFilterTerm {
  op: ContactFilterOp;
  value: string;
  negated: boolean;
}

export interface ParsedContactFilter {
  /** Free words, searched as typed (quotes taken off). */
  words: string;
  terms: ContactFilterTerm[];
}

const OPS: Record<string, ContactFilterOp> = {
  is: "is",
  in: "in",
  source: "in",
  network: "network",
  net: "network",
  group: "group",
  has: "has",
};

/** Words, with quoted parts kept whole (`group:"Book club"` is one word). */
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

const unquote = (s: string) => s.replace(/^"|"$/g, "");

export function parseContactFilter(q: string): ParsedContactFilter {
  const free: string[] = [];
  const terms: ContactFilterTerm[] = [];
  for (const w of words(q)) {
    const negated = w.startsWith("-") || w.startsWith("!");
    const bare = negated ? w.slice(1) : w;
    const colon = bare.indexOf(":");
    const op = colon > 0 ? bare.slice(0, colon).toLowerCase() : "";
    const value = colon > 0 ? unquote(bare.slice(colon + 1)) : "";
    if (op in OPS && value) {
      terms.push({ op: OPS[op], value, negated });
      continue;
    }
    free.push(unquote(w));
  }
  return { words: free.join(" "), terms };
}

/** `is:` values and what they mean. */
const IS_ALIASES: Record<string, "favorite"> = {
  favourite: "favorite",
  favorite: "favorite",
  favourites: "favorite",
  favorites: "favorite",
  fav: "favorite",
  starred: "favorite",
  star: "favorite",
};

/** `has:` values and what they mean. */
export const HAS_VALUES = ["phone", "email", "address", "birthday", "notes", "photo", "chat"] as const;
type HasValue = (typeof HAS_VALUES)[number];
const HAS_ALIASES: Record<string, HasValue> = {
  phone: "phone",
  phones: "phone",
  tel: "phone",
  number: "phone",
  email: "email",
  emails: "email",
  mail: "email",
  address: "address",
  addresses: "address",
  birthday: "birthday",
  bday: "birthday",
  notes: "notes",
  note: "notes",
  photo: "photo",
  picture: "photo",
  chat: "chat",
  chats: "chat",
};

/** What filtering needs beyond the contacts: their books, chat networks and groups. */
export interface ContactFilterContext {
  books: ContactBook[];
  groups: ContactGroup[];
  /** Contact id → the chat networks of the people linked to it (absent: none linked). */
  networks: Map<string, Set<string>>;
  /** Group id → its members' ids (absent: not loaded yet, so nobody). */
  members: Map<string, Set<string>>;
}

const filled = (s: string | null | undefined) => !!s && s.trim() !== "";

function has(c: Contact, value: string, ctx: ContactFilterContext): boolean {
  switch (HAS_ALIASES[value.toLowerCase()]) {
    case "phone":
      return (c.phones ?? []).some((p) => filled(p.value));
    case "email":
      return filled(c.email) || (c.emails ?? []).some((e) => filled(e.value));
    case "address":
      return (c.addresses ?? []).some((a) => [a.street, a.postal_code, a.city, a.region, a.country].some(filled));
    case "birthday":
      return filled(c.birthday);
    case "notes":
      return filled(c.notes);
    case "photo":
      return filled(c.photo);
    case "chat":
      return ctx.networks.has(c.id);
    default:
      // An unknown value keeps nothing (a typo shows "no contacts", not everyone).
      return false;
  }
}

/** The books an `in:` names: by kind (`google`), name, account or both ("Work · Nextcloud"). */
function booksNamed(v: string, books: ContactBook[]): Set<number> {
  return new Set(
    books
      .filter((b) => (v === "google" && b.kind === "google") || [b.name, b.account, bookLabel(b)].some((s) => fold(s).includes(v)))
      .map((b) => b.id),
  );
}

/** The groups a `group:` names: those of that very name, else those whose name has it. */
export function groupsNamed(value: string, groups: ContactGroup[]): ContactGroup[] {
  const v = fold(value);
  const exact = groups.filter((g) => fold(g.name) === v);
  return exact.length > 0 ? exact : groups.filter((g) => fold(g.name).includes(v));
}

/** A term holds for a contact, or a person (contacts linked as one) when it holds for any of them. */
function matchesTerm(c: Contact, t: ContactFilterTerm, ctx: ContactFilterContext): boolean {
  return [c, ...(c.linked ?? [])].some((m) => matchesTermOne(m, t, ctx));
}

function matchesTermOne(c: Contact, t: ContactFilterTerm, ctx: ContactFilterContext): boolean {
  const v = fold(t.value);
  switch (t.op) {
    case "is":
      return IS_ALIASES[v] === "favorite" && c.is_favorite;
    case "in":
      if (v === "rave") return c.book_id == null;
      return c.book_id != null && booksNamed(v, ctx.books).has(c.book_id);
    case "network": {
      const nets = ctx.networks.get(c.id);
      return !!nets && [...nets].some((n) => n !== "" && (n === v || fold(networkName(n)).startsWith(v)));
    }
    case "group":
      return groupsNamed(t.value, ctx.groups).some((g) => ctx.members.get(g.id)?.has(c.id) ?? false);
    case "has":
      return has(c, t.value, ctx);
  }
}

/** Whether a contact is kept by the typed filter (see the module's comment). */
export function matchesContactFilter(row: IndexedContact, p: ParsedContactFilter, ctx: ContactFilterContext): boolean {
  const q = p.words.trim().toLowerCase();
  if (q && !row.haystack.includes(q)) return false;
  const byOp = new Map<string, ContactFilterTerm[]>();
  for (const t of p.terms) {
    if (t.negated) {
      if (matchesTerm(row.contact, t, ctx)) return false;
      continue;
    }
    const key = t.op === "is" || t.op === "has" ? `${t.op}:${t.value.toLowerCase()}` : t.op;
    byOp.set(key, [...(byOp.get(key) ?? []), t]);
  }
  for (const group of byOp.values()) {
    if (!group.some((t) => matchesTerm(row.contact, t, ctx))) return false;
  }
  return true;
}

/** Whether a contact (or a person: any of its contacts) is kept by a chip. */
export function matchesChip(c: Contact, chip: ContactChip, ctx: ContactFilterContext): boolean {
  if (chip === "all") return true;
  if (c.linked?.length) return [c, ...c.linked].some((m) => matchesChip({ ...m, linked: undefined }, chip, ctx));
  if (chip === "favorites") return c.is_favorite;
  if ("source" in chip) return chip.source === "rave" ? c.book_id == null : c.book_id === chip.source;
  if ("network" in chip) return ctx.networks.get(c.id)?.has(chip.network) ?? false;
  return ctx.members.get(chip.group)?.has(c.id) ?? false;
}

/** The rows a chip and the typed filter keep. */
export function applyContactFilter(rows: IndexedContact[], chip: ContactChip, typed: string, ctx: ContactFilterContext): IndexedContact[] {
  const p = parseContactFilter(typed);
  if (chip === "all" && !p.words.trim() && p.terms.length === 0) return rows;
  return rows.filter((r) => matchesChip(r.contact, chip, ctx) && matchesContactFilter(r, p, ctx));
}

/** The groups whose members a chip and a typed filter need. */
export function groupsNeeded(chip: ContactChip, typed: string, groups: ContactGroup[]): string[] {
  const ids = new Set<string>();
  if (typeof chip === "object" && "group" in chip) ids.add(chip.group);
  for (const t of parseContactFilter(typed).terms) {
    if (t.op === "group") for (const g of groupsNamed(t.value, groups)) ids.add(g.id);
  }
  return [...ids];
}

/** The help: operator, example (put in the field on a click) and its description's key in contacts.filterTip. */
export type ContactFilterTipKey = "favorite" | "in" | "network" | "group" | "has" | "negate";

export const CONTACT_FILTER_TIPS: { operator: string; example: string; desc: ContactFilterTipKey; chat?: boolean }[] = [
  { operator: "is:favourite", example: "is:favourite", desc: "favorite" },
  { operator: "in:", example: "in:google", desc: "in" },
  { operator: "network:", example: "network:whatsapp", desc: "network", chat: true },
  { operator: "group:", example: 'group:"Book club"', desc: "group" },
  { operator: "has:", example: "has:phone", desc: "has" },
  { operator: "-operator:", example: "-has:email", desc: "negate" },
];
