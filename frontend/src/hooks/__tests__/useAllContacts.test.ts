import { describe, expect, it } from "vitest";
import { displayName, filterContacts, hasAddress, indexContacts, indexLetter, secondLine, sortContacts } from "@/hooks/useAllContacts";
import type { Contact } from "@/types/contact";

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

describe("indexLetter", () => {
  it("is the first letter, upper case", () => {
    expect(indexLetter("anna")).toBe("A");
    expect(indexLetter("  Bertil")).toBe("B");
  });

  it("keeps Å Ä Ö and files Æ and Ø under Ä and Ö", () => {
    expect(indexLetter("åsa")).toBe("Å");
    expect(indexLetter("Ärla")).toBe("Ä");
    expect(indexLetter("örjan")).toBe("Ö");
    expect(indexLetter("Ærø")).toBe("Ä");
    expect(indexLetter("Øystein")).toBe("Ö");
  });

  it("folds other accents", () => {
    expect(indexLetter("Émile")).toBe("E");
    expect(indexLetter("çedric")).toBe("C");
    expect(indexLetter("Ülla")).toBe("U");
    expect(indexLetter("Ñandú")).toBe("N");
  });

  it("is # for digits, symbols, other scripts and nothing", () => {
    expect(indexLetter("42 Support")).toBe("#");
    expect(indexLetter("@home")).toBe("#");
    expect(indexLetter("Иван")).toBe("#");
    expect(indexLetter("")).toBe("#");
    expect(indexLetter("   ")).toBe("#");
  });
});

describe("sortContacts", () => {
  it("puts # first, then A–Z, then Å Ä Ö, accents with their letter", () => {
    const names = ["Örjan", "Bertil", "Émile", "Ärla", "anna", "Åsa", "42 Support", "Zelda", "Erik", "Øystein", "Ülla", "Ugo"];
    const sorted = sortContacts(names.map((n, i) => contact(`c${i}`, n))).map((c) => c.name);
    expect(sorted).toEqual(["42 Support", "anna", "Bertil", "Émile", "Erik", "Ugo", "Ülla", "Zelda", "Åsa", "Ärla", "Örjan", "Øystein"]);
  });

  it("lists a contact without a name by its address, and numbers in numeric order", () => {
    const list = [contact("x", "", { email: "zorro@example.com" }), contact("y", "Agent 10"), contact("z", "Agent 9")];
    expect(sortContacts(list).map((c) => c.id)).toEqual(["z", "y", "x"]);
  });

  it("keeps each letter's contacts together", () => {
    const letters = indexContacts(["Ülla", "Yvonne", "Urban", "Øyvind", "Östen", "Ödmark"].map((n, i) => contact(`c${i}`, n))).map((r) => r.letter);
    expect(letters).toEqual(["U", "U", "Y", "Ö", "Ö", "Ö"]);
  });
});

describe("filterContacts", () => {
  const rows = indexContacts([
    contact("a", "Anna Andersson", { company: "Acme" }),
    contact("b", "Bertil", { emails: [{ value: "bertil@home.example", types: [] }] }),
    contact("c", "Cecilia", { phones: [{ value: "+46 70 123", types: ["cell"] }] }),
  ]);
  const ids = (q: string) => filterContacts(rows, q).map((r) => r.contact.id);

  it("matches the name, any address, the company and the phones, ignoring case", () => {
    expect(ids("ANDERS")).toEqual(["a"]);
    expect(ids("acme")).toEqual(["a"]);
    expect(ids("home.example")).toEqual(["b"]);
    expect(ids("c@example")).toEqual(["c"]);
    expect(ids("70 123")).toEqual(["c"]);
  });

  it("matches the notes and the postal address", () => {
    const more = indexContacts([
      contact("d", "Dora", { notes: "My wife's sister" }),
      contact("e", "Erik", { addresses: [{ street: "Storgatan 1", city: "Uppsala", region: "", postal_code: "753 20", country: "", types: [] }] }),
    ]);
    const found = (q: string) => filterContacts(more, q).map((r) => r.contact.id);
    expect(found("wife")).toEqual(["d"]);
    expect(found("uppsala")).toEqual(["e"]);
    expect(found("753 20")).toEqual(["e"]);
  });

  it("is everyone for an empty search and no one for no match", () => {
    expect(ids("  ")).toEqual(["a", "b", "c"]);
    expect(ids("nobody")).toEqual([]);
  });
});

describe("contacts without an address", () => {
  const phone = (value: string) => ({ value, types: [] });
  const plumber = contact("p", "The Plumber", { email: "", phones: [phone("+46 8 555")] });
  const firm = contact("f", "", { email: "", company: "Rör AB", phones: [phone("070-1")] });
  const number = contact("x", "", { email: "", phones: [phone(" 070-2 ")] });

  it("are listed by name, then company, then their first phone", () => {
    expect([plumber, firm, number].map(displayName)).toEqual(["The Plumber", "Rör AB", "070-2"]);
    expect(displayName(contact("e", "", { email: "e@example.com", company: "Acme" }))).toBe("e@example.com");
  });

  it("show the phone under the name instead of an address, never twice", () => {
    expect([plumber, firm, number].map(secondLine)).toEqual(["+46 8 555", "070-1", ""]);
    expect(secondLine(contact("a", "Anna"))).toBe("a@example.com");
    expect(secondLine(contact("n", ""))).toBe("");
    expect([plumber, contact("a", "Anna")].map(hasAddress)).toEqual([false, true]);
  });

  it("are sorted and found with the others", () => {
    expect(sortContacts([plumber, number, firm, contact("a", "Anna")]).map((c) => c.id)).toEqual(["x", "a", "f", "p"]);
    expect(indexContacts([firm])[0].letter).toBe("R");
    expect(filterContacts(indexContacts([plumber, firm]), "8 555").map((r) => r.contact.id)).toEqual(["p"]);
  });
});
