"use client";

import { useCallback, type KeyboardEvent } from "react";
import { eventMatchesAny } from "@/lib/shortcuts/engine";
import { currentShortcutBindings } from "@/lib/shortcuts/useShortcutBindings";

/**
 * The compose window's own keys, for its onKeyDown: Send is the key in use
 * for it (Ctrl/⌘+Enter in every set unless the user changed it; none when
 * shortcuts are off), and Ctrl/⌘+S saves the draft.
 */
export function useComposeKeys({ onSend, onSave }: { onSend: () => void; onSave: () => void }) {
  return useCallback(
    (e: KeyboardEvent) => {
      if (eventMatchesAny(currentShortcutBindings().send, e.nativeEvent)) {
        e.preventDefault();
        onSend();
      }
      if ((e.metaKey || e.ctrlKey) && e.key === "s") {
        e.preventDefault();
        onSave();
      }
    },
    [onSend, onSave],
  );
}
