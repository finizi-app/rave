import { describe, expect, it } from "vitest";
import {
  applyChatFilter,
  chatSearchText,
  combinedFilter,
  filterNetwork,
  filterRoom,
  networkLogins,
  parseChatFilter,
} from "@/lib/chatFilter";
import type { ChatRoom } from "@/types/chat";

const NOW = 1_800_000_000_000;
const room = (over: Partial<ChatRoom>): ChatRoom => ({
  id: "!x",
  name: "X",
  network: null,
  is_group: false,
  direct: true,
  unread: 0,
  notifications: 0,
  ts: NOW,
  last: null,
  avatar: null,
  ...over,
});

const ROOMS: ChatRoom[] = [
  room({ id: "!anna", name: "Anna Berg", network: "whatsapp", unread: 2, logins: ["whatsapp:46700000001"] }),
  room({ id: "!work", name: "Work team", network: "whatsapp", is_group: true, direct: false, logins: ["whatsapp:46700000002"] }),
  room({ id: "!both", name: "Neighbours", network: "whatsapp", is_group: true, direct: false, logins: ["whatsapp:46700000001", "whatsapp:46700000002"] }),
  room({ id: "!carl", name: "Carl", network: "signal", notify: "off" }),
  room({ id: "!dev", name: "Developers", network: null, is_group: true, direct: false, snoozed_until: NOW + 60_000, low_priority: true }),
  room({ id: "!ext", name: "Matrix HQ", network: null, is_group: true, direct: false, account: "external", homeserver: "matrix.example.org" }),
];

const LOGINS = new Map([
  ["whatsapp:46700000001", "+46 70 000 00 01 (Private)"],
  ["whatsapp:46700000002", "Work phone"],
]);
const ids = (typed: string, chip: Parameters<typeof applyChatFilter>[1] = null) =>
  applyChatFilter(ROOMS, chip, typed, LOGINS, NOW).map((r) => r.id);

describe("parseChatFilter", () => {
  it("splits free words, list filters and search operators", () => {
    const p = parseChatFilter('anna network:WhatsApp -is:muted in:"Work team" from:bob has:file 10:30');
    expect(p.words).toBe("anna 10:30");
    expect(p.terms).toEqual([
      { op: "network", value: "WhatsApp", negated: false },
      { op: "is", value: "muted", negated: true },
      { op: "in", value: "Work team", negated: false },
    ]);
    expect(p.searchOps).toEqual(["from:bob", "has:file"]);
    expect(chatSearchText(p)).toBe("anna 10:30 from:bob has:file");
  });

  it("keeps a word with an unknown operator as text", () => {
    expect(parseChatFilter("foo:bar").words).toBe("foo:bar");
    expect(parseChatFilter("is:").words).toBe("is:");
  });
});

describe("applyChatFilter", () => {
  it("filters by name as before", () => {
    expect(ids("anna")).toEqual(["!anna"]);
    expect(ids("BERG")).toEqual(["!anna"]);
  });

  it("filters by network, the same operator twice meaning either", () => {
    expect(ids("network:signal")).toEqual(["!carl"]);
    expect(ids("net:whatsapp net:signal")).toEqual(["!anna", "!work", "!both", "!carl"]);
    expect(ids("network:matrix")).toEqual(["!dev", "!ext"]);
    expect(ids("-network:whatsapp")).toEqual(["!carl", "!dev", "!ext"]);
  });

  it("filters by account: a login's name or number, or the external account", () => {
    expect(ids("account:work")).toEqual(["!work", "!both"]);
    expect(ids('account:"Private"')).toEqual(["!anna", "!both"]);
    expect(ids("account:46700000001")).toEqual(["!anna", "!both"]);
    expect(ids("account:external")).toEqual(["!ext"]);
    expect(ids("account:matrix.example")).toEqual(["!ext"]);
  });

  it("filters by is:, every is: having to hold", () => {
    expect(ids("is:unread")).toEqual(["!anna"]);
    expect(ids("is:group")).toEqual(["!work", "!both", "!dev", "!ext"]);
    expect(ids("is:dm")).toEqual(["!anna", "!carl"]);
    expect(ids("is:muted")).toEqual(["!carl", "!dev"]);
    expect(ids("is:snoozed")).toEqual(["!dev"]);
    expect(ids("is:lowpriority")).toEqual(["!dev"]);
    expect(ids("is:group is:muted")).toEqual(["!dev"]);
    expect(ids("is:group -is:muted")).toEqual(["!work", "!both", "!ext"]);
    expect(ids("is:nonsense")).toEqual([]);
  });

  it("filters by in: and ignores search-only operators for the list", () => {
    expect(ids("in:team")).toEqual(["!work"]);
    expect(ids("from:anna has:file")).toHaveLength(ROOMS.length);
  });

  it("combines with the chips, a login chip included", () => {
    expect(ids("is:unread", "net:whatsapp")).toEqual(["!anna"]);
    expect(ids("", "login:whatsapp:46700000002")).toEqual(["!work", "!both"]);
    expect(ids("", "people")).toEqual(["!anna", "!carl"]);
  });
});

