"use client";

import { useState, useRef, useEffect, useMemo, useCallback } from "react";
import { AnimatePresence } from "framer-motion";
import { AnimatedDiv } from "@/lib/motion/AnimatedDiv";
import { ChevronRight, Plus, X, Loader2, Settings2 } from "lucide-react";
import { useTags, useCreateTag, useDeleteTag } from "@/hooks/useTags";
import { runningJob, useTagJobs } from "@/hooks/useTagJobs";
import { buildTagTree, flattenTagTree, TAG_COLORS, type TagNode } from "@/lib/tagTree";
import type { Tag } from "@/types/tag";
import { createFadeSlideVariants, createScaleFadeVariants } from "@/lib/motion/variants";
import { useUiStore } from "@/stores/useUiStore";
import { cn } from "@/lib/utils";
import { toast } from "sonner";
import { useTranslations } from "@/lib/i18n";
import { UnreadBadge } from "@/components/mail/UnreadBadge";
import { confirmDialog } from "@/components/shared/ConfirmDialog";

const PRESET_COLORS = TAG_COLORS;

/** Collapsed tag branches in the sidebar (lowercase paths), kept in this browser. */
const COLLAPSED_KEY = "rave.sidebarTagsCollapsed";

function loadCollapsed(): Set<string> {
  try {
    const raw = localStorage.getItem(COLLAPSED_KEY);
    return new Set(raw ? (JSON.parse(raw) as string[]) : []);
  } catch {
    return new Set();
  }
}

function saveCollapsed(paths: Set<string>): void {
  try {
    localStorage.setItem(COLLAPSED_KEY, JSON.stringify([...paths]));
  } catch {
    // Private mode: the tree just opens expanded next time.
  }
}

