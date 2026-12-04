// Who may use the relay. Security does not depend on this (everything between
// a device and the camera is sealed end to end, docs/security.md); it keeps
// strangers off the hub and the TURN credentials.
//
// * Camera: `Authorization: WhiteboxCamera <token>`, token =
//   b64u({"k":<b64u sig_pub>,"t":<unix ms>,"n":<nonce>}) "." b64u(ECDSA P-256
//   r‖s over "whitebox.v2 camera-auth\0" + the first part), signed with the
//   camera's identity key. Self-certifying: the camera is named key_id(k), so
//   only the key's holder can be that camera, and nothing is registered or
//   shared. (Legacy: `Authorization: Bearer <CAMERA_TOKEN>` is the camera
//   named CAMERA_ID, while a camera paired under that name still uses it.)
// * Paired device: `Authorization: Whitebox <token>`, token =
//   b64u({"d":<device id>,"t":<unix ms>,"c":<camera hub id>,"p":"ws"|"ice","n":<nonce>})
//   "." b64u(ECDSA P-256 r‖s over "whitebox.v2 hub-auth\0" + the first part),
//   checked against the device's signing key in the camera's registry (see
//   wb-trust's hubauth.rs). A token is for one camera and one endpoint, and
//   the hub refuses its nonce a second time, so a captured token is useless.

const enc = new TextEncoder();
const MAX_SKEW_MS = 5 * 60 * 1000;

/** Constant-time string compare (hashes both sides so lengths never leak). */
export async function safeEqual(a: string, b: string): Promise<boolean> {
	const [ha, hb] = await Promise.all([
		crypto.subtle.digest("SHA-256", enc.encode(a)),
		crypto.subtle.digest("SHA-256", enc.encode(b)),
	]);
	return crypto.subtle.timingSafeEqual(ha, hb);
}

export async function hasBearer(req: Request, token: string): Promise<boolean> {
	const h = req.headers.get("Authorization") ?? "";
	if (!h.startsWith("Bearer ") || !token) return false;
	return safeEqual(h.slice(7), token);
}

/** The device token from `Authorization: Whitebox <token>`, if any. */
export function deviceToken(req: Request): string | null {
	const h = req.headers.get("Authorization") ?? "";
	return h.startsWith("Whitebox ") ? h.slice(9).trim() : null;
}

/** `Authorization: WhiteboxCamera <token>`, if any. */
export function cameraToken(req: Request): string | null {
	const h = req.headers.get("Authorization") ?? "";
	return h.startsWith("WhiteboxCamera ") ? h.slice(15).trim() : null;
}

export function b64u(b: Uint8Array): string {
	let bin = "";
	for (const x of b) bin += String.fromCharCode(x);
	return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

/** A key's id, as wb-trust computes it: b64u(SHA-256(sig_pub)[0..16]). */
export async function keyId(sigPub: Uint8Array<ArrayBuffer>): Promise<string> {
	return b64u(new Uint8Array(await crypto.subtle.digest("SHA-256", sigPub)).slice(0, 16));
}

export function fromB64u(s: string): Uint8Array<ArrayBuffer> {
	const b64 = s.replace(/-/g, "+").replace(/_/g, "/") + "===".slice((s.length + 3) % 4);
	const bin = atob(b64);
	const out = new Uint8Array(bin.length);
	for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
	return out;
}

export type Purpose = "ws" | "ice";
export interface VerifiedToken {
	device: string;
	nonce: string;
	/** Token time (ms): the nonce must be remembered until `t + MAX_SKEW_MS`. */
	t: number;
}
export { MAX_SKEW_MS };

/** Verify a device token for `camera`'s `purpose` endpoint; `keyOf` gives a
 * registered device's signing key (b64u X9.63). The caller must still refuse
 * a nonce it has seen. */
export async function verifyDeviceToken(
	token: string,
	camera: string,
	purpose: Purpose,
	keyOf: (id: string) => string | null,
): Promise<VerifiedToken | null> {
	try {
		const [payload, sig] = token.split(".");
		if (!payload || !sig) return null;
		const p = JSON.parse(new TextDecoder().decode(fromB64u(payload))) as { d?: unknown; t?: unknown; c?: unknown; p?: unknown; n?: unknown };
		if (typeof p.d !== "string" || typeof p.t !== "number") return null;
		if (Math.abs(Date.now() - p.t) > MAX_SKEW_MS) return null;
		if (p.c !== camera || p.p !== purpose) return null;
		if (typeof p.n !== "string" || !/^[A-Za-z0-9_-]{16,32}$/.test(p.n)) return null;
		const pub = keyOf(p.d);
		if (!pub) return null;
		const key = await crypto.subtle.importKey("raw", fromB64u(pub), { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"]);
		const ok = await crypto.subtle.verify(
			{ name: "ECDSA", hash: "SHA-256" },
			key,
			fromB64u(sig),
			enc.encode(`whitebox.v2 hub-auth\0${payload}`),
		);
		return ok ? { device: p.d, nonce: p.n, t: p.t } : null;
	} catch {
		return null;
	}
}

/** Verify a camera's sign-in token; gives the camera's id (its key id). The
 * caller must still refuse a nonce it has seen. */
export async function verifyCameraToken(token: string, now = Date.now()): Promise<{ camera: string; nonce: string; t: number } | null> {
	try {
		const [payload, sig] = token.split(".");
		if (!payload || !sig) return null;
		const p = JSON.parse(new TextDecoder().decode(fromB64u(payload))) as { k?: unknown; t?: unknown; n?: unknown };
		if (typeof p.k !== "string" || typeof p.t !== "number") return null;
		if (Math.abs(now - p.t) > MAX_SKEW_MS) return null;
		if (typeof p.n !== "string" || !/^[A-Za-z0-9_-]{16,32}$/.test(p.n)) return null;
		const pub = fromB64u(p.k);
		const key = await crypto.subtle.importKey("raw", pub, { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"]);
		const ok = await crypto.subtle.verify(
			{ name: "ECDSA", hash: "SHA-256" },
			key,
			fromB64u(sig),
			enc.encode(`whitebox.v2 camera-auth\0${payload}`),
		);
		return ok ? { camera: await keyId(pub), nonce: p.n, t: p.t } : null;
	} catch {
		return null;
	}
}
