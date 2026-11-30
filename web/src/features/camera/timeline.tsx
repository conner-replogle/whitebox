import { Minus, Plus } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent as ReactPointerEvent } from "react";
import { IconButton } from "@/components/icon-button";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { formatClock } from "@/lib/format";
import { cn } from "@/lib/utils";
import type { Recordings } from "@/realtime/camera-session";
import {
  DAY,
  MOTION_LEAD_MS,
  ZOOM_PRESETS,
  centerOn,
  clampView,
  panBy,
  pct,
  tickLabel,
  ticks,
  zoomAt,
  type TimeWindow,
} from "./timeline-window";

const SNAP_PX = 8; // clicks this close to a motion event play that event
const DRAG_PX = 4; // movement before a press becomes a pan instead of a click
const BUTTON_ZOOM = 0.5;

interface TimelineProps {
  recordings: Recordings;
  /** Playback position, when playing a recording. */
  positionMs: number | null;
  disabled?: boolean;
  onSeek: (ms: number) => void;
}

/**
 * The last 24 hours of recordings. Zoom with the wheel, a pinch, the presets
 * or −/+ (down to one minute); pan by dragging; click to play from a moment.
 * The overview strip below shows the whole day and where the view is.
 * Keyboard: ←/→ move the cursor (Shift: larger), +/− zoom, Enter plays.
 */
