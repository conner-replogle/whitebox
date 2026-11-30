// Typed client for the HTTP API (worker/index.ts) plus the React Query hooks
// the app uses. Realtime traffic goes through src/realtime instead.
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { ApiError, IceResponse, LoginBody, MeResponse, OkResponse } from "@shared/api";

export class HttpError extends Error {
  status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

async function request<T>(path: string, init: RequestInit = {}): Promise<T> {
  const res = await fetch(`/api/${path}`, {
    ...init,
    credentials: "same-origin",
    headers: { "Content-Type": "application/json", ...init.headers },
  });
  const body = (await res.json().catch(() => ({}))) as T | ApiError;
  if (!res.ok) throw new HttpError(res.status, (body as ApiError).error || res.statusText);
  return body as T;
}

export const api = {
  me: () => request<MeResponse>("me"),
  ice: () => request<IceResponse>("ice"),
  login: (body: LoginBody) => request<OkResponse>("login", { method: "POST", body: JSON.stringify(body) }),
  logout: () => request<OkResponse>("logout", { method: "POST" }),
};

export const queryKeys = {
  me: ["me"] as const,
  ice: ["ice"] as const,
};

export const isUnauthorized = (e: unknown) => e instanceof HttpError && e.status === 401;

/** The signed-in session; a 401 error means "show the login page". */
export function useMe() {
  return useQuery({ queryKey: queryKeys.me, queryFn: api.me, staleTime: Infinity });
}

export function useIceServers() {
  // TURN credentials last 24 h; refresh well before that.
  return useQuery({ queryKey: queryKeys.ice, queryFn: api.ice, staleTime: 6 * 3600 * 1000, select: (r) => r.iceServers });
}

export function useLogin() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: api.login,
    onSuccess: () => qc.invalidateQueries({ queryKey: queryKeys.me }),
  });
}

export function useLogout() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: api.logout,
    onSettled: () => {
      qc.removeQueries();
      void qc.invalidateQueries({ queryKey: queryKeys.me });
    },
  });
}
