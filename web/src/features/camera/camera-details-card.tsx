import { PropertyList } from "@/components/property-list";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { useSessionState } from "@/realtime/session-context";

export function CameraDetailsCard() {
  const camera = useSessionState((s) => s.camera);
  const stats = useSessionState((s) => s.stats);
  const dash = "—";
  return (
    <Card>
      <CardHeader>
        <CardTitle>Details</CardTitle>
      </CardHeader>
      <CardContent>
        <PropertyList
          items={[
            { label: "Firmware", value: camera?.version ?? dash },
            { label: "Viewers", value: camera?.viewers ?? dash },
            { label: "Recording", value: camera ? (camera.recording ? "On" : "Off") : dash },
            { label: "Talk-back", value: camera ? (camera.talkback ? "Supported" : "Not supported") : dash },
            { label: "Resolution", value: stats?.width && stats.height ? `${stats.width}×${stats.height}` : dash },
            { label: "Frame rate", value: stats ? `${stats.fps} fps` : dash },
            { label: "Bitrate", value: stats ? `${stats.kbps} kbps` : dash },
          ]}
        />
      </CardContent>
    </Card>
  );
}
