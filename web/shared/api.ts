// JSON shapes of the HTTP API (worker/index.ts), shared with the React client.
// The realtime protocol (hub WebSocket + control channel) lives in proto/ts.

export type IceServer = { urls: string | string[]; username?: string; credential?: string };

export type ApiError = { error: string };
export type LoginBody = { password: string };
export type OkResponse = { ok: true };
export type MeResponse = { ok: true; cameras: string[] };
export type IceResponse = { iceServers: IceServer[] };
export type VersionResponse = { build: string };
