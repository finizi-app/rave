"use client";

import { useEffect } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { useDisplayPreferences } from "@/hooks/useDisplayPreferences";
import { useSenderImageSettings } from "@/hooks/useSenderImage";
import { useRelaySenderSettings } from "@/hooks/useRelaySenders";
import { useMailSourceSettings } from "@/hooks/useMailSources";
import { resolveMotionConfig } from "@/lib/motion/config";
import { clearThemeTransitionArtifacts } from "@/lib/motion/theme-spread";
import { useUiStore } from "@/stores/useUiStore";
import type { ThemeMode } from "@/stores/useUiStore";
import { getDateFormat, setDateFormat } from "@/lib/dateLocale";
import { applyPalette, type PaletteId, type TextContrast, type Tint } from "@/lib/palette";
import { applyConversationView } from "@/lib/layoutPrefs";
import { getI18nState, setLanguagePref } from "@/lib/i18n/runtime";
import { isLanguagePref } from "@/lib/i18n/languages";
import { DEFAULT_SHORTCUT_PRESET, isShortcutPreset, parseShortcutOverrides } from "@/lib/shortcuts/presets";

function applyTheme(theme: ThemeMode) {
  const root = document.documentElement;
  if (theme === "dark") {
    root.classList.add("dark");
  } else if (theme === "light") {
    root.classList.remove("dark");
  } else {
    const prefersDark = window.matchMedia("(prefers-color-scheme: dark)").matches;
    root.classList.toggle("dark", prefersDark);
  }
}

const THEME_STORAGE_KEY = "rav-theme";

export function PreferencesLoader() {
  const { data } = useDisplayPreferences();
  const setDensity = useUiStore((s) => s.setDensity);
  const setTheme = useUiStore((s) => s.setTheme);
  const setComposeFormat = useUiStore((s) => s.setComposeFormat);
  const setAnimationModeState = useUiStore((s) => s.setAnimationModeState);
  const theme = useUiStore((s) => s.theme);
  const queryClient = useQueryClient();
  // Sender images: the sources and the server's part, once for every circle.
  useSenderImageSettings();
  // Relay senders the server found in the mail (a person's letter, the service as a badge).
  useRelaySenderSettings();
  // Which account inbox mail belongs to (with the inbox's per-account entries off).
  useMailSourceSettings();

  useEffect(() => {
    clearThemeTransitionArtifacts();
  }, []);

  // The date format is a setting of the account; this device follows it.
  // Dates are formatted as they are drawn, so a change means one reload.
  useEffect(() => {
    const wanted = data?.date_format;
    if (!wanted || wanted === getDateFormat()) return;
    setDateFormat(wanted);
    window.location.reload();
  }, [data?.date_format]);

  // The account's language ("auto" follows the browser). Applied in place;
  // this device remembers it so the next load starts in it.
  const language = data?.language;
  useEffect(() => {
    if (!language) return;
    const pref = isLanguagePref(language) ? language : "auto";
    if (pref !== getI18nState().pref) void setLanguagePref(pref);
  }, [language]);

  // The account's colour palette and text contrast (it follows light/dark on its own).
  useEffect(() => {
    if (!data) return;
    applyPalette({
      palette: (data.palette ?? "rave") as PaletteId,
      accent: data.custom_accent ?? "#d9772b",
      tint: (data.custom_tint ?? "warm") as Tint,
      contrast: (data.text_contrast === "high" ? "high" : "standard") as TextContrast,
    });
  }, [data, data?.palette, data?.custom_accent, data?.custom_tint, data?.text_contrast]);

  // Layout: reading pane position, conversations, mark-read delay.
  const readingPane = data?.reading_pane;
  const conversationView = data?.conversation_view;
  const markReadDelay = data?.mark_read_delay;
  useEffect(() => {
    if (readingPane) useUiStore.getState().setReadingPane(readingPane);
  }, [readingPane]);
  useEffect(() => {
    if (conversationView !== undefined) applyConversationView(queryClient, conversationView);
  }, [conversationView, queryClient]);
  useEffect(() => {
    if (markReadDelay !== undefined) useUiStore.getState().setMarkReadDelay(markReadDelay);
  }, [markReadDelay]);

  // After Delete or Junk: the next message or the list.
  const afterDelete = data?.after_delete;
  useEffect(() => {
    useUiStore.getState().setAfterDelete(afterDelete === "list" ? "list" : "next");
  }, [afterDelete]);

  // Sender circles in the message list (phones on, wider layouts off by default).
  const listAvatarsPhone = data?.list_avatars_phone;
  const listAvatarsWide = data?.list_avatars_wide;
  useEffect(() => {
    if (listAvatarsPhone === undefined && listAvatarsWide === undefined) return;
    useUiStore.getState().setListAvatars(listAvatarsPhone !== false, listAvatarsWide === true);
  }, [listAvatarsPhone, listAvatarsWide]);

  // The keyboard shortcut set follows the account to every device.
  const shortcutPreset = data?.keyboard_shortcuts;
  useEffect(() => {
    if (shortcutPreset === undefined) return;
    useUiStore.getState().setShortcutPreset(isShortcutPreset(shortcutPreset) ? shortcutPreset : DEFAULT_SHORTCUT_PRESET);
  }, [shortcutPreset]);
  // And the user's own keys on top of each set.
  const shortcutOverrides = data?.keyboard_shortcut_overrides;
  useEffect(() => {
    if (shortcutOverrides === undefined) return;
    useUiStore.getState().setShortcutOverrides(parseShortcutOverrides(shortcutOverrides));
  }, [shortcutOverrides]);

  useEffect(() => {
    if (!data) return;
    setDensity(data.density);
    setTheme(data.theme);
    if (data.compose_format) setComposeFormat(data.compose_format);
    const prefersReducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    const motionConfig = resolveMotionConfig(
      data.animation_mode ?? null,
      prefersReducedMotion,
    );
    setAnimationModeState({
      storedMode: motionConfig.storedMode,
      effectiveMode: motionConfig.effectiveMode,
    });
    localStorage.setItem(THEME_STORAGE_KEY, data.theme);
  }, [data, setDensity, setTheme, setComposeFormat, setAnimationModeState]);

  useEffect(() => {
    applyTheme(theme);

    if (theme !== "system") return;
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    const handler = () => applyTheme("system");
    mq.addEventListener("change", handler);
    return () => mq.removeEventListener("change", handler);
  }, [theme]);

  return null;
}
