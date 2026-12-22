"use client";

import { useState } from "react";
import { Button } from "@/components/ui/button";
import { useContactSettings, useUpdateContactSettings } from "@/hooks/useContactMerge";
import { useTranslations } from "@/lib/i18n";
import { errorMessage } from "@/lib/apiErrors";
import { SettingsPage, SettingsRow, SettingsSection } from "./SettingsUi";

const VALID = /^[1-9][0-9]{0,2}$/;

/**
 * How Rave compares contacts: the default country calling code for phone
 * numbers written without one (070-123 45 67), so that they match the same
 * number written with it when finding duplicates. Guessed from the contacts'
 * numbers unless chosen here.
 */
export function ContactsSettings() {
  const t = useTranslations("settings.contacts");
  const tc = useTranslations("common");
  const { data } = useContactSettings();
  const update = useUpdateContactSettings();
  const chosen = data?.phone_country.chosen ?? null;
  const guessed = data?.phone_country.guessed ?? null;
  // What is typed, until it is saved (the stored choice otherwise).
  const [typed, setTyped] = useState<string | null>(null);
  const value = typed ?? chosen ?? "";
  const code = value.trim().replace(/^\+/, "");
  const valid = code === "" || VALID.test(code);
  const changed = (code || null) !== chosen;

  const save = (next: string | null) =>
    update.mutate(next, {
      onSuccess: () => setTyped(null),
    });

  return (
    <SettingsPage title={t("title")} description={t("description")}>
      <SettingsSection title={t("phones")}>
        <SettingsRow
          id="setting-phone-country"
          label={t("country")}
          description={guessed ? t("countryHint", { code: `+${guessed}` }) : t("countryHintNone")}
        >
          <form
            className="flex items-center gap-2"
            onSubmit={(e) => {
              e.preventDefault();
              if (valid && changed) save(code || null);
            }}
          >
            <span aria-hidden="true" className="text-sm text-muted-foreground">+</span>
            <input
              type="text"
              inputMode="numeric"
              aria-label={t("country")}
              aria-invalid={!valid}
              value={value}
              placeholder={guessed ?? t("placeholder")}
              onChange={(e) => setTyped(e.target.value)}
              className="h-8 w-20 rounded-md border border-input bg-transparent px-2 text-sm outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50 dark:bg-input/30"
            />
            <Button type="submit" size="sm" disabled={!valid || !changed || update.isPending}>
              {tc("save")}
            </Button>
            {chosen && (
              <Button type="button" variant="ghost" size="sm" disabled={update.isPending} onClick={() => save(null)}>
                {t("auto")}
              </Button>
            )}
          </form>
          {!valid && <p className="mt-1 text-xs text-destructive">{t("invalid")}</p>}
          {update.isError && <p className="mt-1 text-xs text-destructive">{errorMessage(update.error)}</p>}
        </SettingsRow>
      </SettingsSection>
    </SettingsPage>
  );
}