export function Timeline({ recordings, positionMs, disabled, onSeek }: TimelineProps) {
  const now = useNow(15_000);
  const day = useMemo<TimeWindow>(() => ({ from: now - DAY, to: now }), [now]);
  const [view, setView] = useState<TimeWindow>(day);
  const [hover, setHover] = useState<number | null>(null);
  const [cursor, setCursor] = useState<number | null>(null); // keyboard cursor
  const follow = useRef(true); // keep the playhead in view until the user moves the view
  const track = useRef<HTMLDivElement>(null);
  const width = useWidth(track);
  const span = view.to - view.from;

  // As time passes, a view showing "now" keeps showing it.
  const lastNow = useRef(now);
  useEffect(() => {
    const prev = lastNow.current;
    lastNow.current = now;
    setView((v) => (v.to >= prev - 1000 ? clampView({ from: v.from + (now - prev), to: now }, day) : clampView(v, day)));
  }, [now, day]);

  // Follow playback: when the playhead leaves the view, page to it.
  useEffect(() => {
    if (positionMs == null || !follow.current) return;
    setView((v) => (positionMs < v.from || positionMs > v.to ? clampView({ from: positionMs - (v.to - v.from) * 0.1, to: positionMs + (v.to - v.from) * 0.9 }, day) : v));
  }, [positionMs, day]);

  const userView = useCallback(
    (next: (v: TimeWindow) => TimeWindow) => {
      follow.current = false;
      setView((v) => next(v));
    },
    [],
  );
  const seek = (ms: number) => {
    follow.current = true;
    onSeek(ms);
  };

  const timeAt = useCallback(
    (clientX: number, v = view) => {
      const r = track.current!.getBoundingClientRect();
      return v.from + Math.min(1, Math.max(0, (clientX - r.left) / r.width)) * (v.to - v.from);
    },
    [view],
  );
  const snap = (ms: number) => {
    const pxPerMs = width / span;
    const hit = recordings.motion.find((m) => Math.abs(m.start_ms - ms) * pxPerMs <= SNAP_PX);
    return hit ? hit.start_ms - MOTION_LEAD_MS : ms;
  };

  // Wheel: zoom around the pointer (pinch on trackpads arrives as ctrl+wheel);
  // a mostly-horizontal scroll pans. Non-passive so the page doesn't scroll.
  useEffect(() => {
    const el = track.current;
    if (!el) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const r = el.getBoundingClientRect();
      if (Math.abs(e.deltaX) > Math.abs(e.deltaY) || e.shiftKey) {
        const d = e.shiftKey && !e.deltaX ? e.deltaY : e.deltaX;
        userView((v) => panBy(v, day, (d / r.width) * (v.to - v.from)));
      } else {
        const factor = Math.exp(e.deltaY * (e.ctrlKey ? 0.01 : 0.0015));
        userView((v) => zoomAt(v, day, v.from + ((e.clientX - r.left) / r.width) * (v.to - v.from), factor));
      }
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, [day, userView]);

  // Pointers: one drags (pan) or clicks (seek); two pinch (zoom).
  const pointers = useRef(new Map<number, number>());
  const gesture = useRef<{ startX: number; startView: TimeWindow; moved: boolean; pinch?: { dist: number; mid: number; view: TimeWindow } } | null>(null);

  const onPointerDown = (e: ReactPointerEvent) => {
    if (e.button !== 0) return;
    capture(track.current, e.pointerId);
    pointers.current.set(e.pointerId, e.clientX);
    if (pointers.current.size === 1) gesture.current = { startX: e.clientX, startView: view, moved: false };
    if (pointers.current.size === 2 && gesture.current) {
      const [a, b] = [...pointers.current.values()];
      gesture.current.moved = true;
      gesture.current.pinch = { dist: Math.max(1, Math.abs(a - b)), mid: timeAt((a + b) / 2), view };
    }
  };
  const onPointerMove = (e: ReactPointerEvent) => {
    const g = gesture.current;
    if (!g || !pointers.current.has(e.pointerId)) {
      setHover(timeAt(e.clientX));
      return;
    }
    pointers.current.set(e.pointerId, e.clientX);
    if (g.pinch && pointers.current.size >= 2) {
      const [a, b] = [...pointers.current.values()];
      const p = g.pinch;
      userView(() => zoomAt(p.view, day, p.mid, p.dist / Math.max(1, Math.abs(a - b))));
      return;
    }
    const dx = e.clientX - g.startX;
    if (!g.moved && Math.abs(dx) < DRAG_PX) return;
    g.moved = true;
    setHover(null);
    const sv = g.startView;
    userView(() => panBy(sv, day, (-dx / width) * (sv.to - sv.from)));
  };
  const onPointerUp = (e: ReactPointerEvent) => {
    pointers.current.delete(e.pointerId);
    const g = gesture.current;
    if (pointers.current.size > 0) return; // still pinching
    gesture.current = null;
    if (g && !g.moved && !disabled) seek(snap(timeAt(e.clientX)));
  };

  const onKeyDown = (e: KeyboardEvent) => {
    const at = cursor ?? positionMs ?? view.to;
    const moveTo = (ms: number) => {
      e.preventDefault();
      const c = Math.min(day.to, Math.max(day.from, ms));
      setCursor(c);
      if (c < view.from || c > view.to) userView((v) => centerOn(day, c, v.to - v.from));
    };
    const step = span / (e.shiftKey ? 10 : 50);
    if (e.key === "ArrowLeft") moveTo(at - step);
    else if (e.key === "ArrowRight") moveTo(at + step);
    else if (e.key === "Home") moveTo(view.from);
    else if (e.key === "End") moveTo(view.to);
    else if (e.key === "+" || e.key === "=") {
      e.preventDefault();
      userView((v) => zoomAt(v, day, at, BUTTON_ZOOM));
    } else if (e.key === "-" || e.key === "_") {
      e.preventDefault();
      userView((v) => zoomAt(v, day, at, 1 / BUTTON_ZOOM));
    } else if ((e.key === "Enter" || e.key === " ") && !disabled) {
      e.preventDefault();
      seek(at);
    }
  };

  // Zoom controls anchor on the playhead, else keep "now" in view, else the centre.
  const anchor = () => positionMs ?? (view.to >= day.to - 1000 ? day.to : (view.from + view.to) / 2);
  const zoomTo = (target: number) =>
    userView((v) => (v.to >= day.to - 1000 && positionMs == null ? clampView({ from: day.to - target, to: day.to }, day) : centerOn(day, anchor(), target)));
  const preset = ZOOM_PRESETS.find((p) => Math.abs(p.span - span) / p.span < 0.02)?.label ?? "";

  const { times, step } = useMemo(() => ticks(view, Math.max(2, Math.floor(width / 90))), [view, width]);
  const guide = hover ?? cursor;
  const atNow = view.to >= day.to - 1000;

  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-2">
        <div className="flex items-center gap-1">
          <IconButton label="Zoom out" hint="−" size="icon-sm" variant="outline" onClick={() => userView((v) => zoomAt(v, day, anchor(), 1 / BUTTON_ZOOM))} disabled={span >= DAY}>
            <Minus />
          </IconButton>
          <ToggleGroup
            type="single"
            size="sm"
            variant="outline"
            spacing={0}
            aria-label="Zoom"
            value={preset}
            onValueChange={(label) => {
              const p = ZOOM_PRESETS.find((z) => z.label === label);
              if (p) zoomTo(p.span);
            }}
          >
            {ZOOM_PRESETS.map((p) => (
              <ToggleGroupItem key={p.label} value={p.label} className="px-2 tabular-nums">
                {p.label}
              </ToggleGroupItem>
            ))}
          </ToggleGroup>
          <IconButton label="Zoom in" hint="+" size="icon-sm" variant="outline" onClick={() => userView((v) => zoomAt(v, day, anchor(), BUTTON_ZOOM))} disabled={span <= ZOOM_PRESETS.at(-1)!.span}>
            <Plus />
          </IconButton>
        </div>
        <span className="ml-auto font-mono text-xs text-muted-foreground tabular-nums">
          {formatClock(view.from)} – {atNow ? "now" : formatClock(view.to)}
        </span>
      </div>

      <div
        ref={track}
        role="slider"
        tabIndex={disabled ? -1 : 0}
        aria-label="Recordings timeline"
        aria-valuemin={day.from}
        aria-valuemax={day.to}
        aria-valuenow={Math.round(cursor ?? positionMs ?? day.to)}
        aria-valuetext={formatClock(cursor ?? positionMs ?? day.to)}
        aria-disabled={disabled}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerCancel={onPointerUp}
        onPointerLeave={() => setHover(null)}
        onKeyDown={onKeyDown}
        onBlur={() => setCursor(null)}
        className={cn(
          "relative h-14 touch-none overflow-hidden rounded-lg bg-muted/60 ring-1 ring-border outline-none select-none ring-inset focus-visible:ring-2 focus-visible:ring-ring",
          disabled ? "cursor-not-allowed opacity-60" : "cursor-pointer active:cursor-grabbing",
        )}
      >
        {times.map((t) => (
          <div key={t} className="absolute inset-y-0 w-px bg-border" style={{ left: `${pct(view, t)}%` }} />
        ))}
        <Marks recordings={recordings} w={view} positionMs={positionMs} minWidthPct={(2 / Math.max(1, width)) * 100} />
        {guide != null && (
          <div className="pointer-events-none absolute inset-y-0 w-px bg-foreground/50" style={{ left: `${pct(view, guide)}%` }}>
            <span
              className={cn(
                "absolute top-1 rounded bg-popover px-1.5 py-0.5 font-mono text-[11px] whitespace-nowrap text-popover-foreground shadow-sm ring-1 ring-border tabular-nums",
                pct(view, guide) > 80 ? "right-1" : "left-1",
              )}
            >
              {formatClock(guide)}
            </span>
          </div>
        )}
      </div>

      <div className="relative h-4 text-[11px] text-muted-foreground tabular-nums" aria-hidden>
        {times.map((t) => {
          const x = (pct(view, t) / 100) * width;
          return (
            <span key={t} className="absolute -translate-x-1/2 whitespace-nowrap" style={{ left: x, display: x < 30 || x > width - (atNow ? 70 : 30) ? "none" : undefined }}>
              {tickLabel(t, step)}
            </span>
          );
        })}
        {atNow && <span className="absolute right-0">Now</span>}
      </div>

      <Overview recordings={recordings} day={day} view={view} positionMs={positionMs} onMove={(center) => userView((v) => centerOn(day, center, v.to - v.from))} />
    </div>
  );
}

