"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AnimatePresence } from "framer-motion";
import { useUiStore } from "@/stores/useUiStore";
import { AnimatedDiv } from "@/lib/motion/AnimatedDiv";
import { createFadeSlideVariants } from "@/lib/motion/variants";
import { getMotionTokens } from "@/lib/motion/config";
import { SearchBar } from "@/components/mail/SearchBar";
import { SearchResults } from "@/components/mail/SearchResults";
import { MessageActionBar } from "@/components/mail/MessageActionBar";
import { isValidCommittedSearch } from "@/lib/search-parser";
import { useIsMobile } from "@/hooks/useIsMobile";
import { useIsCompactDesktop } from "@/hooks/useMediaQuery";
import { MobileHeader } from "@/components/shared/MobileHeader";
import { PhoneReaderSwipe } from "@/components/mail/ReaderSwipe";
import { ArrowLeft, Menu } from "lucide-react";
import { useTranslations } from "@/lib/i18n";
import { ResizeHandle } from "@/components/shared/ResizeHandle";
import { setComposeAnchor } from "@/lib/composePlacement";

interface ThreePanelLayoutProps {
  sidebar: React.ReactNode;
  messageList: React.ReactNode;
  readingPane: React.ReactNode;
}


const MIN_SIDEBAR_WIDTH = 140;
const MAX_SIDEBAR_WIDTH = 400;
const MIN_MESSAGE_LIST_WIDTH = 280;
const MAX_MESSAGE_LIST_WIDTH = 700;
const MIN_READING_PANE_WIDTH = 420;
const MIN_MESSAGE_LIST_HEIGHT = 120;
const MIN_READING_PANE_HEIGHT = 200;
const RESIZE_HANDLE_BUDGET = 8;
// The compact desktop layout (foldables, small tablets; see lib/breakpoints):
// the folder tree is a drawer, so the list and the reading pane share the width.
const COMPACT_MIN_MESSAGE_LIST_WIDTH = 300;
const COMPACT_MIN_READING_PANE_WIDTH = 360;
const COMPACT_MAX_MESSAGE_LIST_SHARE = 0.45;
const COMPACT_DRAWER_WIDTH = 260;

