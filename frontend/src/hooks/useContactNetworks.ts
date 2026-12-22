"use client";

import { useMemo } from "react";
import { useChatConnected, useChatRooms } from "@/hooks/useChat";
import { useChatLinks } from "@/hooks/useChatLinks";
import { roomNetwork } from "@/lib/chat";
import type { ChatLink, ChatRoom } from "@/types/chat";

/** "Unknown": a person linked to a contact without a direct chat in the list (no network to name). */
export const NO_NETWORK = "";

/**
 * Contact id → the chat networks of the people linked to it: each link's
 * person (GET /chat/links) and the network of the direct chat with them (the
 * room list's `partner` and `network`, as Contacts → Duplicates names a
 * person's network). A person with no direct chat in the list still counts
 * (`has:chat`) under NO_NETWORK.
 */
export function contactNetworks(links: ChatLink[] | undefined, rooms: ChatRoom[] | undefined): Map<string, Set<string>> {
  const out = new Map<string, Set<string>>();
  if (!links?.length) return out;
  const byPerson = new Map<string, Set<string>>();
  for (const r of rooms ?? []) {
    if (r.is_group || !r.partner) continue;
    const set = byPerson.get(r.partner) ?? new Set<string>();
    set.add(roomNetwork(r));
    byPerson.set(r.partner, set);
  }
  for (const l of links) {
    const set = out.get(l.contact_id) ?? new Set<string>();
    const nets = byPerson.get(l.user_id);
    if (nets) nets.forEach((n) => set.add(n));
    else set.add(NO_NETWORK);
    out.set(l.contact_id, set);
  }
  return out;
}

/**
 * The chat networks of each contact, for the contacts list's network chips
 * and filters; empty while chat is off. The room list is the one the Chat
 * icon's unread count already keeps (no extra request while chat is on).
 */
export function useContactNetworks(): Map<string, Set<string>> {
  const on = useChatConnected();
  const { data: links } = useChatLinks(on);
  const { data: rooms } = useChatRooms(on);
  return useMemo(() => (on ? contactNetworks(links, rooms?.rooms) : new Map<string, Set<string>>()), [on, links, rooms]);
}
