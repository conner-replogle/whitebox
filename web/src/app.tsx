import { AlertCircle, Loader2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { LoginPage } from "@/features/auth/login-page";
import { CameraPage } from "@/features/camera/camera-page";
import { isUnauthorized, useMe } from "@/lib/api";

/** Auth gate: the session decides between the login page and the camera. */
export function App() {
  const me = useMe();

  if (me.isPending) return <FullPage><Loader2 className="size-6 animate-spin text-muted-foreground" aria-label="Loading" /></FullPage>;
  if (me.isError && isUnauthorized(me.error)) return <LoginPage />;
  if (me.isError) {
    return (
      <FullPage>
        <AlertCircle className="size-6 text-destructive" />
        <p className="text-sm text-muted-foreground">Couldn’t reach Whitebox: {me.error.message}</p>
        <Button variant="outline" onClick={() => me.refetch()}>
          Try again
        </Button>
      </FullPage>
    );
  }
  // One camera per account for now.
  return <CameraPage cameraId={me.data.cameras[0]} />;
}

function FullPage({ children }: { children: React.ReactNode }) {
  return <div className="flex min-h-dvh flex-col items-center justify-center gap-3 p-4 text-center">{children}</div>;
}
