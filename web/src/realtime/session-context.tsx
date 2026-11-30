import { createContext, useContext, useEffect, useState, useSyncExternalStore, type ReactNode } from "react";
import { CameraSession, type SessionOptions, type SessionState } from "./camera-session";

const SessionContext = createContext<CameraSession | null>(null);

/** Owns one CameraSession for the subtree: connects on mount, hangs up on unmount. */
export function CameraSessionProvider({ options, children }: { options: SessionOptions; children: ReactNode }) {
  const [session] = useState(() => new CameraSession(options));
  useEffect(() => {
    session.start();
    return () => session.dispose();
  }, [session]);
  return <SessionContext.Provider value={session}>{children}</SessionContext.Provider>;
}

/** The session, for calling actions. */
export function useCameraSession() {
  const s = useContext(SessionContext);
  if (!s) throw new Error("useCameraSession must be used inside <CameraSessionProvider>");
  return s;
}

/**
 * Subscribe to one slice of session state. Return a field (or a value derived
 * from primitives), never a fresh object: that would re-render forever.
 */
export function useSessionState<T>(select: (s: SessionState) => T): T {
  const session = useCameraSession();
  return useSyncExternalStore(session.subscribe, () => select(session.getState()));
}

/** True while the control channel can take commands. */
export const useIsLive = () => useSessionState((s) => s.status === "live");