describe("helpers", () => {
  it("writes a chip as filter text for saving", () => {
    expect(combinedFilter("people", " anna ")).toBe("is:dm anna");
    expect(combinedFilter("net:signal", "")).toBe("network:signal");
    expect(combinedFilter("login:whatsapp:46700000002", "is:unread")).toBe("account:whatsapp:46700000002 is:unread");
    expect(combinedFilter(null, "")).toBe("");
    // What a chip is saved as keeps the same chats.
    expect(ids(combinedFilter("login:whatsapp:46700000002", ""))).toEqual(ids("", "login:whatsapp:46700000002"));
  });

  it("finds the network and the chat for the message search", () => {
    expect(filterNetwork(parseChatFilter("network:WhatsApp hi"))).toBe("whatsapp");
    expect(filterNetwork(parseChatFilter("network:whatsapp network:signal"))).toBeUndefined();
    expect(filterRoom(parseChatFilter('in:"anna berg" hi'), ROOMS)).toBe("!anna");
    expect(filterRoom(parseChatFilter("in:team"), ROOMS)).toBe("!work");
    expect(filterRoom(parseChatFilter("in:e"), ROOMS)).toBeUndefined();
  });

  it("gives a network's logins only when it has several", () => {
    const bridges = [
      { id: "whatsapp", network: "whatsapp", logins: [{ id: "a", name: "Private", mute_key: "whatsapp:46700000001" }, { id: "b", name: "Work", mute_key: "WhatsApp:46700000002" }] },
      { id: "signal", network: "signal", logins: [{ id: "c", name: "Me" }] },
    ];
    expect(networkLogins(bridges, "whatsapp")).toEqual([
      { key: "whatsapp:46700000001", name: "Private" },
      { key: "whatsapp:46700000002", name: "Work" },
    ]);
    expect(networkLogins(bridges, "signal")).toEqual([]);
    expect(networkLogins(undefined, "whatsapp")).toEqual([]);
  });
});

describe("chat list: finding a chat by name", () => {
  it("finds names in look-alike letters as the letters they look like", () => {
    const rooms = [room({ id: "!t", name: "ʇoɯɐs [-]", network: "slack" }), room({ id: "!o", name: "Other" })];
    expect(applyChatFilter(rooms, null, "tomas").map((r) => r.id)).toEqual(["!t"]);
  });

  it("finds the user's own chat on a network by the login's name too, whatever their name there", () => {
    const logins = new Map([["slack:t0team-u0alex", "acme - alex@example.com"]]);
    const own = room({ id: "!own", name: "ꖾꗍꖦ (you)", network: "slack", own_chat: true, logins: ["slack:t0team-u0alex"] });
    const other = room({ id: "!sam", name: "Sam Reed", network: "slack", logins: ["slack:t0team-u0alex"] });
    expect(applyChatFilter([own, other], null, "alex", logins).map((r) => r.id)).toEqual(["!own"]);
    expect(applyChatFilter([own, other], null, "acme", logins).map((r) => r.id)).toEqual(["!own"]);
    // Not the user's own chat: only its own title counts.
    expect(applyChatFilter([own, other], null, "sam", logins).map((r) => r.id)).toEqual(["!sam"]);
  });
});
