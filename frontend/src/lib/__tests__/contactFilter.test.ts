import { beforeEach, describe, expect, it } from "vitest";
import { indexContacts } from "@/hooks/useAllContacts";
import { contactNetworks, NO_NETWORK } from "@/hooks/useContactNetworks";
import {
  applyContactFilter,
  chipKey,
  groupsNeeded,
  parseChipKey,
  parseContactFilter,
  readContactChip,
  storeContactChip,
  type ContactChip,
  type ContactFilterContext,
} from "@/lib/contactFilter";
import type { Contact, ContactBook, ContactGroup } from "@/types/contact";
import type { ChatLink, ChatRoom } from "@/types/chat";

function contact(id: string, name: string, extra: Partial<Contact> = {}): Contact {
  return {
    id,
    email: `${id}@example.com`,
    name,
    company: "",
    notes: "",
    is_favorite: false,
    last_contacted: null,
    contact_count: 0,
    source: "manual",
    created_at: "",
    updated_at: "",
    ...extra,
  };
}

const books: ContactBook[] = [
  { id: 1, name: "Work", account: "Nextcloud", can_write: true, kind: "carddav" },
  { id: 2, name: "Contacts", account: "me@example.com", can_write: false, kind: "google" },
];
const groups: ContactGroup[] = [
  { id: "g1", name: "Book club", member_count: 1, created_at: "", updated_at: "" },
  { id: "g2", name: "Book club extra", member_count: 1, created_at: "", updated_at: "" },
  { id: "g3", name: "Family", member_count: 2, created_at: "", updated_at: "" },
];

const rows = indexContacts([
  contact("a", "Anna Andersson", {
    is_favorite: true,
    phones: [{ value: "+46 70 1", types: [] }],
    birthday: "--04-12",
    addresses: [{ street: "Storgatan 1", city: "Uppsala", region: "", postal_code: "", country: "", types: [] }],
  }),
  contact("b", "Bertil Berg", { book_id: 2, source: "google", notes: "Met at the fair", photo: "1" }),
  contact("c", "Cecilia Carlsson", { email: "", book_id: 1, source: "carddav", emails: [{ value: "cc@example.com", types: [] }] }),
  contact("d", "David Dahl", { email: "", company: "Acme" }),
]);

const ctx: ContactFilterContext = {
  books,
  groups,
  networks: new Map([
    ["a", new Set(["whatsapp"])],
    ["b", new Set(["gmessages", "signal"])],
    ["d", new Set([NO_NETWORK])],
  ]),
  members: new Map([
    ["g1", new Set(["b"])],
    ["g2", new Set(["c"])],
    ["g3", new Set(["a", "d"])],
  ]),
};

const ids = (typed: string, chip: ContactChip = "all") => applyContactFilter(rows, chip, typed, ctx).map((r) => r.contact.id);

describe("parseContactFilter", () => {
  it("splits operators from words; quotes keep spaces; - and ! leave out", () => {
    expect(parseContactFilter('anna group:"Book club" -has:email !is:starred net:wa "two words" x:y')).toEqual({
      words: "anna two words x:y",
      terms: [
        { op: "group", value: "Book club", negated: false },
        { op: "has", value: "email", negated: true },
        { op: "is", value: "starred", negated: true },
        { op: "network", value: "wa", negated: false },
      ],
    });
  });

  it("takes an operator without a value as a word", () => {
    expect(parseContactFilter("has: in:")).toEqual({ words: "has: in:", terms: [] });
  });

  it("reads operator names in any case", () => {
    expect(parseContactFilter("IS:Favourite").terms).toEqual([{ op: "is", value: "Favourite", negated: false }]);
  });
});

