import type { QueryClient } from "@tanstack/react-query";
import { useUiStore, type OpenedBy } from "@/stores/useUiStore";

/**
 * Milliseconds to wait before an opened message is marked read, or null for
 * never (only the Mark as read action, or the U key, marks it then).
 *
 * `setting` is the account's mark_read_delay: 0 = when opened, 1-60 = after
 * that many seconds, -1 = never. "When opened" marks a message picked on
 * purpose (a click, a tap, Enter, a search hit, a link) read at once. Only a
 * message reached by stepping through the list on a computer (`openedBy`
 * "step": j/k, the arrows, the next one after a delete or archive) keeps a
 * short dwell, so the messages passed on the way stay unread; on phones there
 * is no stepping, so it is always at once.
 */
export function markReadDelayMs(setting: number, isMobile: boolean, openedBy: OpenedBy = "open"): number | null {
  if (setting < 0) return null;
  if (setting === 0) return isMobile || openedBy === "open" ? 0 : 1500;
  return setting * 1000;
}

export function applyConversationView(queryClient: QueryClient, on: boolean): void {
  const { conversationView, setConversationView } = useUiStore.getState();
  if (conversationView === on) return;
  setConversationView(on);
  void queryClient.resetQueries({ queryKey: ["messages"] });
}