export function TagSection() {
  const t = useTranslations("folderTree.tags");
  const tc = useTranslations("common");
  const { data, isLoading } = useTags();
  const { data: jobs } = useTagJobs();
  const createTag = useCreateTag();
  const deleteTag = useDeleteTag();
  const activeTagId = useUiStore((s) => s.activeTagId);
  const setActiveTag = useUiStore((s) => s.setActiveTag);
  const setViewMode = useUiStore((s) => s.setViewMode);
  const setSettingsTab = useUiStore((s) => s.setSettingsTab);
  const effectiveAnimationMode = useUiStore((s) => s.effectiveAnimationMode);

  const [isCollapsed, setIsCollapsed] = useState(false);
  const [isCreating, setIsCreating] = useState(false);
  const [showAll, setShowAll] = useState(false);
  const [collapsed, setCollapsed] = useState<Set<string>>(loadCollapsed);
  const [newName, setNewName] = useState("");
  const [newColor, setNewColor] = useState(PRESET_COLORS[5]);
  const inputRef = useRef<HTMLInputElement>(null);
  const sectionMotion = useMemo(() => createFadeSlideVariants(effectiveAnimationMode, "y"), [effectiveAnimationMode]);
  const createFormMotion = useMemo(() => createScaleFadeVariants(effectiveAnimationMode), [effectiveAnimationMode]);

  useEffect(() => {
    if (isCreating) {
      inputRef.current?.focus();
    }
  }, [isCreating]);

  const handleCreate = () => {
    const trimmed = newName.trim();
    if (!trimmed) return;
    createTag.mutate(
      { name: trimmed, color: newColor },
      {
        onSuccess: () => {
          setNewName("");
          setNewColor(PRESET_COLORS[5]);
          setIsCreating(false);
        },
      },
    );
  };

  const toggleBranch = useCallback((path: string) => {
    setCollapsed((prev) => {
      const next = new Set(prev);
      const key = path.toLowerCase();
      if (next.has(key)) next.delete(key);
      else next.add(key);
      saveCollapsed(next);
      return next;
    });
  }, []);

  const openSettings = () => {
    setViewMode("settings");
    setSettingsTab("tags");
  };

  const tags = useMemo(() => data?.tags ?? [], [data]);
  // Tags hidden in Settings → Tags stay out unless "Show all tags" is open;
  // the one being viewed always shows.
  const hiddenCount = tags.filter((tag) => !tag.show_in_sidebar).length;
  const shown = useMemo(
    () => (showAll ? tags : tags.filter((tag) => tag.show_in_sidebar || tag.id === activeTagId)),
    [tags, showAll, activeTagId],
  );
  const rows = useMemo(() => flattenTagTree(buildTagTree(shown), collapsed), [shown, collapsed]);
  const job = runningJob(jobs?.jobs);

  const deleteOne = async (tag: Tag) => {
    // The tag is an IMAP keyword: deleting it takes it off all its
    // messages on the server (in every folder, also ones Rave hasn't
    // loaded), so other mail programs lose it too.
    if (tag.message_count > 0 && !(await confirmDialog({ message: t("confirmDelete", { name: tag.name, count: tag.message_count }), confirmLabel: tc("delete"), destructive: true }))) {
      return;
    }
    deleteTag.mutate(tag.id, {
      onSuccess: (res) => {
        if (res?.status === "removing") {
          toast.info(t("deletedInBackground", { name: tag.name }));
        }
      },
      onError: (e) => toast.error(t("deleteFailed", { error: e.message })),
    });
  };

  const renderNode = (node: TagNode<Tag>) => {
    const tag = node.tag;
    const hasChildren = node.children.length > 0;
    const isOpen = !collapsed.has(node.path.toLowerCase());
    const indent = { paddingLeft: `${0.75 + node.depth * 0.875}rem` };
    const chevron = hasChildren ? (
      <span
        role="button"
        tabIndex={-1}
        aria-label={isOpen ? t("collapseBranch", { name: node.path }) : t("expandBranch", { name: node.path })}
        onClick={(e) => {
          e.stopPropagation();
          toggleBranch(node.path);
        }}
        className="-ml-1 rounded p-0.5 text-muted-foreground hover:text-foreground"
      >
        <ChevronRight className={cn("size-3 transition-transform", isOpen && "rotate-90")} />
      </span>
    ) : null;
    if (!tag) {
      // A parent that is only part of other tags' names.
      return (
        <button
          key={`branch:${node.path}`}
          type="button"
          onClick={() => toggleBranch(node.path)}
          style={indent}
          className="flex w-full items-center gap-2 rounded-md py-1.5 pr-3 text-sm font-medium text-muted-foreground hover:bg-sidebar-accent"
        >
          {chevron}
          <span className="flex-1 truncate text-left">{node.label}</span>
        </button>
      );
    }
    return (
      <button
        key={tag.id}
        onClick={() => setActiveTag(activeTagId === tag.id ? null : tag.id)}
        style={indent}
        className={cn(
          "group flex w-full items-center gap-2 rounded-md py-1.5 pr-3 text-sm transition-colors",
          activeTagId === tag.id
            ? "bg-primary/10 font-semibold text-primary"
            : "font-medium text-sidebar-foreground hover:bg-sidebar-accent",
        )}
      >
        {chevron}
        <span className="size-2.5 shrink-0 rounded-full" style={{ backgroundColor: tag.color }} />
        <span className="flex-1 truncate text-left" title={`${tag.name} · ${t("imapKeyword", { keyword: tag.keyword })}`}>
          {node.label}
        </span>
        {/* Unread messages with the tag, the same pill as a folder's unread count. */}
        {tag.unread_count > 0 && <UnreadBadge count={tag.unread_count} />}
        <span
          role="button"
          tabIndex={-1}
          onClick={(e) => {
            e.stopPropagation();
            void deleteOne(tag);
          }}
          className="hidden rounded p-0.5 text-muted-foreground hover:text-destructive group-hover:block"
          title={t("deleteTag")}
          aria-label={t("deleteTag")}
        >
          <X className="size-3" />
        </span>
      </button>
    );
  };

  const sectionBody = (
    <div className="flex flex-col gap-0.5 pt-0.5">
      {isLoading && (
        <div className="flex items-center justify-center py-2">
          <Loader2 className="size-3.5 animate-spin text-muted-foreground" />
        </div>
      )}

      {/* Tag items, as a tree for names with "/" */}
      {rows.map(renderNode)}

      {hiddenCount > 0 && (
        <button
          type="button"
          onClick={() => setShowAll((v) => !v)}
          className="rounded-md px-3 py-1 text-left text-xs text-muted-foreground hover:bg-sidebar-accent hover:text-foreground"
        >
          {showAll ? t("showFewer") : t("showAll", { count: hiddenCount })}
        </button>
      )}

      {job && (
        <button
          type="button"
          onClick={openSettings}
          className="flex items-center gap-2 rounded-md px-3 py-1 text-left text-xs text-muted-foreground hover:bg-sidebar-accent"
        >
          <Loader2 className="size-3 shrink-0 animate-spin" />
          <span className="truncate">{t("jobRunning", { title: job.title, done: job.done, total: job.total })}</span>
        </button>
      )}


      {/* Inline create form */}
      <AnimatePresence initial={false}>
        {isCreating && (
          <AnimatedDiv
            key="tag-create-form"
            variants={createFormMotion}
            initial={createFormMotion.initial}
            animate={createFormMotion.animate}
            exit={createFormMotion.exit}
            data-testid="tag-create-form-transition"
            className="flex min-w-0 flex-col gap-1.5 overflow-hidden px-3 py-1.5"
          >
            <div className="flex min-w-0 items-center gap-1.5">
              <input
                ref={inputRef}
                type="text"
                value={newName}
                onChange={(e) => setNewName(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") handleCreate();
                  if (e.key === "Escape") {
                    setIsCreating(false);
                    setNewName("");
                  }
                }}
                placeholder={t("tagName")}
                className="min-w-0 flex-1 truncate rounded border border-input bg-background px-2 py-1 text-sm outline-none focus:border-ring focus:ring-1 focus:ring-ring/50"
                autoComplete="off"
                spellCheck={false}
              />
              <button
                type="button"
                onClick={() => {
                  setIsCreating(false);
                  setNewName("");
                }}
                className="rounded p-0.5 text-muted-foreground hover:text-foreground"
              >
                <X className="size-3.5" />
              </button>
            </div>

            {/* Color palette */}
            <div className="flex gap-1">
              {PRESET_COLORS.map((color) => (
                <button
                  key={color}
                  type="button"
                  onClick={() => setNewColor(color)}
                  className={cn(
                    "size-4 rounded-full border-2 transition-transform",
                    newColor === color
                      ? "scale-125 border-foreground"
                      : "border-transparent hover:scale-110",
                  )}
                  style={{ backgroundColor: color }}
                  title={color}
                />
              ))}
            </div>

            <button
              type="button"
              onClick={handleCreate}
              disabled={!newName.trim() || createTag.isPending}
              className={cn(
                "rounded-md bg-primary px-2 py-1 text-xs font-medium text-primary-foreground transition-colors",
                "disabled:opacity-50",
                "hover:bg-primary/90",
              )}
            >
              {createTag.isPending ? t("creating") : tc("create")}
            </button>
          </AnimatedDiv>
        )}
      </AnimatePresence>
    </div>
  );

  return (
    <div className="mt-2 border-t border-sidebar-border pt-2">
      {/* Section header */}
      <div className="flex items-center gap-1 px-3 py-1">
        <button
          type="button"
          onClick={() => setIsCollapsed((prev) => !prev)}
          className="flex min-w-0 flex-1 items-center gap-1 text-xs font-semibold uppercase tracking-wider text-muted-foreground hover:text-foreground"
        >
          <ChevronRight
            className={cn(
              "size-3 transition-transform",
              !isCollapsed && "rotate-90",
            )}
          />
          <span className="flex-1 text-left">{t("title")}</span>
        </button>
        <button
          type="button"
          onClick={openSettings}
          className="rounded p-0.5 hover:bg-sidebar-accent"
          title={t("manage")}
          aria-label={t("manage")}
        >
          <Settings2 className="size-3" />
        </button>
        <button
          type="button"
          onClick={() => {
            setIsCreating(true);
            setIsCollapsed(false);
          }}
          className="rounded p-0.5 hover:bg-sidebar-accent"
          title={t("createTag")}
          aria-label={t("createTag")}
        >
          <Plus className="size-3" />
        </button>
      </div>

      <AnimatePresence initial={false}>
        {!isCollapsed && (
          <AnimatedDiv
            key="tag-section-body"
            variants={sectionMotion}
            initial={sectionMotion.initial}
            animate={sectionMotion.animate}
            exit={sectionMotion.exit}
            data-testid="tag-section-body-transition"
            className="overflow-hidden"
          >
            {sectionBody}
          </AnimatedDiv>
        )}
      </AnimatePresence>
    </div>
  );
}
