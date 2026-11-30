import { Activity } from "lucide-react";
import { useMemo } from "react";
import { EmptyState } from "@/components/empty-state";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { formatClock, formatDuration, formatRelative } from "@/lib/format";
import { cn } from "@/lib/utils";
import { useCameraSession, useIsLive, useSessionState } from "@/realtime/session-context";
import { MOTION_LEAD_MS } from "./timeline-window";

const MAX_EVENTS = 50;

export function MotionEventsCard() {
  const session = useCameraSession();
  const live = useIsLive();
  const motion = useSessionState((s) => s.recordings?.motion ?? null);
  const position = useSessionState((s) => (s.mode === "playback" ? (s.playback?.positionMs ?? null) : null));
  const events = useMemo(() => (motion ? [...motion].sort((a, b) => b.start_ms - a.start_ms).slice(0, MAX_EVENTS) : []), [motion]);

  return (
    <Card>
      <CardHeader>
        <CardTitle>Motion</CardTitle>
        <CardDescription>{events.length ? `${events.length} event${events.length === 1 ? "" : "s"} · select one to replay it` : "Events detected by the camera"}</CardDescription>
      </CardHeader>
      <CardContent className="px-2">
        {events.length === 0 ? (
          <EmptyState icon={Activity} title="No motion yet" className="py-6">
            {motion ? "Nothing has moved in view recently." : "Events load once the camera is connected."}
          </EmptyState>
        ) : (
          <ul className="flex max-h-80 flex-col overflow-y-auto">
            {events.map((m) => {
              const active = position != null && position >= m.start_ms - MOTION_LEAD_MS && position <= m.end_ms;
              return (
                <li key={m.start_ms}>
                  <button
                    type="button"
                    disabled={!live}
                    aria-current={active || undefined}
                    onClick={() => void session.play(m.start_ms - MOTION_LEAD_MS)}
                    className={cn(
                      "flex w-full items-center gap-3 rounded-md px-2 py-2 text-left text-sm outline-none transition-colors hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-60",
                      active && "bg-muted",
                    )}
                  >
                    <span className="size-2 shrink-0 rounded-full bg-motion" aria-hidden />
                    <span className="flex min-w-0 flex-1 flex-col">
                      <span className="font-medium tabular-nums">{formatClock(m.start_ms)}</span>
                      <span className="text-xs text-muted-foreground">{formatRelative(m.start_ms)}</span>
                    </span>
                    <span className="text-xs text-muted-foreground tabular-nums">{formatDuration(m.end_ms - m.start_ms)}</span>
                  </button>
                </li>
              );
            })}
          </ul>
        )}
      </CardContent>
    </Card>
  );
}
