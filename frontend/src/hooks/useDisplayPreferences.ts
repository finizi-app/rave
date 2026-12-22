"use client";

import { useSyncExternalStore } from "react";
import { useQuery, useMutation, useQueryClient } from "@tanstack/react-query";
import { apiGet, apiPut } from "@/lib/api";
import { useServerCapability } from "@/hooks/usePgp";
import type { AnimationMode } from "@/lib/motion/config";
import type { AfterDelete, ReadingPanePosition } from "@/stores/useUiStore";
import type { ReaderSwipeAction, SwipeAction } from "@/lib/swipe";
import { parseShortcutOverrides, type ShortcutPresetId } from "@/lib/shortcuts/presets";
import { withShortcutChange, type ShortcutChange } from "@/lib/shortcuts/customize";
import type { ChatLayoutPref, ChatMediaRetention } from "@/lib/chat";
import type { TextContrast } from "@/lib/palette";

/** Settings → Appearance → Reading pane buttons. */
export type ReadingPaneButtons = "auto" | "text" | "icons";

export interface DisplayPreferences {
  density: "compact" | "comfortable";
  theme: "light" | "dark" | "system";
  language: string;
  compose_format: "html" | "text";
  animation_mode?: AnimationMode | null;
  deep_index: boolean;
  updated_at: string;
  mobile_nav_style?: string | null;
  mobile_nav_tabs?: string | null;
  mobile_compose?: string | null;
  /** What swiping a message row right / left does on a phone (lib/swipe.ts). */
  swipe_right?: SwipeAction;
  swipe_left?: SwipeAction;
  /** The same for an opened message: back to the list, previous or next message. */
  reader_swipe_right?: ReaderSwipeAction;
  reader_swipe_left?: ReaderSwipeAction;
  /** Seconds to wait before actually sending (0 = send immediately). */
  undo_send_delay: number;
  /** How dates are written: the browser's way or ISO (2026-12-03 14:00). */
  date_format?: "browser" | "iso";
  /** Colour palette (lib/palette.ts) and the custom palette's accent and tone. */
  palette?: string;
  custom_accent?: string;
  custom_tint?: string;
  /** Text contrast: "standard", or "high" (AAA 7:1 for all text meant to be read, any palette). */
  text_contrast?: TextContrast;
  /** Layout: where the reading pane sits, conversations in the list, and
   *  when an opened message is marked read (0 = when opened, -1 = never). */
  reading_pane?: ReadingPanePosition;
  conversation_view?: boolean;
  mark_read_delay?: number;
  /** The mail sidebar: every folder, or only folders with unread mail, pinned ones and the open one. */
  folder_view?: "all" | "unread_pinned";
  /** Full IMAP paths of the folders pinned in the "unread_pinned" view. */
  pinned_folders?: string[];
  /** The archive folder's years in the folder tree (on unless switched off). */
  archive_by_year?: boolean;
  /** The inbox's mail per connected account under it in the folder tree (on unless switched off). */
  inbox_by_account?: boolean;
  /** Account colour dots on message rows where the inbox mixes accounts (on unless switched off). */
  account_dots?: boolean;
  /** The dot colour of the mailbox's own mail (lib/accountColours.ts): "auto" (default), "none" or a colour. */
  mailbox_colour?: string;
  /** Automatic email theme, light-designed mail in the dark app theme: dim (default), invert or show. */
  light_emails_dark?: "dim" | "invert" | "show";
  /** Keyboard shortcut set: gmail (default), outlook, thunderbird or off. */
  keyboard_shortcuts?: ShortcutPresetId;
  /** The user's own keys per set: set → action → keys ([] = no key). Sets without changes are left out. */
  keyboard_shortcut_overrides?: Record<string, Record<string, string[]>>;
  /** Quick filter chips shown above the list (lib/quickFilters.ts): null = all, "" = none, else a comma list. */
  quick_filters?: string | null;
  /** Where sender images come from (lib/senderImages.ts): a comma list, "" = none. */
  sender_images?: string;
  /** Sender circles in the message list: phones (default on), wider layouts (default off). */
  list_avatars_phone?: boolean;
  list_avatars_wide?: boolean;
  /** After Delete or Junk in the reader: open the next message (default) or return to the list. */
  after_delete?: AfterDelete;
  /** Text on the reading pane's buttons: the three reply buttons (auto, default), all, or none. */
  reading_pane_buttons?: ReadingPaneButtons;
  /** Chat message layout: per network (auto, default), bubbles or compact. */
  chat_layout?: ChatLayoutPref;
  /** Days chat media stay in the server's cache after last opened ("30", "90" default, "365") or "forever". */
  chat_media_retention?: ChatMediaRetention;
  /** The people in a chat see that the user is typing (default on). */
  chat_send_typing?: boolean;
  chat_status_updates?: boolean;
  /** Task lists whose tasks the calendar leaves out (none by default, so new lists show). */
  calendar_hidden_task_lists?: number[];
  /** Calendars and task lists hidden from the calendar view with its quick list (none by default). */
  calendar_quick_hidden?: string[];
}

