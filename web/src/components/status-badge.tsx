import { Badge } from "@/components/ui/badge";
import { cn } from "@/lib/utils";
import type { StreamStatus } from "@/realtime/camera-session";

// The single source of truth for how a connection status looks. Anything that
// shows a status (header, player overlay) goes through here.
export const STATUS: Record<StreamStatus, { label: string; dot: string; pulse?: boolean }> = {
  live: { label: "Live", dot: "bg-live", pulse: true },
  connecting: { label: "Connecting", dot: "bg-muted-foreground", pulse: true },
  reconnecting: { label: "Reconnecting", dot: "bg-motion", pulse: true },
  offline: { label: "Offline", dot: "bg-muted-foreground" },
  error: { label: "Error", dot: "bg-destructive" },
};

export function StatusDot({ className, pulse }: { className?: string; pulse?: boolean }) {
  return (
    <span className="relative flex size-2" aria-hidden>
      {pulse && <span className={cn("absolute inline-flex size-full animate-ping rounded-full opacity-60", className)} />}
      <span className={cn("relative inline-flex size-2 rounded-full", className)} />
    </span>
  );
}

export function StatusBadge({ status, className }: { status: StreamStatus; className?: string }) {
  const s = STATUS[status];
  return (
    <Badge variant="outline" className={cn("gap-1.5", className)}>
      <StatusDot className={s.dot} pulse={s.pulse} />
      {s.label}
    </Badge>
  );
}
