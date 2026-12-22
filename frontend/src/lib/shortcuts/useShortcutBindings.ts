"use client";

import { useMemo } from "react";
import { useUiStore } from "@/stores/useUiStore";
import { bindingText, isMacPlatform } from "./engine";
import { resolveBindings, type ShortcutAction, type ShortcutBindings } from "./presets";

/**
 * The keys in use now: the chosen set with the user's own keys on top. Read
 * when a key is pressed (outside React); everything that handles or shows a
 * shortcut goes through this or the hook below, so they always agree.
 */
export function currentShortcutBindings(): ShortcutBindings {
  const { shortcutPreset, shortcutOverrides } = useUiStore.getState();
  return resolveBindings(shortcutPreset, shortcutOverrides[shortcutPreset]);
}

/** The keys in use now (see currentShortcutBindings), following changes. */
export function useShortcutBindings(): ShortcutBindings {
  const preset = useUiStore((s) => s.shortcutPreset);
  const overrides = useUiStore((s) => s.shortcutOverrides[s.shortcutPreset]);
  return useMemo(() => resolveBindings(preset, overrides), [preset, overrides]);
}

/** The first key of an action as plain text for a tooltip ("B", "Ctrl+Enter"), or null when it has none. */
export function shortcutHint(bindings: ShortcutBindings, action: ShortcutAction, mac = isMacPlatform()): string | null {
  const first = bindings[action]?.[0];
  if (!first) return null;
  return bindingText(first, mac);
}