/** The stored own keys after one change (what the server does with it). */
function shortcutOverridesAfter(
  stored: DisplayPreferences["keyboard_shortcut_overrides"],
  change: ShortcutChange,
): Record<string, Record<string, string[]>> {
  return withShortcutChange(parseShortcutOverrides(stored), change) as Record<string, Record<string, string[]>>;
}

/** One task list to show in the calendar or hide from it; other lists are left as they are. */
export interface CalendarTaskListChoice {
  id: number;
  shown: boolean;
}

export interface CalendarQuickChoice {
  /** A quick-list key: `rave`, `google:<account>:<calendar>`, `cal:<calendar>`, `tasks:<list>`. */
  key: string;
  shown: boolean;
}

/** The calendars hidden in the quick list after one is shown or hidden (the server's order: appended). */
export function withCalendarQuick(hidden: readonly string[] | undefined, { key, shown }: CalendarQuickChoice): string[] {
  const rest = (hidden ?? []).filter((h) => h !== key);
  return shown ? rest : [...rest, key];
}

/** The hidden task lists after one list is shown or hidden. */
export function withCalendarTaskList(hidden: readonly number[] | undefined, { id, shown }: CalendarTaskListChoice): number[] {
  const rest = (hidden ?? []).filter((h) => h !== id);
  return shown ? rest : [...rest, id].sort((a, b) => a - b);
}

interface UpdateDisplayPreferences {
  density?: "compact" | "comfortable";
  theme?: "light" | "dark" | "system";
  language?: string;
  compose_format?: "html" | "text";
  animation_mode?: AnimationMode | null;
  deep_index?: boolean;
  mobile_nav_style?: string | null;
  mobile_nav_tabs?: string | null;
  mobile_compose?: string | null;
  swipe_right?: SwipeAction;
  swipe_left?: SwipeAction;
  reader_swipe_right?: ReaderSwipeAction;
  reader_swipe_left?: ReaderSwipeAction;
  undo_send_delay?: number;
  date_format?: "browser" | "iso";
  palette?: string;
  custom_accent?: string;
  custom_tint?: string;
  text_contrast?: TextContrast;
  reading_pane?: ReadingPanePosition;
  conversation_view?: boolean;
  mark_read_delay?: number;
  /** The mail sidebar: every folder, or only folders with unread mail, pinned ones and the open one. */
  folder_view?: "all" | "unread_pinned";
  /** Pins or unpins one folder (by full IMAP path); other pins are left as they are. */
  folder_pin?: { name: string; pinned: boolean };
  /** The archive folder's years in the folder tree (on unless switched off). */
  archive_by_year?: boolean;
  /** The inbox's mail per connected account under it in the folder tree (on unless switched off). */
  inbox_by_account?: boolean;
  /** Account colour dots on message rows where the inbox mixes accounts (on unless switched off). */
  account_dots?: boolean;
  /** The dot colour of the mailbox's own mail (lib/accountColours.ts): "auto" (default), "none" or a colour. */
  mailbox_colour?: string;
  /** Automatic email theme, light-designed mail in the dark app theme: dim (default), invert or show. */
  light_emails_dark?: "dim" | "invert" | "show";
  keyboard_shortcuts?: ShortcutPresetId;
  /** Changes one set's keys; other sets and actions are left as they are. */
  shortcut_overrides?: ShortcutChange;
  /** null goes back to the default (all chips). */
  quick_filters?: string | null;
  sender_images?: string;
  list_avatars_phone?: boolean;
  list_avatars_wide?: boolean;
  after_delete?: AfterDelete;
  reading_pane_buttons?: ReadingPaneButtons;
  chat_layout?: ChatLayoutPref;
  chat_media_retention?: ChatMediaRetention;
  chat_send_typing?: boolean;
  chat_status_updates?: boolean;
  calendar_task_list?: CalendarTaskListChoice;
  /** Shows or hides one calendar in the calendar's quick list. */
  calendar_quick?: CalendarQuickChoice;
  /** Replaces the calendars hidden in the quick list ([] shows all). */
  calendar_quick_hidden?: string[];
}

