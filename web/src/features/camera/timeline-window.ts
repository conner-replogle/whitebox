// Pure time-window math for the recordings timeline: the day it covers, the
// zoomed view inside it, and tick placement. No React here.

export const SEC = 1000;
export const MIN = 60 * SEC;
export const HOUR = 60 * MIN;
export const DAY = 24 * HOUR;

/** Narrowest zoom: one minute across the whole bar. */
export const MIN_SPAN = MIN;

/** Motion events start playback a little before the motion did. */
export const MOTION_LEAD_MS = 3000;

export interface TimeWindow {
  from: number;
  to: number;
}

export const ZOOM_PRESETS = [
  { label: "24h", span: DAY },
  { label: "6h", span: 6 * HOUR },
  { label: "1h", span: HOUR },
  { label: "10m", span: 10 * MIN },
  { label: "1m", span: MIN },
] as const;

const spanOf = (w: TimeWindow) => w.to - w.from;

/** Keep `v` inside `bounds`, at least MIN_SPAN wide, at most the whole bounds. */
export function clampView(v: TimeWindow, bounds: TimeWindow): TimeWindow {
  const span = Math.min(spanOf(bounds), Math.max(MIN_SPAN, spanOf(v)));
  const from = Math.min(bounds.to - span, Math.max(bounds.from, v.from));
  return { from, to: from + span };
}

/** Zoom by `factor` (<1 in, >1 out) keeping `anchor` at the same spot on screen. */
export function zoomAt(v: TimeWindow, bounds: TimeWindow, anchor: number, factor: number): TimeWindow {
  const span = Math.min(spanOf(bounds), Math.max(MIN_SPAN, spanOf(v) * factor));
  const frac = (anchor - v.from) / spanOf(v);
  return clampView({ from: anchor - frac * span, to: anchor - frac * span + span }, bounds);
}

/** A view of `span` centred on `at`. */
export function centerOn(bounds: TimeWindow, at: number, span: number): TimeWindow {
  return clampView({ from: at - span / 2, to: at + span / 2 }, bounds);
}

export const panBy = (v: TimeWindow, bounds: TimeWindow, ms: number) => clampView({ from: v.from + ms, to: v.to + ms }, bounds);

/** Position of `ms` in the window, in percent. */
export const pct = (w: TimeWindow, ms: number) => ((ms - w.from) / spanOf(w)) * 100;

const STEPS = [5 * SEC, 10 * SEC, 15 * SEC, 30 * SEC, MIN, 2 * MIN, 5 * MIN, 10 * MIN, 15 * MIN, 30 * MIN, HOUR, 2 * HOUR, 3 * HOUR, 6 * HOUR];

/** Tick times on local-clock boundaries, at most `max` of them, and their step. */
export function ticks(w: TimeWindow, max = 6): { times: number[]; step: number } {
  const step = STEPS.find((s) => spanOf(w) / s <= max) ?? 6 * HOUR;
  const tz = new Date(w.from).getTimezoneOffset() * MIN;
  const times: number[] = [];
  // getTimezoneOffset() is UTC − local, so local wall-clock ms = t − tz.
  for (let t = Math.ceil((w.from - tz) / step) * step + tz; t <= w.to; t += step) times.push(t);
  return { times, step };
}

/** Tick label: seconds when zoomed in, the weekday at midnight, else hh:mm. */
export function tickLabel(t: number, step: number) {
  const d = new Date(t);
  if (step < MIN) return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" });
  if (d.getHours() === 0 && d.getMinutes() === 0) return d.toLocaleDateString([], { weekday: "short", day: "numeric" });
  return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

/** "24 hours", "45 minutes", "1 minute". */
export function describeSpan(ms: number) {
  if (ms >= 2 * HOUR) return `${Math.round(ms / HOUR)} hours`;
  if (ms >= 2 * MIN) return `${Math.round(ms / MIN)} minutes`;
  if (ms >= MIN) return "1 minute";
  return `${Math.round(ms / SEC)} seconds`;
}
