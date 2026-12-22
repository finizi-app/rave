"use client";

import { useState } from "react";
import { Check, Loader2, Pencil, Plus, Trash2 } from "lucide-react";
import { toast } from "sonner";
import dynamic from "next/dynamic";
import {
  useCreateTemplate,
  useDeleteTemplate,
  useTemplates,
  useUpdateTemplate,
  type Template,
} from "@/hooks/useTemplates";
import { cn } from "@/lib/utils";
import { Button } from "@/components/ui/button";
import { useTranslations } from "@/lib/i18n";
import { SettingsLoading, SettingsPage, SettingsSection, fieldLabelClass, inputClass } from "./SettingsUi";
import { confirmDialog } from "@/components/shared/ConfirmDialog";

const RichTextEditor = dynamic(
  () => import("@/components/mail/RichTextEditor").then((mod) => mod.RichTextEditor),
  { ssr: false },
);

/** Images in a template are kept in it as data, like signature images. */
const imageAsDataUrl = (file: File): Promise<string | null> =>
  new Promise((resolve) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result as string);
    reader.onerror = () => resolve(null);
    reader.readAsDataURL(file);
  });

interface TemplateForm {
  name: string;
  subject: string;
  body_html: string;
}

const emptyForm: TemplateForm = { name: "", subject: "", body_html: "" };


function TemplateEditor({
  initial,
  onSave,
  onCancel,
  saving,
}: {
  initial: TemplateForm;
  onSave: (form: TemplateForm) => void;
  onCancel: () => void;
  saving: boolean;
}) {
  const [form, setForm] = useState<TemplateForm>(initial);
  const t = useTranslations("settings.templates");
  const tc = useTranslations("common");

  return (
    <div className="space-y-4 rounded-lg border border-border bg-accent/30 p-4">
      <div className="grid gap-4 sm:grid-cols-2">
        <div>
          <label htmlFor="template-name" className={fieldLabelClass}>
            {t("name")}
          </label>
          <input
            id="template-name"
            value={form.name}
            maxLength={100}
            onChange={(e) => setForm({ ...form, name: e.target.value })}
            className={inputClass}
            placeholder={t("namePlaceholder")}
          />
        </div>
        <div>
          <label htmlFor="template-subject" className={fieldLabelClass}>
            {t("subject")}
          </label>
          <input
            id="template-subject"
            value={form.subject}
            maxLength={500}
            onChange={(e) => setForm({ ...form, subject: e.target.value })}
            className={inputClass}
            placeholder={t("subjectPlaceholder")}
          />
        </div>
      </div>
      <div>
        <label className={fieldLabelClass}>{t("text")}</label>
        <div className="rounded-md border border-border bg-background">
          <RichTextEditor
            content={form.body_html}
            onChange={(html) => setForm((f) => ({ ...f, body_html: html }))}
            onImageUpload={imageAsDataUrl}
            placeholder={t("bodyPlaceholder")}
            compact
          />
        </div>
        <p className="mt-1 text-xs text-muted-foreground">
          {t.rich("placeholdersHint", {
            name: () => <code>{"{name}"}</code>,
            firstName: () => <code>{"{first_name}"}</code>,
          })}
        </p>
      </div>
      <div className="flex items-center gap-2">
        <button
          type="button"
          onClick={() => onSave(form)}
          disabled={saving || !form.name.trim()}
          className={cn(
            "inline-flex items-center gap-1.5 rounded-lg px-4 py-2 text-sm font-medium transition-colors",
            "bg-primary text-primary-foreground hover:bg-primary/90",
            "disabled:cursor-not-allowed disabled:opacity-50",
          )}
        >
          {saving ? <Loader2 className="size-4 animate-spin" /> : <Check className="size-4" />}
          {tc("save")}
        </button>
        <button
          type="button"
          onClick={onCancel}
          className="rounded-lg px-4 py-2 text-sm text-muted-foreground hover:bg-accent hover:text-foreground"
        >
          {tc("cancel")}
        </button>
      </div>
    </div>
  );
}

