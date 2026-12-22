"use client";

import { useState } from "react";
import dynamic from "next/dynamic";
import { Code, Eraser, Type } from "lucide-react";
import { Button } from "@/components/ui/button";
import { sanitizeSignatureHtml, signatureNeedsHtml } from "@/lib/sanitize";
import { useTranslations } from "@/lib/i18n";
import { fieldLabelClass } from "./SettingsUi";

const RichTextEditor = dynamic(() => import("@/components/mail/RichTextEditor").then((mod) => mod.RichTextEditor), {
  ssr: false,
});

const handleSignatureImageUpload = async (file: File): Promise<string | null> =>
  new Promise((resolve) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result as string);
    reader.onerror = () => resolve(null);
    reader.readAsDataURL(file);
  });

/** Whether a signature shows nothing (the visual editor's empty paragraph). */
function isBlank(html: string): boolean {
  const doc = new DOMParser().parseFromString(html, "text/html");
  return !doc.body.textContent?.trim() && !doc.body.querySelector("img");
}

/**
 * A signature: in the visual editor, or as HTML source (Edit HTML). A
 * signature with layout the visual editor would lose (tables, inline styles;
 * pasted from a web page or another mail program) is kept as HTML: it is
 * shown in the preview and edited as source. Pasting such HTML into the
 * visual editor takes it as it is, cleaned. Switching back from the source
 * cleans it (`sanitizeSignatureHtml`), as saving does.
 */
export function SignatureEditor({ value, onChange }: { value: string; onChange: (html: string) => void }) {
  const t = useTranslations("settings.identities");
  const [source, setSource] = useState(false);
  const htmlOnly = !source && signatureNeedsHtml(value);

  // Only a pasted layout (a table, a logo) is taken as HTML; styled text
  // from a web page (a phone number, a name) goes into the editor as text.
  const pasteHtml = (html: string): boolean => {
    const clean = sanitizeSignatureHtml(html);
    if (!/<(table|img)\b/i.test(clean) || !signatureNeedsHtml(clean)) return false;
    onChange(isBlank(value) ? clean : value + clean);
    return true;
  };

  const toggle = () => {
    if (source) onChange(sanitizeSignatureHtml(value));
    setSource(!source);
  };

  return (
    <div>
      <div className="mb-1 flex items-center justify-between gap-2">
        <span className={fieldLabelClass}>{t("signature")}</span>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          className="h-7 px-2 text-xs"
          onClick={toggle}
          aria-pressed={source}
          data-testid="signature-mode"
        >
          {source ? <Type className="size-3.5" /> : <Code className="size-3.5" />}
          {source ? t("visualEditor") : t("editHtml")}
        </Button>
      </div>
      {source ? (
        <div>
          <textarea
            aria-label={t("signatureHtml")}
            data-testid="signature-source"
            value={value}
            onChange={(e) => onChange(e.target.value)}
            spellCheck={false}
            rows={8}
            className="w-full resize-y rounded-md border border-border bg-background px-3 py-2 font-mono text-xs outline-none focus-visible:ring-2 focus-visible:ring-ring"
          />
          <p className="mt-1 text-xs text-muted-foreground">{t("signatureHtmlHint")}</p>
        </div>
      ) : htmlOnly ? (
        <div
          className="flex flex-wrap items-center gap-2 rounded-md border border-dashed border-border bg-background px-3 py-2 text-xs text-muted-foreground"
          data-testid="signature-html-only"
        >
          <span className="min-w-0 flex-1">{t("signatureHtmlOnly")}</span>
          <Button type="button" variant="ghost" size="sm" className="h-7 px-2 text-xs" onClick={() => onChange("")}>
            <Eraser className="size-3.5" />
            {t("clearSignature")}
          </Button>
        </div>
      ) : (
        <div className="rounded-md border border-border bg-background">
          <RichTextEditor
            content={value}
            onChange={onChange}
            onImageUpload={handleSignatureImageUpload}
            onPasteHtml={pasteHtml}
            placeholder={t("signaturePlaceholder")}
            compact
          />
        </div>
      )}
    </div>
  );
}
