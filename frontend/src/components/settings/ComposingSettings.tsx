"use client";

import { useState } from "react";
import { Code2, FileText, Maximize2, PanelRight, SquareStack } from "lucide-react";
import { useDisplayPreferences } from "@/hooks/useDisplayPreferences";
import { getComposePlacement, setComposePlacement, type ComposePlacement } from "@/lib/composePlacement";
import { getImageSizePref, setImageSizePref, type ImageSize } from "@/lib/imageResize";
import { useUiStore } from "@/stores/useUiStore";
import { useTranslations } from "@/lib/i18n";
import { ResetButton, SegmentedControl, SettingsLoading, SettingsPage, SettingsRow, SettingsSection } from "./SettingsUi";
import { useSavePrefs } from "./useSavePrefs";

/** Settings → Composing: writing and sending messages. */
export function ComposingSettings() {
  const { data: prefs, isLoading } = useDisplayPreferences();
  const save = useSavePrefs();
  const t = useTranslations("settings.composing");
  const tc = useTranslations("common");
  const setComposeFormat = useUiStore((s) => s.setComposeFormat);
  const [imageSize, setImageSize] = useState<ImageSize | "ask">(() => getImageSizePref());
  const [composeIn, setComposeIn] = useState<ComposePlacement>(() => getComposePlacement());

  const changeFormat = (compose_format: "html" | "text") => {
    setComposeFormat(compose_format);
    save({ compose_format });
  };

  const changeImageSize = (v: ImageSize | "ask") => {
    setImageSizePref(v);
    setImageSize(v);
  };

  const changeComposeIn = (v: ComposePlacement) => {
    setComposePlacement(v);
    setComposeIn(v);
  };

  const reset = () => {
    setComposeFormat("html");
    changeImageSize("ask");
    changeComposeIn("window");
    save({ compose_format: "html", undo_send_delay: 5 });
  };

  if (isLoading) return <SettingsLoading label={t("loading")} />;
  if (!prefs) return null;

  return (
    <SettingsPage title={t("title")} description={t("description")}>
      <SettingsSection title={t("writing")}>
        <SettingsRow id="setting-compose-format" label={t("composeFormat")} description={t("composeFormatDescription")}>
          <SegmentedControl
            ariaLabel={t("composeFormat")}
            value={prefs.compose_format}
            options={[
              { value: "html", label: t("html"), icon: <Code2 className="size-3.5" /> },
              { value: "text", label: t("plainText"), icon: <FileText className="size-3.5" /> },
            ]}
            onChange={changeFormat}
          />
        </SettingsRow>
        <SettingsRow
          id="setting-compose-in"
          className="max-md:hidden"
          label={t("composeIn")}
          description={t("composeInDescription")}
        >
          <SegmentedControl<ComposePlacement>
            ariaLabel={t("composeIn")}
            value={composeIn}
            options={[
              { value: "window", label: t("composeInWindow"), icon: <SquareStack className="size-3.5" /> },
              { value: "full", label: t("composeInFull"), icon: <Maximize2 className="size-3.5" /> },
              { value: "pane", label: t("composeInPane"), icon: <PanelRight className="size-3.5" /> },
            ]}
            onChange={changeComposeIn}
          />
        </SettingsRow>
        <SettingsRow id="setting-inserted-images" label={t("insertedImages")} description={t("insertedImagesDescription")}>
          <SegmentedControl<ImageSize | "ask">
            ariaLabel={t("insertedImages")}
            value={imageSize}
            options={[
              { value: "ask", label: t("imageAsk") },
              { value: "small", label: t("imageSmall") },
              { value: "medium", label: t("imageMedium") },
              { value: "large", label: t("imageLarge") },
              { value: "original", label: t("imageOriginal") },
            ]}
            onChange={changeImageSize}
          />
        </SettingsRow>
      </SettingsSection>

      <SettingsSection title={t("sending")}>
        <SettingsRow id="setting-undo-send" label={t("undoSend")} description={t("undoSendDescription")}>
          <SegmentedControl
            ariaLabel={t("undoSend")}
            value={String(prefs.undo_send_delay ?? 5)}
            options={[
              { value: "0", label: tc("none") },
              ...[5, 10, 30].map((s) => ({ value: String(s), label: t("seconds", { count: s }) })),
            ]}
            onChange={(v) => save({ undo_send_delay: Number(v) })}
          />
        </SettingsRow>
      </SettingsSection>

      <ResetButton onClick={reset} />
    </SettingsPage>
  );
}
