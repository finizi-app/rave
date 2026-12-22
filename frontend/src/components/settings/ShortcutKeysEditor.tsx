"use client";

import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { Plus, RotateCcw, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { confirmDialog } from "@/components/shared/ConfirmDialog";
import { ShortcutKeys } from "@/components/shared/ShortcutKeys";
import { useUpdateDisplayPreferences } from "@/hooks/useDisplayPreferences";
import { useTranslations } from "@/lib/i18n";
import { SEQUENCE_TIMEOUT_MS, bindingText, isMacPlatform } from "@/lib/shortcuts/engine";
import {
  MAX_KEYS_PER_ACTION,
  canStartSequence,
  chordFromEvent,
  isReservedKey,
  planKeys,
  withKey,
  withShortcutChange,
  type ShortcutChange,
} from "@/lib/shortcuts/customize";
import { SHORTCUT_GROUPS, presetBindings, resolveBindings, type ShortcutAction, type ShortcutPresetId } from "@/lib/shortcuts/presets";
import { cn } from "@/lib/utils";
import { useUiStore } from "@/stores/useUiStore";
import { SettingsRow } from "./SettingsUi";

/**
 * Listens for the new key while it has the focus: a key with Ctrl, ⌘ or Alt
 * is taken at once; a plain one waits a moment for a second key (a sequence
 * such as G then I). Esc, Tab or a click elsewhere cancels. Keys the browser
 * or the system keeps are refused here (lib/shortcuts/customize.ts).
 */
function KeyRecorder({
  label,
  mac,
  onKey,
  onCancel,
}: {
  label: string;
  mac: boolean;
  onKey: (binding: string) => void;
  onCancel: () => void;
}) {
  const t = useTranslations("shortcuts.custom");
  const ts = useTranslations("shortcuts");
  const ref = useRef<HTMLButtonElement>(null);
  const [first, setFirst] = useState<string | null>(null);
  const [reserved, setReserved] = useState<string | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const done = useRef(false);

  useEffect(() => {
    ref.current?.focus();
    return () => clearTimeout(timer.current);
  }, []);

  const finish = (binding: string | null) => {
    if (done.current) return;
    done.current = true;
    clearTimeout(timer.current);
    if (binding) onKey(binding);
    else onCancel();
  };

  const onKeyDown = (e: KeyboardEvent<HTMLButtonElement>) => {
    // Tab moves on (and so cancels, see onBlur).
    if (e.key === "Tab" && !e.ctrlKey && !e.metaKey && !e.altKey) return;
    // The page's own shortcuts and the button's Enter/Space stay out of it.
    e.preventDefault();
    e.stopPropagation();
    if (e.key === "Escape") return finish(null);
    const chord = chordFromEvent(e.nativeEvent, mac);
    if (!chord) return;
    if (isReservedKey(chord, mac)) {
      setReserved(chord);
      return;
    }
    setReserved(null);
    if (first) return finish(`${first} ${chord}`);
    if (!canStartSequence(chord)) return finish(chord);
    setFirst(chord);
    timer.current = setTimeout(() => finish(chord), SEQUENCE_TIMEOUT_MS);
  };

  return (
    <span className="inline-flex flex-col items-start gap-1">
      <button
        ref={ref}
        type="button"
        aria-label={label}
        aria-describedby={reserved ? "shortcut-recorder-reserved" : undefined}
        data-shortcut-recorder=""
        onKeyDown={onKeyDown}
        onBlur={() => finish(null)}
        className="inline-flex min-h-7 items-center gap-1 rounded-md border border-primary bg-primary/10 px-2 py-0.5 text-xs text-primary outline-none ring-2 ring-primary/40"
      >
        {first ? (
          <>
            <ShortcutKeys binding={first} mac={mac} then={ts("then")} />
            <span>{t("waitingForSecond")}</span>
          </>
        ) : (
          t("pressKey")
        )}
      </button>
      {reserved && (
        <span id="shortcut-recorder-reserved" role="alert" className="text-xs text-destructive">
          {t("reserved", { key: bindingText(reserved, mac) })}
        </span>
      )}
    </span>
  );
}

const keyButton =
  "inline-flex items-center rounded-md p-1 text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring";

/**
 * Settings → Reading → Your own keys (issue #39): every action of the set
 * in use with its keys. Click a key to record a new one in its place, × to
 * take it away, + to add one, ↺ to give the action the set's keys again. A
 * key another action has is moved only after the user says so. Changes are
 * saved with the account, for this set only.
 */
export function ShortcutKeysEditor({ preset }: { preset: Exclude<ShortcutPresetId, "off"> }) {
  const t = useTranslations("shortcuts.custom");
  const ts = useTranslations("shortcuts");
  const tc = useTranslations("common");
  const updatePrefs = useUpdateDisplayPreferences();
  const mac = useMemo(() => isMacPlatform(), []);
  const overrides = useUiStore((s) => s.shortcutOverrides[preset]);
  const bindings = useMemo(() => resolveBindings(preset, overrides), [preset, overrides]);
  const defaults = presetBindings(preset);
  const changedCount = Object.keys(overrides ?? {}).length;
  const [open, setOpen] = useState(false);
  const [recording, setRecording] = useState<{ action: ShortcutAction; replacing: string | null } | null>(null);
  const setName = ts(`presets.${preset}`);
  const actionName = (a: ShortcutAction) => ts(`actions.${a}`);

  const save = (change: ShortcutChange) => {
    // At once on this device; saved with the account for the others.
    const ui = useUiStore.getState();
    ui.setShortcutOverrides(withShortcutChange(ui.shortcutOverrides, change));
    updatePrefs.mutate({ shortcut_overrides: change });
  };

  /** Gives an action these keys, asking first when that takes keys from other actions. */
  const propose = async (action: ShortcutAction, keys: readonly string[]) => {
    const plan = planKeys(preset, overrides, action, keys, mac);
    if (plan.conflicts.length > 0) {
      const taken = [...new Set(plan.conflicts.map((c) => c.binding))].map((b) => bindingText(b, mac)).join(", ");
      const from = [...new Set(plan.conflicts.map((c) => actionName(c.action)))].join(", ");
      const ok = await confirmDialog({
        title: t("conflictTitle"),
        message: t("conflict", { keys: taken, actions: from, action: actionName(action) }),
        confirmLabel: t("moveKey"),
      });
      if (!ok) return;
    }
    save(plan.change);
  };

  const recorded = (action: ShortcutAction, replacing: string | null, binding: string) => {
    setRecording(null);
    void propose(action, withKey(bindings[action], binding, replacing, mac));
  };

  const resetAll = async () => {
    const ok = await confirmDialog({ message: t("resetAllConfirm", { name: setName }), confirmLabel: t("resetAll") });
    if (ok) save({ preset, reset: true });
  };

  return (
    <div>
      <SettingsRow
        id="setting-shortcut-keys"
        label={t("title")}
        description={
          <>
            {t("description", { name: setName })}
            {changedCount > 0 && <span className="ml-1 font-medium text-foreground">{t("changedCount", { count: changedCount })}</span>}
          </>
        }
      >
        <div className="flex flex-wrap items-center gap-2">
          {changedCount > 0 && (
            <Button variant="ghost" size="sm" onClick={() => void resetAll()}>
              <RotateCcw className="size-4" /> {t("resetAll")}
            </Button>
          )}
          <Button variant="outline" size="sm" aria-expanded={open} aria-controls="shortcut-keys-list" onClick={() => setOpen((o) => !o)}>
            {open ? tc("hide") : t("customize")}
          </Button>
        </div>
      </SettingsRow>
      {open && (
        <div id="shortcut-keys-list" className="-mt-2 space-y-4 px-4 pb-4" data-testid="shortcut-keys-editor">
          <p className="text-xs text-muted-foreground">{t("howTo")}</p>
          {SHORTCUT_GROUPS.map((g) => (
            <section key={g.id} aria-labelledby={`shortcut-edit-group-${g.id}`}>
              <h4 id={`shortcut-edit-group-${g.id}`} className="mb-1 text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                {ts(`groups.${g.id}`)}
              </h4>
              <ul className="divide-y divide-border/60">
                {g.actions.map((action) => {
                  const keys = bindings[action] ?? [];
                  const changed = overrides?.[action] !== undefined;
                  const name = actionName(action);
                  const recordingHere = recording?.action === action;
                  return (
                    <li key={action} data-shortcut-edit={action} className="flex flex-wrap items-center justify-between gap-x-4 gap-y-1 py-1.5">
                      <span className="min-w-40 flex-1 text-sm">
                        {name}
                        {changed && <span className="ml-2 text-xs text-primary">{t("changed")}</span>}
                      </span>
                      <span className="flex flex-wrap items-center justify-end gap-1">
                        {keys.length === 0 && !recordingHere && <span className="text-xs text-muted-foreground">{t("noKey")}</span>}
                        {keys.map((b) =>
                          recordingHere && recording.replacing === b ? (
                            <KeyRecorder
                              key={b}
                              mac={mac}
                              label={t("recordFor", { action: name })}
                              onKey={(nb) => recorded(action, b, nb)}
                              onCancel={() => setRecording(null)}
                            />
                          ) : (
                            <span key={b} className="inline-flex items-center rounded-md">
                              <button
                                type="button"
                                className={cn(keyButton, "px-0.5")}
                                aria-label={t("changeKey", { key: bindingText(b, mac), action: name })}
                                title={t("changeKey", { key: bindingText(b, mac), action: name })}
                                onClick={() => setRecording({ action, replacing: b })}
                              >
                                <ShortcutKeys binding={b} mac={mac} then={ts("then")} />
                              </button>
                              <button
                                type="button"
                                className={keyButton}
                                aria-label={t("removeKey", { key: bindingText(b, mac), action: name })}
                                title={t("removeKey", { key: bindingText(b, mac), action: name })}
                                onClick={() => void propose(action, keys.filter((k) => k !== b))}
                              >
                                <X className="size-3.5" />
                              </button>
                            </span>
                          ),
                        )}
                        {recordingHere && recording.replacing === null && (
                          <KeyRecorder
                            mac={mac}
                            label={t("recordFor", { action: name })}
                            onKey={(nb) => recorded(action, null, nb)}
                            onCancel={() => setRecording(null)}
                          />
                        )}
                        {keys.length < MAX_KEYS_PER_ACTION && !recordingHere && (
                          <button
                            type="button"
                            className={keyButton}
                            aria-label={t("addKey", { action: name })}
                            title={t("addKey", { action: name })}
                            onClick={() => setRecording({ action, replacing: null })}
                          >
                            <Plus className="size-4" />
                          </button>
                        )}
                        {changed && (
                          <button
                            type="button"
                            className={keyButton}
                            aria-label={t("resetAction", { action: name, name: setName })}
                            title={t("resetAction", { action: name, name: setName })}
                            onClick={() => void propose(action, defaults[action] ?? [])}
                          >
                            <RotateCcw className="size-4" />
                          </button>
                        )}
                      </span>
                    </li>
                  );
                })}
              </ul>
            </section>
          ))}
        </div>
      )}
    </div>
  );
}