describe("applyContactFilter", () => {
  it("keeps everyone without a chip or anything typed", () => {
    expect(ids("")).toEqual(["a", "b", "c", "d"]);
  });

  it("searches words in names, company, phones, addresses and notes", () => {
    expect(ids("acme")).toEqual(["d"]);
    expect(ids("uppsala")).toEqual(["a"]);
    expect(ids("fair")).toEqual(["b"]);
    expect(ids("+46 70")).toEqual(["a"]);
  });

  it("is:favourite and its spellings", () => {
    for (const v of ["favourite", "favorite", "starred", "STARRED"]) expect(ids(`is:${v}`), v).toEqual(["a"]);
    expect(ids("is:nonsense")).toEqual([]);
    expect(ids("-is:starred")).toEqual(["b", "c", "d"]);
  });

  it("in: by Rave, Google, a book's name or account", () => {
    expect(ids("in:rave")).toEqual(["a", "d"]);
    expect(ids("in:google")).toEqual(["b"]);
    expect(ids("in:work")).toEqual(["c"]);
    expect(ids("in:nextcloud")).toEqual(["c"]);
    expect(ids('in:"Work · Nextcloud"')).toEqual(["c"]);
    // The same operator twice: either.
    expect(ids("in:rave in:google")).toEqual(["a", "b", "d"]);
    expect(ids("in:nowhere")).toEqual([]);
  });

  it("network: by id or name; a link without a known network only counts for has:chat", () => {
    expect(ids("network:whatsapp")).toEqual(["a"]);
    expect(ids("net:google")).toEqual(["b"]);
    expect(ids("network:signal network:whatsapp")).toEqual(["a", "b"]);
    expect(ids("network:matrix")).toEqual([]);
    expect(ids("has:chat")).toEqual(["a", "b", "d"]);
    expect(ids("-has:chat")).toEqual(["c"]);
  });

  it("group: by exact name first, else by a part of it", () => {
    expect(ids('group:"book club"')).toEqual(["b"]);
    expect(ids("group:extra")).toEqual(["c"]);
    expect(ids("group:book")).toEqual(["b", "c"]);
    expect(ids("group:fam")).toEqual(["a", "d"]);
    expect(ids("group:none")).toEqual([]);
  });

  it("has: each must hold", () => {
    expect(ids("has:phone")).toEqual(["a"]);
    expect(ids("has:email")).toEqual(["a", "b", "c"]);
    expect(ids("has:address")).toEqual(["a"]);
    expect(ids("has:birthday")).toEqual(["a"]);
    expect(ids("has:notes")).toEqual(["b"]);
    expect(ids("has:photo")).toEqual(["b"]);
    expect(ids("has:email has:phone")).toEqual(["a"]);
    expect(ids("has:email -has:photo")).toEqual(["a", "c"]);
    expect(ids("has:typo")).toEqual([]);
  });

  it("combines operators, words and the chip (all must hold)", () => {
    expect(ids("group:family has:email")).toEqual(["a"]);
    expect(ids("group:family dahl")).toEqual(["d"]);
    expect(ids("has:email", "favorites")).toEqual(["a"]);
    expect(ids("", { source: "rave" })).toEqual(["a", "d"]);
    expect(ids("", { source: 1 })).toEqual(["c"]);
    expect(ids("", { network: "signal" })).toEqual(["b"]);
    expect(ids("", { group: "g3" })).toEqual(["a", "d"]);
    expect(ids("has:phone", { group: "g3" })).toEqual(["a"]);
    // A group whose members have not come yet: nobody, until they do.
    expect(ids("", { group: "g9" })).toEqual([]);
  });
});

describe("groupsNeeded", () => {
  it("names the chip's group and those group: names", () => {
    expect(groupsNeeded({ group: "g3" }, "group:book anna", groups)).toEqual(["g3", "g1", "g2"]);
    expect(groupsNeeded("all", "-group:family", groups)).toEqual(["g3"]);
    expect(groupsNeeded("favorites", "anna", groups)).toEqual([]);
  });
});

describe("the chip on this device", () => {
  beforeEach(() => localStorage.clear());

  it("round-trips every kind", () => {
    const all: ContactChip[] = ["all", "favorites", { source: "rave" }, { source: 3 }, { network: "whatsapp" }, { group: "g1" }];
    for (const c of all) expect(parseChipKey(chipKey(c))).toEqual(c);
    for (const junk of ["", "book:", "book:x", "net:", "group:", "nonsense"]) expect(parseChipKey(junk), junk).toBe("all");
  });

  it("is stored, All too, so the old keys are not read again", () => {
    storeContactChip({ network: "signal" });
    expect(readContactChip()).toEqual({ network: "signal" });
    storeContactChip("all");
    localStorage.setItem("rave-contacts-group", "favorites");
    expect(readContactChip()).toBe("all");
  });

  it("carries the old rows' choice over once, the group row first", () => {
    localStorage.setItem("rave-contacts-source", "book:2");
    localStorage.setItem("rave-contacts-group", "group:g1");
    expect(readContactChip()).toEqual({ group: "g1" });
    expect(localStorage.getItem("rave-contacts-filter")).toBe("group:g1");
    expect(localStorage.getItem("rave-contacts-source")).toBeNull();
    localStorage.clear();
    localStorage.setItem("rave-contacts-source", "book:2");
    expect(readContactChip()).toEqual({ source: 2 });
  });
});

describe("contactNetworks", () => {
  const room = (id: string, partner: string | null, network: string | null, is_group = false) =>
    ({ id, partner, network, is_group }) as unknown as ChatRoom;
  const link = (user_id: string, contact_id: string): ChatLink => ({ user_id, contact_id, name: "", email: "" });

  it("names each linked person's network from their direct chats", () => {
    const m = contactNetworks(
      [link("@wa_1:example.com", "a"), link("@sig_1:example.com", "a"), link("@x:example.org", "b"), link("@gone:example.com", "c")],
      [
        room("!1", "@wa_1:example.com", "whatsapp"),
        room("!2", "@sig_1:example.com", "signal"),
        room("!3", "@x:example.org", null),
        // A group with them says nothing about one person.
        room("!4", "@gone:example.com", "telegram", true),
      ],
    );
    expect(m.get("a")).toEqual(new Set(["whatsapp", "signal"]));
    expect(m.get("b")).toEqual(new Set(["matrix"]));
    expect(m.get("c")).toEqual(new Set([NO_NETWORK]));
    expect(m.has("d")).toBe(false);
  });

  it("is empty without links", () => {
    expect(contactNetworks(undefined, [room("!1", "@a:example.com", "whatsapp")]).size).toBe(0);
  });
});