/** Tabs shown next to Mail on phones until the user chooses (Settings › Mobile). */
export const DEFAULT_MOBILE_NAV_TABS = ["calendar"];

/** Safely parse the mobile_nav_tabs JSON array. Never set (null): the default tabs. Malformed input returns []. */
export function parseMobileNavTabs(raw: string | null | undefined): string[] {
  if (raw == null) return [...DEFAULT_MOBILE_NAV_TABS];
  try {
    return JSON.parse(raw);
  } catch {
    return [];
  }
}

/**
 * The products a phone's bottom bar can hold besides Mail (and Chat), in the
 * order they come when the user has not ordered them. A new product added
 * here shows up in Settings → Mobile, the bar and its More sheet.
 */
export const MOBILE_TAB_PRODUCTS = ["calendar", "contacts", "tasks", "files", "notes", "search", "compose"] as const;
export type MobileTabProduct = (typeof MOBILE_TAB_PRODUCTS)[number];

/** The most tabs a phone's bar holds; with more, its last place is More and the rest go in More's sheet. */
export const MAX_BAR_TABS = 5;

/**
 * The most tabs the bar holds at a width: a phone's 5, more on a wide screen
 * that still has the bar (an unfolded phone, a small tablet), where five
 * tabs would leave most of the bar empty.
 */
export function barTabsFor(width: number): number {
  return width >= 840 ? 8 : width >= 600 ? 7 : MAX_BAR_TABS;
}

const subscribeWidth = (callback: () => void) => {
  window.addEventListener("resize", callback);
  return () => window.removeEventListener("resize", callback);
};

/** The most tabs the bar holds on this screen, kept up to date on resize and rotation. */
export function useMaxBarTabs(): number {
  return useSyncExternalStore(
    subscribeWidth,
    () => barTabsFor(window.innerWidth),
    () => MAX_BAR_TABS,
  );
}

/**
 * The optional tabs the user chose, in the bar's order. Choices saved before
 * tabs could be ordered (no "mail" at the start) keep the products' order;
 * once ordered, the array starts with "mail" and lists the rest in order.
 * Compose is a tab when `compose` is on (Settings → Mobile, mobile_compose),
 * at its place in an ordered list, otherwise last. Files only with `files`,
 * Notes only with `notes`.
 */
export function orderedMobileTabs(
  raw: string | null | undefined,
  { compose, files, notes = false }: { compose: boolean; files: boolean; notes?: boolean },
): MobileTabProduct[] {
  const parsed: unknown = parseMobileNavTabs(raw);
  const list = Array.isArray(parsed) ? parsed.filter((t): t is string => typeof t === "string") : [];
  const known = (t: string): t is MobileTabProduct => (MOBILE_TAB_PRODUCTS as readonly string[]).includes(t);
  const ordered = list[0] === "mail";
  const chosen: MobileTabProduct[] = ordered
    ? [...new Set(list.slice(1).filter(known))]
    : MOBILE_TAB_PRODUCTS.filter((t) => list.includes(t));
  const at = chosen.indexOf("compose");
  const out = chosen.filter((t) => t !== "compose" && (t !== "files" || files) && (t !== "notes" || notes));
  if (compose) {
    // At its place among the tabs kept (Files or Notes may have dropped out before it).
    const before = at < 0 ? out.length : chosen.slice(0, at).filter((t) => out.includes(t)).length;
    out.splice(before, 0, "compose");
  }
  return out;
}

/** mobile_nav_tabs for the optional tabs in this order (an ordered list starts with "mail"). */
export function serializeMobileTabs(tabs: readonly string[]): string {
  return JSON.stringify(["mail", ...tabs]);
}

