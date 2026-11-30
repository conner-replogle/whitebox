import { useQueryClient } from "@tanstack/react-query";
import { AlertCircle } from "lucide-react";
import { useEffect } from "react";
import { toast } from "sonner";
import { AppShell } from "@/components/app-shell";
import { StatusBadge } from "@/components/status-badge";
import { ViewerCount } from "@/components/viewer-count";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { isUnauthorized, queryKeys, useIceServers } from "@/lib/api";
import { CameraSessionProvider, useSessionState } from "@/realtime/session-context";
import { CameraDetailsCard } from "./camera-details-card";
import { ControlsCard } from "./controls-card";
import { MotionEventsCard } from "./motion-events-card";
import { Player } from "./player";
import { RecordingsCard } from "./recordings-card";

// Friendly names until cameras carry their own.
const CAMERA_NAMES: Record<string, string> = { pan: "Pan Cam" };
const cameraName = (id: string) => CAMERA_NAMES[id] ?? id;

const notice = (kind: "error" | "info", message: string) => (kind === "error" ? toast.error(message) : toast.info(message));

export function CameraPage({ cameraId }: { cameraId: string }) {
  const ice = useIceServers();
  const qc = useQueryClient();

  // An expired session shows up here first: send the user back to sign in.
  useEffect(() => {
    if (ice.isError && isUnauthorized(ice.error)) void qc.invalidateQueries({ queryKey: queryKeys.me });
  }, [ice.isError, ice.error, qc]);

  if (ice.isError) {
    return (
      <AppShell>
        <div className="flex flex-col items-center gap-3 py-24 text-center">
          <AlertCircle className="size-6 text-destructive" />
          <p className="text-sm text-muted-foreground">Couldn’t load connection settings: {ice.error.message}</p>
          <Button variant="outline" onClick={() => ice.refetch()}>
            Try again
          </Button>
        </div>
      </AppShell>
    );
  }
  if (ice.isPending) return <CameraPageSkeleton />;

  return (
    <CameraSessionProvider key={cameraId} options={{ cameraId, iceServers: ice.data, onNotice: notice }}>
      <CameraView name={cameraName(cameraId)} />
    </CameraSessionProvider>
  );
}

function CameraView({ name }: { name: string }) {
  const status = useSessionState((s) => s.status);
  const viewers = useSessionState((s) => s.viewers);

  return (
    <AppShell>
      <PageLayout
        heading={
          <>
            <h1 className="font-heading text-xl font-semibold tracking-tight">{name}</h1>
            <StatusBadge status={status} />
            {status === "live" && viewers && <ViewerCount viewers={viewers} />}
          </>
        }
        main={
          <>
            <Player />
            <RecordingsCard />
          </>
        }
        aside={
          <>
            <ControlsCard />
            <MotionEventsCard />
            <CameraDetailsCard />
          </>
        }
      />
    </AppShell>
  );
}

/** Two-column page: wide main column, fixed-width aside (stacked on small screens). */
function PageLayout({ heading, main, aside }: { heading: React.ReactNode; main: React.ReactNode; aside: React.ReactNode }) {
  return (
    <div className="flex flex-col gap-4 lg:gap-6">
      <div className="flex min-h-8 flex-wrap items-center gap-3">{heading}</div>
      <div className="grid gap-4 lg:grid-cols-[minmax(0,1fr)_20rem] lg:gap-6">
        <div className="flex min-w-0 flex-col gap-4 lg:gap-6">{main}</div>
        <aside className="flex flex-col gap-4 lg:gap-6">{aside}</aside>
      </div>
    </div>
  );
}

function CameraPageSkeleton() {
  return (
    <AppShell>
      <PageLayout
        heading={<Skeleton className="h-7 w-40" />}
        main={
          <>
            <Skeleton className="aspect-video w-full rounded-xl" />
            <Skeleton className="h-36 w-full rounded-xl" />
          </>
        }
        aside={
          <>
            <Skeleton className="h-72 w-full rounded-xl" />
            <Skeleton className="h-48 w-full rounded-xl" />
          </>
        }
      />
    </AppShell>
  );
}