/** Recorded spans, motion events and the playhead, positioned in `w`. */
function Marks({ recordings, w, positionMs, minWidthPct, compact }: { recordings: Recordings; w: TimeWindow; positionMs: number | null; minWidthPct: number; compact?: boolean }) {
  return (
    <>
      {recordings.spans.map((s) => {
        if (s.end_ms < w.from || s.start_ms > w.to) return null;
        const left = Math.max(0, pct(w, s.start_ms));
        const right = Math.min(100, pct(w, s.end_ms));
        return (
          <div
            key={s.start_ms}
            className={cn("absolute rounded-sm bg-recording/70", compact ? "inset-y-0.5" : "inset-y-3.5")}
            style={{ left: `${left}%`, width: `${Math.max(minWidthPct, right - left)}%` }}
          />
        );
      })}
      {recordings.motion.map((m) => {
        if (m.end_ms < w.from || m.start_ms > w.to) return null;
        const left = pct(w, m.start_ms);
        // Wide enough to see its duration once zoomed in; a line otherwise.
        const widthPct = Math.max(compact ? 0.3 : minWidthPct, pct(w, m.end_ms) - left);
        return (
          <div
            key={m.start_ms}
            className={cn("absolute rounded-full bg-motion/90", compact ? "inset-y-0" : "inset-y-1.5")}
            style={{ left: `${left}%`, width: `${widthPct}%`, minWidth: 2 }}
          />
        );
      })}
      {positionMs != null && positionMs >= w.from && positionMs <= w.to && (
        <div className="absolute inset-y-0 w-0.5 bg-foreground shadow-[0_0_0_1px_var(--background)]" style={{ left: `${pct(w, positionMs)}%` }} />
      )}
    </>
  );
}

