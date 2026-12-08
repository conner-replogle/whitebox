import { createMiddleware } from "hono/factory";
import { type AppEnv, type Bindings, type CloudActor, getHub, type LocalCameraAuth } from "../env.ts";
import { getCookie, jsonError } from "../lib/http.ts";
import { safeEqual, verifyCameraToken } from "./crypto.ts";
import { extractCameraToken, extractDeviceToken, hasBearer } from "./headers.ts";

export const DASH_COOKIE_NAME = "wb_dash";

/**
 * Verify a camera's self-certifying ECDSA P-256 token (or legacy bearer) locally
 * inside the Worker (0 DO RPCs). Nonce replay protection is enforced atomically
 * inside the single subsequent Hub RPC (`cloudCommitPut`, etc.).
 */
export async function authenticateCameraLocal(req: Request, env: Bindings): Promise<LocalCameraAuth | null> {
	const token = extractCameraToken(req);
	if (token) {
		const verified = await verifyCameraToken(token);
		if (!verified) return null;
		return { camera: verified.camera, nonce: { n: verified.nonce, t: verified.t } };
	}
	if (await hasBearer(req, env.CAMERA_TOKEN)) {
		return { camera: env.CAMERA_ID, nonce: null };
	}
	return null;
}

/** Verify a camera via the Hub DO (consumes its nonce immediately). */
export async function authenticateCameraRemote(req: Request, env: Bindings): Promise<string | null> {
	const token = extractCameraToken(req);
	if (token) return getHub(env).verifyCameraAuth(token);
	if (await hasBearer(req, env.CAMERA_TOKEN)) return env.CAMERA_ID;
	return null;
}

/** Authenticate either the camera itself or a paired device for `camera`. */
export async function authenticateCameraOrDevice(
	req: Request,
	env: Bindings,
	camera: string,
): Promise<CloudActor | null> {
	const cam = await authenticateCameraRemote(req, env);
	if (cam) {
		if (!camera || cam === camera) return { kind: "camera", id: cam };
		return null;
	}
	const devToken = extractDeviceToken(req);
	if (devToken && camera) {
		const deviceId = await getHub(env).verifyDevice(camera, devToken, "cloud");
		if (deviceId) return { kind: "device", id: deviceId };
	}
	return null;
}

/** Check whether a request carries a valid dashboard admin Bearer token or session cookie. */
export async function isDashboardAuthenticated(req: Request, env: Bindings): Promise<boolean> {
	const secret = env.DASH_TOKEN ?? "";
	if (!secret) return false;
	if (await hasBearer(req, secret)) return true;
	const cookie = getCookie(req, DASH_COOKIE_NAME);
	return cookie ? safeEqual(cookie, secret) : false;
}

// ─────────────────────────── Hono Middlewares ─────────────────────────────

/** Ensure R2 `RECORDINGS` binding is configured, exposing it as `c.get("recordings")`. */
export const requireRecordingsBucket = createMiddleware<AppEnv>(async (c, next) => {
	if (!c.env.RECORDINGS) {
		return jsonError(c, "cloud storage not configured", 503);
	}
	c.set("recordings", c.env.RECORDINGS);
	await next();
});

/** Ensure D1 `FEEDBACK_DB` binding is configured, exposing it as `c.get("feedbackDb")`. */
export const requireFeedbackDb = createMiddleware<AppEnv>(async (c, next) => {
	if (!c.env.FEEDBACK_DB) {
		return jsonError(c, "feedback database not configured", 503);
	}
	c.set("feedbackDb", c.env.FEEDBACK_DB);
	await next();
});

/** Authenticate a camera locally (0 DO RPCs) and attach `c.get("cameraAuth")`. */
export const requireCameraLocal = createMiddleware<AppEnv>(async (c, next) => {
	const auth = await authenticateCameraLocal(c.req.raw, c.env);
	if (!auth) {
		return jsonError(c, "unauthorized", 401);
	}
	c.set("cameraAuth", auth);
	await next();
});

/** Authenticate the feedback diagnostics admin dashboard via Bearer token or cookie. */
export const requireDashboardAdmin = createMiddleware<AppEnv>(async (c, next) => {
	if (!(await isDashboardAuthenticated(c.req.raw, c.env))) {
		return jsonError(c, "unauthorized", 401);
	}
	await next();
});
