import { Pause, Play, Radio, RefreshCw, VideoOff } from "lucide-react";
import { useState } from "react";
import { EmptyState } from "@/components/empty-state";
import { IconButton } from "@/components/icon-button";
import { Button } from "@/components/ui/button";
import { Card, CardAction, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Skeleton } from "@/components/ui/skeleton";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { formatClock } from "@/lib/format";
import { useCameraSession, useIsLive, useSessionState } from "@/realtime/session-context";
import { Timeline } from "./timeline";

export function RecordingsCard() {
  const session = useCameraSession();
  const live = useIsLive();
  const recordings = useSessionState((s) => s.recordings);
  const recordingEnabled = useSessionState((s) => s.camera?.recording ?? null);
  const positionMs = useSessionState((s) => s.playback?.positionMs ?? null);
  const playback = useSessionState((s) => s.mode === "playback");
  const [refreshing, setRefreshing] = useState(false);

  const refresh = async () => {
    setRefreshing(true);
    await session.refreshRecordings();
    setRefreshing(false);
  };

  return (
    <Card>
      <CardHeader>
        <CardTitle>Recordings</CardTitle>
        <CardDescription>
          {recordings ? "Last 24 hours · scroll or pinch to zoom, drag to pan, click to play" : "Recorded video on the camera’s SD card"}
        </CardDescription>
        <CardAction>
          <IconButton label="Refresh recordings" onClick={refresh} disabled={!live || refreshing}>
            <RefreshCw className={refreshing ? "animate-spin" : undefined} />
          </IconButton>
        </CardAction>
      </CardHeader>
      <CardContent className="flex flex-col gap-4">
        {recordingEnabled === false ? (
          <EmptyState icon={VideoOff} title="Recording is off">
            This camera isn’t recording, so there’s nothing to play back.
          </EmptyState>
        ) : recordings ? (
          <Timeline recordings={recordings} positionMs={playback ? positionMs : null} disabled={!live} onSeek={(ms) => void session.play(ms)} />
        ) : live ? (
          <Skeleton className="h-32 w-full" />
        ) : (
          <p className="py-4 text-center text-sm text-muted-foreground">Recordings appear once the camera is connected.</p>
        )}
        {playback && <PlaybackControls />}
      </CardContent>
    </Card>
  );
}

const SPEEDS = [1, 2, 4, 8];

function PlaybackControls() {
  const session = useCameraSession();
  const paused = useSessionState((s) => s.playback?.paused ?? false);
  const speed = useSessionState((s) => s.playback?.speed ?? 1);
  const position = useSessionState((s) => s.playback?.positionMs ?? null);
  return (
    <div className="flex flex-wrap items-center gap-2 rounded-lg border bg-muted/40 p-2" role="group" aria-label="Playback">
      <IconButton label={paused ? "Resume" : "Pause"} onClick={() => void (paused ? session.resume() : session.pause())}>
        {paused ? <Play /> : <Pause />}
      </IconButton>
      <span className="min-w-20 font-mono text-sm tabular-nums">{position != null ? formatClock(position) : "—"}</span>
      <ToggleGroup
        type="single"
        size="sm"
        variant="outline"
        spacing={0}
        aria-label="Playback speed"
        value={String(speed)}
        onValueChange={(v) => v && void session.setSpeed(Number(v))}
      >
        {SPEEDS.map((s) => (
          <ToggleGroupItem key={s} value={String(s)} aria-label={`${s}× speed`} className="px-2.5 tabular-nums">
            {s}×
          </ToggleGroupItem>
        ))}
      </ToggleGroup>
      <Button variant="secondary" size="sm" className="ml-auto" onClick={() => void session.goLive()}>
        <Radio /> Back to live
      </Button>
    </div>
  );
}