/** The whole day in miniature; the highlighted box is the zoomed view. Click or drag to move it. */
function Overview({ recordings, day, view, positionMs, onMove }: { recordings: Recordings; day: TimeWindow; view: TimeWindow; positionMs: number | null; onMove: (center: number) => void }) {
  const ref = useRef<HTMLDivElement>(null);
  const dragging = useRef(false);
  const timeAt = (clientX: number) => {
    const r = ref.current!.getBoundingClientRect();
    return day.from + Math.min(1, Math.max(0, (clientX - r.left) / r.width)) * (day.to - day.from);
  };
  const whole = view.to - view.from >= day.to - day.from - 1000;
  return (
    <div
      ref={ref}
      aria-hidden
      onPointerDown={(e) => {
        dragging.current = true;
        capture(ref.current, e.pointerId);
        onMove(timeAt(e.clientX));
      }}
      onPointerMove={(e) => dragging.current && onMove(timeAt(e.clientX))}
      onPointerUp={() => (dragging.current = false)}
      onPointerCancel={() => (dragging.current = false)}
      className={cn("relative h-3 cursor-pointer touch-none overflow-hidden rounded-sm bg-muted/60 select-none", whole && "invisible")}
      title="Whole day: click or drag to move the zoomed view"
    >
      <Marks recordings={recordings} w={day} positionMs={positionMs} minWidthPct={0.2} compact />
      {(
        <div
          className="absolute inset-y-0 rounded-sm bg-foreground/15 ring-1 ring-foreground/60 ring-inset"
          style={{ left: `${pct(day, view.from)}%`, width: `max(4px, ${pct(day, view.to) - pct(day, view.from)}%)` }}
        />
      )}
    </div>
  );
}

/** Keep receiving a pointer's events after it leaves the element (no-op if the pointer is gone). */
function capture(el: HTMLElement | null, pointerId: number) {
  try {
    el?.setPointerCapture(pointerId);
  } catch {
    /* pointer already released */
  }
}

function useWidth(ref: React.RefObject<HTMLElement | null>) {
  const [width, setWidth] = useState(0);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const ro = new ResizeObserver(([e]) => setWidth(e.contentRect.width));
    ro.observe(el);
    return () => ro.disconnect();
  }, [ref]);
  return width;
}

function useNow(everyMs: number) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), everyMs);
    return () => clearInterval(t);
  }, [everyMs]);
  return now;
}