export function ThreePanelLayout({
  sidebar,
  messageList,
  readingPane,
}: ThreePanelLayoutProps) {
  const t = useTranslations("shell");
  const containerRef = useRef<HTMLDivElement>(null);
  const isMobile = useIsMobile();
  const compact = useIsCompactDesktop();
  const mobilePanelView = useUiStore((s) => s.mobilePanelView);
  const isAnimating = useRef(false);
  const sidebarWidth = useUiStore((s) => s.sidebarWidth);
  const messageListWidth = useUiStore((s) => s.messageListWidth);
  const messageListHeight = useUiStore((s) => s.messageListHeight);
  const setMessageListHeight = useUiStore((s) => s.setMessageListHeight);
  const setSidebarWidth = useUiStore((s) => s.setSidebarWidth);
  const setMessageListWidth = useUiStore((s) => s.setMessageListWidth);
  const selectedMessageUid = useUiStore((s) => s.selectedMessageUid);
  const searchActive = useUiStore((s) => s.searchActive);
  const searchQuery = useUiStore((s) => s.searchQuery);
  const effectiveAnimationMode = useUiStore((s) => s.effectiveAnimationMode);
  const motionTokens = useMemo(() => getMotionTokens(effectiveAnimationMode), [effectiveAnimationMode]);
  const centerTransition = useMemo(() => createFadeSlideVariants(effectiveAnimationMode, "x"), [effectiveAnimationMode]);
  const readingPaneTransition = useMemo(() => createFadeSlideVariants(effectiveAnimationMode, "x"), [effectiveAnimationMode]);
  const readingPanePosition = useUiStore((s) => s.readingPane);
  const readingPaneVisible = readingPanePosition === "right";
  const hasValidCommittedSearch = isValidCommittedSearch(searchQuery);
  const showSearchResults = searchActive && hasValidCommittedSearch;
  const [containerWidth, setContainerWidth] = useState<number | null>(null);
  const [containerHeight, setContainerHeight] = useState<number | null>(null);

  useEffect(() => {
    const node = containerRef.current;
    if (!node) return;

    const rect = node.getBoundingClientRect();
    setContainerWidth(rect.width);
    setContainerHeight(rect.height);
    if (typeof ResizeObserver === "undefined") return;

    const observer = new ResizeObserver((entries) => {
      const entry = entries[0];
      if (!entry) return;
      setContainerWidth(entry.contentRect.width);
      setContainerHeight(entry.contentRect.height);
    });

    observer.observe(node);
    return () => observer.disconnect();
  }, []);

  const minMessageListWidth = compact ? COMPACT_MIN_MESSAGE_LIST_WIDTH : MIN_MESSAGE_LIST_WIDTH;

  const maxMessageListWidth = useMemo(() => {
    if (!readingPaneVisible) {
      return MAX_MESSAGE_LIST_WIDTH;
    }

    if (containerWidth == null) {
      return MAX_MESSAGE_LIST_WIDTH;
    }

    const remaining = Math.floor(
      containerWidth -
      (compact ? 0 : sidebarWidth) -
      RESIZE_HANDLE_BUDGET -
      (compact ? COMPACT_MIN_READING_PANE_WIDTH : MIN_READING_PANE_WIDTH),
    );

    // Compact: the reading pane keeps the larger share (the list at most 45%).
    const cap = compact ? Math.floor(containerWidth * COMPACT_MAX_MESSAGE_LIST_SHARE) : MAX_MESSAGE_LIST_WIDTH;

    return Math.max(
      minMessageListWidth,
      Math.min(MAX_MESSAGE_LIST_WIDTH, cap, remaining),
    );
  }, [compact, containerWidth, minMessageListWidth, readingPaneVisible, sidebarWidth]);

  const resolvedMessageListWidth = readingPaneVisible
    ? Math.max(minMessageListWidth, Math.min(messageListWidth, maxMessageListWidth))
    : null;

  const getSidebarWidth = useCallback(() => useUiStore.getState().sidebarWidth, []);
  const resizeSidebar = useCallback(
    (width: number) => setSidebarWidth(Math.max(MIN_SIDEBAR_WIDTH, Math.min(MAX_SIDEBAR_WIDTH, Math.round(width)))),
    [setSidebarWidth],
  );

  // Start from the width actually shown (it may be capped by the window size).
  const getMessageListWidth = useCallback(
    () => Math.min(useUiStore.getState().messageListWidth, maxMessageListWidth),
    [maxMessageListWidth],
  );
  const resizeMessageList = useCallback(
    (width: number) =>
      setMessageListWidth(Math.max(minMessageListWidth, Math.min(maxMessageListWidth, Math.round(width)))),
    [maxMessageListWidth, minMessageListWidth, setMessageListWidth],
  );

  // Reading pane below the list: the list's height, leaving the pane room.
  const maxMessageListHeight = useMemo(() => {
    if (!containerHeight) return Number.POSITIVE_INFINITY;
    return Math.max(MIN_MESSAGE_LIST_HEIGHT, Math.floor(containerHeight - MIN_READING_PANE_HEIGHT));
  }, [containerHeight]);
  const resolvedMessageListHeight = Math.max(
    MIN_MESSAGE_LIST_HEIGHT,
    Math.min(messageListHeight, maxMessageListHeight),
  );
  const getMessageListHeight = useCallback(
    () => Math.min(useUiStore.getState().messageListHeight, maxMessageListHeight),
    [maxMessageListHeight],
  );
  const resizeMessageListHeight = useCallback(
    (height: number) =>
      setMessageListHeight(Math.max(MIN_MESSAGE_LIST_HEIGHT, Math.min(maxMessageListHeight, Math.round(height)))),
    [maxMessageListHeight, setMessageListHeight],
  );

  // Track animation state to let consumers avoid expensive work during transitions
  useEffect(() => {
    isAnimating.current = true;
    const t = setTimeout(() => { isAnimating.current = false; }, motionTokens.duration.normal * 1000 + 20);
    return () => clearTimeout(t);
  }, [mobilePanelView, motionTokens.duration.normal]);

  // Mobile branch: list and reading pane slide sideways; the folder tree is a
  // drawer over the list, only as wide as it needs, closed by tapping outside.
  if (isMobile) {
    const view = mobilePanelView;
    const slide = `transform ${motionTokens.duration.normal * 1000}ms cubic-bezier(0.2, 0, 0, 1)`;
    const pane = (offset: number): React.CSSProperties => ({
      position: "absolute",
      inset: 0,
      transform: `translateX(${offset}%)`,
      transition: slide,
      willChange: "transform",
    });
    const drawerOpen = view === "sidebar";

    return (
      <div ref={containerRef} className="relative h-full min-h-0 w-full overflow-hidden">
        <div
          style={pane(view === "reading" ? -100 : 0)}
          {...(view !== "list" ? { inert: true } : {})}
          className="flex flex-col"
        >
          <MobileHeader panel="list" />
          {/* The list and search results scroll themselves; a scrolling wrapper here gave a second scrollbar. */}
          <div className="flex min-h-0 flex-1 flex-col overflow-hidden">{showSearchResults ? <SearchResults /> : messageList}</div>
        </div>

        <div
          style={pane(view === "reading" ? 0 : 100)}
          {...(view !== "reading" ? { inert: true } : {})}
          className="flex flex-col"
        >
          <MobileHeader panel="reading" />
          <PhoneReaderSwipe active={view === "reading"}>{readingPane}</PhoneReaderSwipe>
        </div>

        {/* Tap outside the drawer to close it */}
        <div
          aria-hidden
          onClick={() => useUiStore.getState().setMobilePanelView("list")}
          className="absolute inset-0 z-20 bg-black/50 transition-opacity"
          style={{
            opacity: drawerOpen ? 1 : 0,
            pointerEvents: drawerOpen ? "auto" : "none",
            transitionDuration: `${motionTokens.duration.normal * 1000}ms`,
          }}
        />

        {/* Folder drawer */}
        <div
          style={{
            position: "absolute",
            top: 0,
            bottom: 0,
            left: 0,
            width: "min(72vw, 260px)",
            transform: `translateX(${drawerOpen ? 0 : -100}%)`,
            transition: slide,
            willChange: "transform",
          }}
          {...(!drawerOpen ? { inert: true } : {})}
          className="z-30 overflow-y-auto bg-sidebar shadow-xl"
        >
          {sidebar}
        </div>
      </div>
    );
  }

  // The compact layout's folder drawer (the phone's, over the list and the pane).
  const drawerOpen = compact && mobilePanelView === "sidebar";
  const closeDrawer = () => useUiStore.getState().setMobilePanelView("list");

  // Search bar + message list or search results. In the compact layout the
  // folder drawer's button sits in front of the search field.
  const center = (
    <>
      {compact ? (
        <div className="flex shrink-0 items-center border-b border-border pl-1">
          <button
            type="button"
            aria-label={t("openFolders")}
            aria-expanded={drawerOpen}
            onClick={() => useUiStore.getState().setMobilePanelView(drawerOpen ? "list" : "sidebar")}
            className="flex size-8 shrink-0 items-center justify-center rounded-md text-muted-foreground hover:bg-accent hover:text-foreground"
          >
            <Menu className="size-4" />
          </button>
          <div className="min-w-0 flex-1 [&>*]:border-b-0">
            <SearchBar />
          </div>
        </div>
      ) : (
        <SearchBar />
      )}
      <AnimatePresence mode="wait" initial={false}>
        {showSearchResults ? (
          <AnimatedDiv
            key="search"
            data-testid="three-panel-search-transition"
            variants={centerTransition}
            initial={centerTransition.initial}
            animate={centerTransition.animate}
            exit={centerTransition.exit}
            className="flex min-h-0 flex-1 flex-col"
          >
            <SearchResults />
          </AnimatedDiv>
        ) : (
          <AnimatedDiv
            key="list"
            data-testid="three-panel-list-transition"
            variants={centerTransition}
            initial={centerTransition.initial}
            animate={centerTransition.animate}
            exit={centerTransition.exit}
            className="flex-1 overflow-y-auto"
          >
            {messageList}
          </AnimatedDiv>
        )}
      </AnimatePresence>
    </>
  );

  // Action bar + the open message, or the empty pane.
  const reading = (
    <>
      <MessageActionBar />
      {selectedMessageUid !== null ? (
        <div className="flex min-h-0 flex-1">{readingPane}</div>
      ) : (
        <div className="flex h-full w-full items-center justify-center">
          <span className="text-2xl font-bold tracking-tight text-muted-foreground/40 select-none">
            Rave
          </span>
        </div>
      )}
    </>
  );

  const sidebarPanel = compact ? (
    <>
      {/* Tap outside the drawer to close it */}
      <div
        aria-hidden
        data-testid="folder-drawer-backdrop"
        onClick={closeDrawer}
        className="absolute inset-0 z-20 bg-black/50 transition-opacity"
        style={{
          opacity: drawerOpen ? 1 : 0,
          pointerEvents: drawerOpen ? "auto" : "none",
          transitionDuration: `${motionTokens.duration.normal * 1000}ms`,
        }}
      />
      <aside
        data-testid="folder-drawer"
        onKeyDown={(e) => {
          if (e.key === "Escape") {
            e.stopPropagation();
            closeDrawer();
          }
        }}
        style={{
          width: `min(80%, ${COMPACT_DRAWER_WIDTH}px)`,
          transform: `translateX(${drawerOpen ? 0 : -100}%)`,
          transition: `transform ${motionTokens.duration.normal * 1000}ms cubic-bezier(0.2, 0, 0, 1)`,
        }}
        {...(!drawerOpen ? { inert: true } : {})}
        className="absolute inset-y-0 left-0 z-30 overflow-x-hidden overflow-y-auto bg-sidebar shadow-xl"
      >
        {sidebar}
      </aside>
    </>
  ) : (
    <>
      {/* Folder sidebar */}
      <aside
        className="shrink-0 overflow-x-hidden overflow-y-auto bg-sidebar"
        style={{ width: sidebarWidth }}
      >
        {sidebar}
      </aside>

      {/* Resize handle: sidebar | message list */}
      <ResizeHandle getSize={getSidebarWidth} setSize={resizeSidebar} />
    </>
  );

  // Reading pane below the list, with a divider to drag between them.
  if (readingPanePosition === "bottom") {
    return (
      <div ref={containerRef} className="relative flex h-full min-h-0 w-full overflow-hidden">
        {sidebarPanel}
        <div className="flex min-h-0 min-w-0 flex-1 flex-col border-l border-border">
          <main
            data-testid="three-panel-list-top"
            className="flex shrink-0 flex-col overflow-hidden"
            style={{ height: resolvedMessageListHeight }}
          >
            {center}
          </main>
          <ResizeHandle axis="y" getSize={getMessageListHeight} setSize={resizeMessageListHeight} />
          <section
            ref={setComposeAnchor}
            data-testid="three-panel-reading-bottom"
            className="flex min-h-0 min-w-0 flex-1 flex-col border-t border-border"
          >
            {reading}
          </section>
        </div>
      </div>
    );
  }

  // No reading pane: the list fills the space and an opened message is shown
  // in its place (over it, so the list keeps its scroll position), with a way
  // back (the button, or Escape).
  if (readingPanePosition === "off") {
    const open = selectedMessageUid !== null;
    return (
      <div ref={containerRef} className="relative flex h-full min-h-0 w-full overflow-hidden">
        {sidebarPanel}
        <div ref={setComposeAnchor} className="relative flex min-h-0 min-w-0 flex-1 flex-col border-l border-border">
          <main className="flex min-h-0 flex-1 flex-col overflow-hidden" {...(open ? { inert: true } : {})}>
            {center}
          </main>
          {open && (
            <section
              data-testid="three-panel-reading-full"
              className="absolute inset-0 z-10 flex min-h-0 flex-col bg-background"
            >
              <div className="flex shrink-0 items-center border-b border-border">
                <button
                  type="button"
                  aria-label={t("backToList")}
                  title={t("backToListEsc")}
                  onClick={() => useUiStore.getState().closeMessage()}
                  className="ml-2 flex size-8 shrink-0 items-center justify-center rounded-md text-muted-foreground hover:bg-accent hover:text-foreground"
                >
                  <ArrowLeft className="size-4" />
                </button>
                <div className="min-w-0 flex-1 [&>*]:border-b-0">
                  <MessageActionBar />
                </div>
              </div>
              <div className="flex min-h-0 flex-1">{readingPane}</div>
            </section>
          )}
        </div>
      </div>
    );
  }

  return (
    <div ref={containerRef} className="relative flex h-full min-h-0 w-full overflow-hidden">
      {sidebarPanel}

      {/* Center panel — search bar + message list or search results */}
      <main
        className="flex shrink-0 flex-col overflow-hidden border-x border-border"
        style={{ width: resolvedMessageListWidth ?? messageListWidth }}
      >
        {center}
      </main>

      {/* Resize handle: message list | reading pane */}
      <AnimatePresence initial={false}>
        <AnimatedDiv
          key="reading-pane"
          data-testid="three-panel-reading-pane-transition"
          variants={readingPaneTransition}
          initial={readingPaneTransition.initial}
          animate={readingPaneTransition.animate}
          exit={readingPaneTransition.exit}
          className="flex min-h-0 min-w-0 flex-1"
        >
          <ResizeHandle getSize={getMessageListWidth} setSize={resizeMessageList} />
          <section ref={setComposeAnchor} className="flex min-h-0 min-w-0 flex-1 flex-col">
            {reading}
          </section>
        </AnimatedDiv>
      </AnimatePresence>
    </div>
  );
}
