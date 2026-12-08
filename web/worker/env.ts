import type { Hub } from "./hub/Hub.ts";
import type { ApnsEnv } from "./services/apns.ts";

/** Cloudflare Worker bindings and environment variables. */
export type Bindings = Env &
	ApnsEnv & {
		/** Optional Cloudflare TURN key (Realtime -> TURN) for devices behind strict NATs. */
		TURN_KEY_ID?: string;
		TURN_KEY_API_TOKEN?: string;
		/** Cloudflare R2 bucket for E2E encrypted recordings, manifests, and HPKE keyrings. */
		RECORDINGS?: R2Bucket;
		/** Cloudflare D1 database for app feedback & debug diagnostics. */
		FEEDBACK_DB?: D1Database;
		/** Admin password/token for the /feedback diagnostics dashboard. */
		DASH_TOKEN?: string;
		/** Default per-camera E2E cloud storage quota (MiB). */
		DEFAULT_CLOUD_QUOTA_MB?: string;
		/** Maximum per-camera E2E cloud storage quota (MiB). */
		MAX_CLOUD_QUOTA_MB?: string;
	};

/** Durable Object environment subset required by `Hub`. */
export interface HubEnv extends ApnsEnv {
	CF_VERSION: WorkerVersionMetadata;
	DEFAULT_CLOUD_QUOTA_MB?: string;
	MAX_CLOUD_QUOTA_MB?: string;
}

/** Authenticated camera identity verified locally inside the Worker (0 DO RPCs). */
export interface LocalCameraAuth {
	camera: string;
	nonce: { n: string; t: number } | null;
}

/** Authenticated caller allowed to read a camera's cloud resources. */
export type CloudActor = { kind: "camera"; id: string } | { kind: "device"; id: string };

/** Hono per-request context variables populated by route middlewares. */
export interface AppVariables {
	recordings: R2Bucket;
	feedbackDb: D1Database;
	cameraAuth: LocalCameraAuth;
	cloudActor: CloudActor;
}

export type AppEnv = {
	Bindings: Bindings;
	Variables: AppVariables;
};

/** Single location for now; a location's hub can hold several cameras. */
export const DEFAULT_LOCATION = "home";

export function getHub(env: Pick<Bindings, "HUB">): DurableObjectStub<Hub> {
	return env.HUB.get(env.HUB.idFromName(DEFAULT_LOCATION)) as DurableObjectStub<Hub>;
}
