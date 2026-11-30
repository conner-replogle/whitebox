import { Activity, AlertTriangle, Loader2, Maximize, Mic, Minimize, RefreshCw, Volume2, VolumeX, VideoOff } from "lucide-react";
import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import { IconButton } from "@/components/icon-button";
import { STATUS } from "@/components/status-badge";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { formatClock } from "@/lib/format";
import { cn } from "@/lib/utils";
import { useCameraSession, useSessionState } from "@/realtime/session-context";

export function Player() {
  const session = useCameraSession();
  const stream = useSessionState((s) => s.stream);
  const status = useSessionState((s) => s.status);
  const message = useSessionState((s) => s.message);
  const mode = useSessionState((s) => s.mode);
  const position = useSessionState((s) => s.playback?.positionMs ?? null);
  const motion = useSessionState((s) => s.motion);
  const talkback = useSessionState((s) => s.camera?.talkback ?? false);

  const stageRef = useRef<HTMLDivElement>(null);
  const videoRef = useRef<HTMLVideoElement>(null);
  const [muted, setMuted] = useState(true); // autoplay requires starting muted
  const fullscreen = useFullscreen();

  useEffect(() => {
    if (videoRef.current) videoRef.current.srcObject = stream;
  }, [stream]);
  useEffect(() => {
    if (videoRef.current) videoRef.current.muted = muted;
  }, [muted]);

  const live = status === "live";

  return (
    <Card className="gap-0 py-0">
      <div ref={stageRef} className="relative aspect-video overflow-hidden bg-black [&:fullscreen]:aspect-auto">
        <video ref={videoRef} autoPlay playsInline muted className="size-full object-contain" />

        <div className="pointer-events-none absolute inset-x-0 top-0 flex items-start gap-2 p-3">
          {mode === "playback" && (
            <Badge className="bg-recording text-white">Playback{position != null && ` · ${formatClock(position)}`}</Badge>
          )}
          {motion && (
            <Badge className="ml-auto gap-1.5 bg-motion text-black">
              <Activity /> Motion
            </Badge>
          )}
        </div>

        {!live && <StageOverlay status={status} message={message} onRetry={() => session.reconnect()} />}
      </div>

      <div className="flex items-center gap-1 border-t p-2">
        <IconButton label={muted ? "Unmute" : "Mute"} onClick={() => setMuted((m) => !m)} disabled={!live}>
          {muted ? <VolumeX /> : <Volume2 />}
        </IconButton>
        {talkback && <TalkButton disabled={!live || mode === "playback"} />}
        <StreamStats />
        <div className="ml-auto flex items-center gap-1">
          <IconButton label="Reconnect" onClick={() => session.reconnect()} disabled={status === "offline"}>
            <RefreshCw />
          </IconButton>
          <IconButton label={fullscreen.active ? "Exit full screen" : "Full screen"} onClick={() => fullscreen.toggle(stageRef.current)}>
            {fullscreen.active ? <Minimize /> : <Maximize />}
          </IconButton>
        </div>
      </div>
    </Card>
  );
}

function StageOverlay({ status, message, onRetry }: { status: keyof typeof STATUS; message: string | null; onRetry: () => void }) {
  const busy = status === "connecting" || status === "reconnecting";
  const Icon = busy ? Loader2 : status === "offline" ? VideoOff : AlertTriangle;
  return (
    <div className="absolute inset-0 flex flex-col items-center justify-center gap-3 bg-black/70 p-6 text-center text-white" role="status">
      <Icon className={cn("size-8 opacity-80", busy && "animate-spin")} />
      <div className="flex flex-col gap-1">
        <p className="font-medium">{STATUS[status].label}</p>
        {message && <p className="text-sm text-white/70">{message}</p>}
      </div>
      {status === "error" && (
        <Button size="sm" variant="secondary" onClick={onRetry}>
          Try again
        </Button>
      )}
    </div>
  );
}

function StreamStats() {
  const stats = useSessionState((s) => s.stats);
  if (!stats) return null;
  return (
    <span className="ml-2 hidden truncate font-mono text-xs text-muted-foreground tabular-nums sm:inline">
      {stats.width && stats.height ? `${stats.width}×${stats.height}` : "—"} · {stats.fps} fps · {stats.kbps} kbps
    </span>
  );
}

/** Push to talk: hold with pointer, or Space/Enter while focused. */
function TalkButton({ disabled }: { disabled: boolean }) {
  const session = useCameraSession();
  const talking = useSessionState((s) => s.talking);
  const onKey = (down: boolean) => (e: KeyboardEvent) => {
    if (e.key !== " " && e.key !== "Enter") return;
    e.preventDefault();
    if (down && !e.repeat) void session.startTalk();
    if (!down) session.stopTalk();
  };
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button
          variant={talking ? "destructive" : "ghost"}
          size="sm"
          disabled={disabled}
          aria-pressed={talking}
          onPointerDown={() => void session.startTalk()}
          onPointerUp={() => session.stopTalk()}
          onPointerLeave={() => session.stopTalk()}
          onPointerCancel={() => session.stopTalk()}
          onKeyDown={onKey(true)}
          onKeyUp={onKey(false)}
          onContextMenu={(e) => e.preventDefault()}
          className="touch-none select-none"
        >
          <Mic /> {talking ? "Talking…" : "Hold to talk"}
        </Button>
      </TooltipTrigger>
      <TooltipContent>Speak through the camera’s speaker</TooltipContent>
    </Tooltip>
  );
}

function useFullscreen() {
  const [active, setActive] = useState(false);
  useEffect(() => {
    const on = () => setActive(document.fullscreenElement != null);
    document.addEventListener("fullscreenchange", on);
    return () => document.removeEventListener("fullscreenchange", on);
  }, []);
  return {
    active,
    toggle: (el: HTMLElement | null) => {
      if (document.fullscreenElement) void document.exitFullscreen();
      else void el?.requestFullscreen();
    },
  };
}
