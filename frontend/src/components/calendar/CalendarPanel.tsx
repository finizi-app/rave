"use client";

import { resolveWeekStart } from "./calendarUtils";
import { useEffect, useLayoutEffect, useMemo, useRef, useCallback, useState, useSyncExternalStore } from "react";
import { AnimatePresence, animate, useReducedMotion } from "framer-motion";
import { AnimatedDiv } from "@/lib/motion/AnimatedDiv";
import { hasStoredCalendarView, useCalendarStore } from "@/stores/useCalendarStore";
import { useUiStore } from "@/stores/useUiStore";
import { useCalendarSettings } from "@/hooks/useCalendar";
import { useIsMobile } from "@/hooks/useIsMobile";
import { useCalendarSwipe } from "@/hooks/useCalendarSwipe";
import { calendarPeriodKey, shiftCalendarDate, type CalendarView } from "@/lib/calendarSwipe";
import { CalendarHeader } from "./CalendarHeader";
import { MonthView } from "./MonthView";
import { WeekView } from "./WeekView";
import { DayView } from "./DayView";
import { EventForm } from "./EventForm";
import { OwnCalendarEditorHost } from "./OwnCalendarDialog";
import { CalendarShareHost } from "./CalendarShareDialog";
import { EventDetail } from "./EventDetail";
import { createFadeSlideVariants } from "@/lib/motion/variants";
import { getMotionTokens } from "@/lib/motion/config";
import { FEATURES } from "@/lib/features";
import type { StickerDef } from "@/types/sticker";
import { SyncWarnings } from "@/components/shared/SyncWarnings";
import { sendHeldInvitations } from "@/lib/calendarInvitations";

/** Where the day and week time grids start scrolled to (08:00, 60 px per hour). */
const DEFAULT_SCROLL_TOP = 8 * 60;
/** Shortest slide when a swipe is let go close to the end (ms). */
const MIN_SETTLE_MS = 120;

const TOUCH_QUERY = "(hover: none) and (pointer: coarse)";

/** A touch screen without a mouse (phone, tablet): the calendar pages by swiping. */
function useTouchOnly(): boolean {
  return useSyncExternalStore(
    (cb) => {
      const mq = window.matchMedia?.(TOUCH_QUERY);
      mq?.addEventListener?.("change", cb);
      return () => mq?.removeEventListener?.("change", cb);
    },
    () => window.matchMedia?.(TOUCH_QUERY)?.matches ?? false,
    () => false,
  );
}

/** A slide to a page the swipe track does not show yet (buttons, Today): rendered beside first, then slid to. */
type Jump = { step: 1 | -1; date: Date };

