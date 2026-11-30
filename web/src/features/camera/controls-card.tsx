import { ArrowDown, ArrowLeft, ArrowRight, ArrowUp, Moon, Square, Sun, SunMoon } from "lucide-react";
import { useEffect } from "react";
import type { NightMode } from "@proto";
import { IconButton } from "@/components/icon-button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Label } from "@/components/ui/label";
import { Separator } from "@/components/ui/separator";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { useCameraSession, useIsLive, useSessionState } from "@/realtime/session-context";

export function ControlsCard() {
  return (
    <Card>
      <CardHeader>
        <CardTitle>Controls</CardTitle>
        <CardDescription>Point the camera and choose its night mode.</CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-5">
        <PtzPad />
        <Separator />
        <NightModeControl />
      </CardContent>
    </Card>
  );
}

// Motor steps per press (same as the camera's own app).
const PAN_STEP = 300;
const TILT_STEP = 150;
const MOVES = {
  up: { pan: 0, tilt: TILT_STEP, key: "ArrowUp", label: "Tilt up", icon: ArrowUp },
  left: { pan: -PAN_STEP, tilt: 0, key: "ArrowLeft", label: "Pan left", icon: ArrowLeft },
  right: { pan: PAN_STEP, tilt: 0, key: "ArrowRight", label: "Pan right", icon: ArrowRight },
  down: { pan: 0, tilt: -TILT_STEP, key: "ArrowDown", label: "Tilt down", icon: ArrowDown },
} as const;
const KEY_GLYPH: Record<string, string> = { ArrowUp: "↑", ArrowLeft: "←", ArrowRight: "→", ArrowDown: "↓" };

function PtzPad() {
  const session = useCameraSession();
  const live = useIsLive();
  const playback = useSessionState((s) => s.mode === "playback");
  const enabled = live && !playback;

  // Arrow keys move the camera when nothing else has focus.
  useEffect(() => {
    if (!enabled) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.repeat || e.altKey || e.ctrlKey || e.metaKey || document.activeElement !== document.body) return;
      const move = Object.values(MOVES).find((m) => m.key === e.key);
      if (!move) return;
      e.preventDefault();
      void session.ptz(move.pan, move.tilt);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [enabled, session]);

  const btn = (dir: keyof typeof MOVES) => {
    const m = MOVES[dir];
    return (
      <IconButton
        variant="outline"
        size="icon-lg"
        label={m.label}
        hint={KEY_GLYPH[m.key]}
        disabled={!enabled}
        onClick={() => void session.ptz(m.pan, m.tilt)}
      >
        <m.icon />
      </IconButton>
    );
  };

  return (
    <div className="flex flex-col gap-3">
      <Label>Pan &amp; tilt</Label>
      <div className="grid grid-cols-3 place-items-center gap-2 self-center" role="group" aria-label="Pan and tilt">
        <span />
        {btn("up")}
        <span />
        {btn("left")}
        <IconButton variant="secondary" size="icon-lg" label="Stop" disabled={!enabled} onClick={() => void session.ptzStop()}>
          <Square className="fill-current" />
        </IconButton>
        {btn("right")}
        <span />
        {btn("down")}
        <span />
      </div>
      {playback && <p className="text-center text-xs text-muted-foreground">Return to live to move the camera.</p>}
    </div>
  );
}

const NIGHT_MODES: { value: NightMode; label: string; icon: typeof Sun }[] = [
  { value: "auto", label: "Auto", icon: SunMoon },
  { value: "day", label: "Day", icon: Sun },
  { value: "night", label: "Night", icon: Moon },
];

function NightModeControl() {
  const session = useCameraSession();
  const live = useIsLive();
  const mode = useSessionState((s) => s.camera?.night ?? null);
  return (
    <div className="flex flex-col gap-3">
      <Label id="night-label">Night vision</Label>
      <ToggleGroup
        type="single"
        variant="outline"
        spacing={0}
        className="w-full"
        aria-labelledby="night-label"
        value={mode ?? ""}
        disabled={!live}
        onValueChange={(v) => v && void session.setNight(v as NightMode)}
      >
        {NIGHT_MODES.map((m) => (
          <ToggleGroupItem key={m.value} value={m.value} className="flex-1">
            <m.icon /> {m.label}
          </ToggleGroupItem>
        ))}
      </ToggleGroup>
    </div>
  );
}
