// Who may use the relay. Security does not depend on this (everything between
// a device and the camera is sealed end to end, docs/security.md); it keeps
// strangers off the hub and the TURN credentials.
//
// * Camera: one bearer token per camera deployment.
// * Paired device: `Authorization: Whitebox <token>`, token =
//   b64u({"d":<device id>,"t":<unix ms>}) "." b64u(ECDSA P-256 r‖s over
//   "whitebox.v2 hub-auth\0" + the first part), checked against the device's
//   signing key in the camera's registry (see wb-trust's hubauth.rs).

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

function fromB64u(s: string): Uint8Array<ArrayBuffer> {
	const b64 = s.replace(/-/g, "+").replace(/_/g, "/") + "===".slice((s.length + 3) % 4);
	const bin = atob(b64);
	const out = new Uint8Array(bin.length);
	for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
	return out;
}

/** Verify a device token; `keyOf` gives a registered device's signing key (b64u X9.63). */
export async function verifyDeviceToken(token: string, keyOf: (id: string) => string | null): Promise<string | null> {
	try {
		const [payload, sig] = token.split(".");
		if (!payload || !sig) return null;
		const p = JSON.parse(new TextDecoder().decode(fromB64u(payload))) as { d?: unknown; t?: unknown };
		if (typeof p.d !== "string" || typeof p.t !== "number") return null;
		if (Math.abs(Date.now() - p.t) > MAX_SKEW_MS) return null;
		const pub = keyOf(p.d);
		if (!pub) return null;
		const key = await crypto.subtle.importKey("raw", fromB64u(pub), { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"]);
		const ok = await crypto.subtle.verify(
			{ name: "ECDSA", hash: "SHA-256" },
			key,
			fromB64u(sig),
			enc.encode(`whitebox.v2 hub-auth\0${payload}`),
		);
		return ok ? p.d : null;
	} catch {
		return null;
	}
}