export function CalendarPanel() {
  const viewMode = useCalendarStore((s) => s.viewMode);
  const selectedDate = useCalendarStore((s) => s.selectedDate);
  const setDate = useCalendarStore((s) => s.setDate);
  const effectiveAnimationMode = useUiStore((s) => s.effectiveAnimationMode);
  const panelTransition = useMemo(() => createFadeSlideVariants(effectiveAnimationMode, "x"), [effectiveAnimationMode]);
  const { data: settings } = useCalendarSettings();
  const isMobile = useIsMobile();
  const touchOnly = useTouchOnly();
  const prefersReducedMotion = useReducedMotion();

  const weekStartsOn = resolveWeekStart(settings?.week_starts_on);
  const showWeekNumbers = settings?.show_week_numbers ?? true;
  const timeFormat = settings?.time_format ?? "auto";

  // Phones and tablets page like a carousel: the previous and next periods
  // are rendered beside the current one and follow the finger. Desktops keep
  // the plain slide of the buttons.
  const carousel = isMobile || touchOnly;
  const instant = !!prefersReducedMotion || effectiveAnimationMode === "off";
  const slideMs = Math.round(getMotionTokens(effectiveAnimationMode === "off" ? "medium" : effectiveAnimationMode).duration.normal * 1000);

  // Load the sticker catalog once at panel level (not per view-switch).
  const [stickerCatalog, setStickerCatalog] = useState<StickerDef[]>([]);
  useEffect(() => {
    if (!FEATURES.stickers) return;
    fetch("/stickers/manifest.json")
      .then((r) => r.json())
      .then(setStickerCatalog)
      .catch(() => {});
  }, []);

  // Invitations a phone's meetings left waiting for a sign-in go out now.
  useEffect(() => {
    void sendHeldInvitations();
  }, []);

  useEffect(() => {
    if (settings?.default_view && !hasStoredCalendarView()) {
      const v = settings.default_view as "month" | "week" | "day";
      if (["month", "week", "day"].includes(v)) {
        useCalendarStore.getState().applyDefaultView(v);
      }
    }
  }, [settings?.default_view]);

  // Ref for the view content area - imperative animation target (desktop)
  // and the swipe area (phones).
  const viewRef = useRef<HTMLDivElement>(null);
  const isAnimating = useRef(false);

  /** Desktop: slide content out, run update, slide back in. */
  const animateNav = useCallback(async (direction: 1 | -1, update: () => void) => {
    if (isAnimating.current || !viewRef.current) {
      update();
      return;
    }
    if (effectiveAnimationMode === "off") {
      update();
      return;
    }

    const tokens = getMotionTokens(effectiveAnimationMode);
    const OUT_X = direction > 0 ? -60 : 60;
    const IN_X = direction > 0 ? 60 : -60;

    isAnimating.current = true;
    await animate(viewRef.current, { opacity: 0, x: OUT_X }, {
      duration: tokens.duration.fast,
      ease: [0.4, 0, 1, 1],
    });

    update(); // data updates here, but view is invisible

    // Snap to entry position, then animate in
    animate(viewRef.current, { opacity: 0, x: IN_X }, { duration: 0 });
    await animate(viewRef.current, { opacity: 1, x: 0 }, {
      duration: tokens.duration.normal,
      ease: [0.2, 0, 0, 1],
    });
    isAnimating.current = false;
  }, [effectiveAnimationMode]);

  // ---------------------------------------------------------------------
  // Swipe track (phones, tablets)
  // ---------------------------------------------------------------------

  const trackRef = useRef<HTMLDivElement>(null);
  const [jump, setJump] = useState<Jump | null>(null);
  /** A running slide to another page: committed when it ends (or when cut short). */
  const slideRef = useRef<{ date: Date; timer: ReturnType<typeof setTimeout> } | null>(null);
  const scrollTopRef = useRef(DEFAULT_SCROLL_TOP);

  const prevDate = useMemo(
    () => (jump?.step === -1 ? jump.date : shiftCalendarDate(selectedDate, viewMode, -1, isMobile)),
    [jump, selectedDate, viewMode, isMobile],
  );
  const nextDate = useMemo(
    () => (jump?.step === 1 ? jump.date : shiftCalendarDate(selectedDate, viewMode, 1, isMobile)),
    [jump, selectedDate, viewMode, isMobile],
  );
  const neighbours = useRef({ prev: prevDate, next: nextDate });
  useLayoutEffect(() => {
    neighbours.current = { prev: prevDate, next: nextDate };
  }, [prevDate, nextDate]);

  const setTrack = useCallback((transform: string, ms = 0) => {
    const el = trackRef.current;
    if (!el) return;
    el.style.transition = ms > 0 ? `transform ${ms}ms cubic-bezier(0.2, 0, 0, 1)` : "none";
    el.style.transform = transform;
  }, []);

  /** The page shown changes: the track goes back to the middle in the same frame (see the layout effect below). */
  const commit = useCallback((date: Date) => {
    setJump(null);
    setDate(date);
  }, [setDate]);

  /** Ends a running slide at once (a new tap or swipe); returns the date it went to. */
  const finishSlide = useCallback((): Date | null => {
    const slide = slideRef.current;
    if (!slide) return null;
    clearTimeout(slide.timer);
    slideRef.current = null;
    commit(slide.date);
    return slide.date;
  }, [commit]);

  /** Slides the page beside (step) in, then shows its date. */
  const slideTo = useCallback((step: 1 | -1, date: Date, ms: number) => {
    if (instant || !trackRef.current) {
      commit(date);
      return;
    }
    void trackRef.current.offsetWidth; // start from where the track is now
    setTrack(`translateX(${-step * 100}%)`, ms);
    slideRef.current = {
      date,
      timer: setTimeout(() => {
        slideRef.current = null;
        commit(date);
      }, ms),
    };
  }, [instant, commit, setTrack]);

  // The new page is in the middle now: put the track back without a slide,
  // and the time grids where the last one was scrolled to.
  useLayoutEffect(() => {
    if (!slideRef.current) setTrack("");
    viewRef.current?.querySelectorAll<HTMLElement>("[data-calendar-scroll]").forEach((el) => {
      el.scrollTop = scrollTopRef.current;
    });
  }, [selectedDate, viewMode, carousel, setTrack]);

  // A button press renders the target beside the current page first.
  useEffect(() => {
    if (jump && slideRef.current?.date !== jump.date) slideTo(jump.step, jump.date, slideMs);
  }, [jump, slideTo, slideMs]);

  useEffect(() => () => {
    if (slideRef.current) clearTimeout(slideRef.current.timer);
  }, []);

  // Scrolling the current time grid scrolls the ones beside it, so the
  // neighbour slides in at the same hours.
  useEffect(() => {
    const root = viewRef.current;
    if (!root) return;
    const onScroll = (e: Event) => {
      const t = e.target as HTMLElement;
      if (!t.hasAttribute?.("data-calendar-scroll")) return;
      const pane = t.closest("[data-calendar-pane]");
      if (pane && pane.getAttribute("data-calendar-pane") !== "current") return;
      scrollTopRef.current = t.scrollTop;
      root.querySelectorAll<HTMLElement>("[data-calendar-scroll]").forEach((el) => {
        if (el !== t) el.scrollTop = t.scrollTop;
      });
    };
    root.addEventListener("scroll", onScroll, true);
    return () => root.removeEventListener("scroll", onScroll, true);
  }, []);

  useCalendarSwipe(viewRef, {
    enabled: carousel,
    onSwipeStart: finishSlide,
    onDrag: (dx) => setTrack(`translateX(${dx}px)`),
    onRelease: (step, dx) => {
      const width = viewRef.current?.offsetWidth ?? 0;
      if (step === 0) {
        setTrack("", instant ? 0 : slideMs);
        return;
      }
      const left = width > 0 ? Math.max(0, 1 - Math.abs(dx) / width) : 1;
      const date = step === 1 ? neighbours.current.next : neighbours.current.prev;
      slideTo(step, date, Math.max(MIN_SETTLE_MS, Math.round(slideMs * left)));
    },
  });

  /** Prev / next buttons: the neighbour slides in, like a swipe. */
  const navigate = useCallback((step: 1 | -1) => {
    const base = finishSlide() ?? useCalendarStore.getState().selectedDate;
    const target = shiftCalendarDate(base, viewMode, step, isMobile);
    if (!carousel) animateNav(step, () => setDate(target));
    else if (instant) commit(target);
    else setJump({ step, date: target });
  }, [finishSlide, viewMode, isMobile, carousel, instant, animateNav, setDate, commit]);

  const handlePrev = useCallback(() => navigate(-1), [navigate]);
  const handleNext = useCallback(() => navigate(1), [navigate]);
  const handleToday = useCallback(() => {
    const now = new Date();
    const base = finishSlide() ?? useCalendarStore.getState().selectedDate;
    const key = (d: Date) => calendarPeriodKey(d, viewMode, isMobile, weekStartsOn);
    if (key(now) === key(base)) {
      setDate(now);
      return;
    }
    const step = now >= base ? 1 : -1;
    if (!carousel) animateNav(step, () => setDate(now));
    else if (instant) commit(now);
    else setJump({ step, date: now });
  }, [finishSlide, viewMode, isMobile, weekStartsOn, carousel, instant, animateNav, setDate, commit]);

  // Desktop with a touch screen: a swipe pages with the plain slide.
  const touchStartX = useRef<number | null>(null);
  const touchStartY = useRef<number | null>(null);
  const handleTouchStart = useCallback((e: React.TouchEvent) => {
    touchStartX.current = e.touches[0].clientX;
    touchStartY.current = e.touches[0].clientY;
  }, []);
  const handleTouchEnd = useCallback((e: React.TouchEvent) => {
    if (touchStartX.current === null || touchStartY.current === null) return;
    const dx = e.changedTouches[0].clientX - touchStartX.current;
    const dy = e.changedTouches[0].clientY - touchStartY.current;
    touchStartX.current = null;
    touchStartY.current = null;
    if (Math.abs(dx) > Math.abs(dy) && Math.abs(dx) > 60) {
      if (dx < 0) handleNext(); else handlePrev();
    }
  }, [handlePrev, handleNext]);

  const renderView = (date: Date, background: boolean) => {
    if (viewMode === "month") {
      return (
        <MonthView
          date={date}
          background={background}
          weekStartsOn={weekStartsOn}
          showWeekNumbers={showWeekNumbers}
          timeFormat={timeFormat}
          stickerCatalog={stickerCatalog}
        />
      );
    }
    if (viewMode === "week") {
      return <WeekView date={date} background={background} weekStartsOn={weekStartsOn} showWeekNumbers={showWeekNumbers} timeFormat={timeFormat} />;
    }
    return <DayView date={date} background={background} timeFormat={timeFormat} />;
  };

  const pageKey = (date: Date) => `${viewMode}:${calendarPeriodKey(date, viewMode as CalendarView, isMobile, weekStartsOn)}`;

  return (
    <AnimatedDiv
      data-testid="calendar-panel-transition"
      variants={panelTransition}
      initial={panelTransition.initial}
      animate={panelTransition.animate}
      exit={panelTransition.exit}
      className="flex h-full min-w-0 flex-1 flex-col"
      onTouchStart={carousel ? undefined : handleTouchStart}
      onTouchEnd={carousel ? undefined : handleTouchEnd}
    >
      <CalendarHeader onPrev={handlePrev} onNext={handleNext} onToday={handleToday} />
      <SyncWarnings area="calendar" />

      {/* viewRef: target for the desktop slide, swipe area on phones */}
      <div
        ref={viewRef}
        data-testid="calendar-swipe-area"
        className="flex flex-1 overflow-hidden"
        style={carousel ? { touchAction: "pan-y pinch-zoom" } : undefined}
      >
        <AnimatePresence mode="wait" initial={false}>
          <AnimatedDiv
            key={`calendar-${viewMode}-view`}
            data-testid={`calendar-${viewMode}-view-transition`}
            variants={panelTransition}
            initial={panelTransition.initial}
            animate={panelTransition.animate}
            exit={panelTransition.exit}
            className="flex min-h-0 min-w-0 flex-1"
          >
            {carousel ? (
              <div ref={trackRef} data-testid="calendar-swipe-track" className="relative min-h-0 min-w-0 flex-1">
                {([[-1, prevDate], [0, selectedDate], [1, nextDate]] as const).map(([offset, date]) => (
                  <div
                    key={pageKey(date)}
                    data-calendar-pane={offset === 0 ? "current" : offset < 0 ? "prev" : "next"}
                    inert={offset !== 0}
                    aria-hidden={offset !== 0 || undefined}
                    className="absolute inset-0 flex min-w-0"
                    style={offset ? { transform: `translateX(${offset * 100}%)` } : undefined}
                  >
                    {renderView(date, offset !== 0)}
                  </div>
                ))}
              </div>
            ) : (
              renderView(selectedDate, false)
            )}
          </AnimatedDiv>
        </AnimatePresence>
      </div>

      <EventForm />
      <OwnCalendarEditorHost />
      <CalendarShareHost />
      <EventDetail timeFormat={timeFormat} />
    </AnimatedDiv>
  );
}