/** Settings → Templates: the canned replies offered by the compose editor. */
export function TemplateSettings() {
  const { data: templates, isLoading } = useTemplates();
  const createTemplate = useCreateTemplate();
  const updateTemplate = useUpdateTemplate();
  const deleteTemplate = useDeleteTemplate();
  const [adding, setAdding] = useState(false);
  const [editingId, setEditingId] = useState<number | null>(null);
  const t = useTranslations("settings.templates");
  const tc = useTranslations("common");

  const create = (form: TemplateForm) =>
    createTemplate.mutate(
      { name: form.name, subject: form.subject, body_html: form.body_html },
      {
        onSuccess: () => {
          toast.success(t("created"));
          setAdding(false);
        },
        onError: (e) => toast.error(t("createFailed", { error: e.message })),
      },
    );

  const update = (id: number, form: TemplateForm) =>
    updateTemplate.mutate(
      { id, name: form.name, subject: form.subject, body_html: form.body_html },
      {
        onSuccess: () => {
          toast.success(t("updated"));
          setEditingId(null);
        },
        onError: (e) => toast.error(t("updateFailed", { error: e.message })),
      },
    );

  const remove = async (tpl: Template) => {
    if (!(await confirmDialog({ message: t("confirmDelete", { name: tpl.name }), confirmLabel: tc("delete"), destructive: true }))) return;
    deleteTemplate.mutate(tpl.id, {
      onSuccess: () => toast.success(t("deleted")),
      onError: (e) => toast.error(t("deleteFailed", { error: e.message })),
    });
  };

  if (isLoading) return <SettingsLoading label={t("loading")} />;

  return (
    <SettingsPage
      title={t("title")}
      description={t("description")}
      actions={
        !adding && (
          <Button variant="outline" size="sm" onClick={() => setAdding(true)}>
            <Plus className="size-4" />
            {t("add")}
          </Button>
        )
      }
    >
      {adding && (
        <TemplateEditor initial={emptyForm} onSave={create} onCancel={() => setAdding(false)} saving={createTemplate.isPending} />
      )}

      <SettingsSection id="setting-templates" title={t("section")}>
        {!adding && templates?.length === 0 && (
          <p className="p-4 text-sm text-muted-foreground">
            {t("empty")}
          </p>
        )}
        {templates?.map((tpl) =>
          editingId === tpl.id ? (
            <div key={tpl.id} className="p-4">
              <TemplateEditor
                initial={{ name: tpl.name, subject: tpl.subject, body_html: tpl.body_html }}
                onSave={(form) => update(tpl.id, form)}
                onCancel={() => setEditingId(null)}
                saving={updateTemplate.isPending}
              />
            </div>
          ) : (
            <div key={tpl.id} className="flex items-center justify-between gap-3 p-4">
              <div className="min-w-0">
                <div className="truncate text-sm font-medium">{tpl.name}</div>
                {tpl.subject && <p className="mt-0.5 truncate text-xs text-muted-foreground">{t("subjectLine", { subject: tpl.subject })}</p>}
              </div>
              <div className="flex shrink-0 items-center gap-1">
                <button
                  type="button"
                  onClick={() => setEditingId(tpl.id)}
                  className="rounded-md p-1.5 text-muted-foreground hover:bg-accent hover:text-foreground"
                  title={tc("edit")}
                  aria-label={t("editItem", { name: tpl.name })}
                >
                  <Pencil className="size-4" />
                </button>
                <button
                  type="button"
                  onClick={() => void remove(tpl)}
                  className="rounded-md p-1.5 text-muted-foreground hover:bg-accent hover:text-destructive"
                  title={tc("delete")}
                  aria-label={t("deleteItem", { name: tpl.name })}
                >
                  <Trash2 className="size-4" />
                </button>
              </div>
            </div>
          ),
        )}
      </SettingsSection>
    </SettingsPage>
  );
}