/**
 * In the public demo every visitor shares one account, so display choices
 * (theme, density, language, shortcut set, ...) stay in this browser instead
 * of changing the demo for everyone; the server's values are the start.
 */
const DEMO_KEY = "rave-demo-display";

function demoOverrides(): Partial<DisplayPreferences> {
  try {
    return JSON.parse(localStorage.getItem(DEMO_KEY) ?? "{}") as Partial<DisplayPreferences>;
  } catch {
    return {};
  }
}

export function useDisplayPreferences() {
  const demo = useServerCapability("demo", false);
  return useQuery({
    queryKey: ["display-preferences"],
    queryFn: () => apiGet<DisplayPreferences>("/settings/display"),
    // Applied on read, so it holds also when the demo capability arrives
    // after the preferences.
    select: demo ? (prefs: DisplayPreferences) => ({ ...prefs, ...demoOverrides() }) : undefined,
  });
}

export function useUpdateDisplayPreferences() {
  const queryClient = useQueryClient();
  const demo = useServerCapability("demo", false);
  return useMutation({
    scope: { id: "display-preferences" },
    mutationFn: async (data: UpdateDisplayPreferences) => {
      const current = queryClient.getQueryData<DisplayPreferences>(["display-preferences"]);
      if (demo && current) {
        try {
          const { folder_pin, calendar_task_list, calendar_quick, shortcut_overrides, ...rest } = data;
          const overrides = { ...demoOverrides(), ...(rest as Partial<DisplayPreferences>) };
          if (folder_pin) {
            const pins = new Set(overrides.pinned_folders ?? current.pinned_folders);
            if (folder_pin.pinned) pins.add(folder_pin.name);
            else pins.delete(folder_pin.name);
            overrides.pinned_folders = [...pins];
          }
          if (calendar_task_list) {
            overrides.calendar_hidden_task_lists = withCalendarTaskList(
              overrides.calendar_hidden_task_lists ?? current.calendar_hidden_task_lists,
              calendar_task_list,
            );
          }
          if (calendar_quick) {
            overrides.calendar_quick_hidden = withCalendarQuick(overrides.calendar_quick_hidden ?? current.calendar_quick_hidden, calendar_quick);
          }
          if (shortcut_overrides) {
            overrides.keyboard_shortcut_overrides = shortcutOverridesAfter(
              overrides.keyboard_shortcut_overrides ?? current.keyboard_shortcut_overrides,
              shortcut_overrides,
            );
          }
          localStorage.setItem(DEMO_KEY, JSON.stringify(overrides));
        } catch {
          // Storage blocked: nothing to keep the choice in.
        }
        // The server's values stay as they are; a new object re-runs `select`.
        return { ...current };
      }
      return apiPut<DisplayPreferences>(
        "/settings/display",
        data as Record<string, unknown>,
      );
    },
    // A list or calendar shown or hidden in the calendar, and a changed key, follow at once.
    onMutate: (data) => {
      const choice = data.calendar_task_list;
      const quick = data.calendar_quick;
      const quickAll = data.calendar_quick_hidden;
      const keys = data.shortcut_overrides;
      if (demo || (!choice && !quick && !quickAll && !keys)) return;
      queryClient.setQueryData<DisplayPreferences>(["display-preferences"], (prev) => {
        if (!prev) return prev;
        let next = prev;
        if (choice) next = { ...next, calendar_hidden_task_lists: withCalendarTaskList(next.calendar_hidden_task_lists, choice) };
        if (quickAll) next = { ...next, calendar_quick_hidden: [...quickAll] };
        if (quick) next = { ...next, calendar_quick_hidden: withCalendarQuick(next.calendar_quick_hidden, quick) };
        if (keys) next = { ...next, keyboard_shortcut_overrides: shortcutOverridesAfter(next.keyboard_shortcut_overrides, keys) };
        return next;
      });
    },
    onError: (_err, data) => {
      if (data.calendar_task_list || data.calendar_quick || data.calendar_quick_hidden || data.shortcut_overrides) {
        void queryClient.invalidateQueries({ queryKey: ["display-preferences"] });
      }
    },
    onSuccess: (result) => {
      queryClient.setQueryData(["display-preferences"], result);
    },
  });
}
