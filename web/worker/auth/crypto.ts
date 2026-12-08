// Relay authentication cryptography (docs/security.md).
//
// Security does not depend on this (everything between a device and a camera is
// sealed end to end); it keeps strangers off the hub, R2 storage, and TURN.
//
// * Camera: `Authorization: WhiteboxCamera <token>`
//     token = b64u({"k":<b64u sig_pub>,"t":<unix ms>,"n":<nonce>}) "."
//             b64u(ECDSA P-256 r||s over "whitebox.v2 camera-auth\0" + part1)
//     Self-certifying: the camera id is keyId(k).
// * Paired device: `Authorization: Whitebox <token>`
//     token = b64u({"d":<device id>,"t":<unix ms>,"c":<camera id>,"p":<purpose>,"n":<nonce>}) "."
//             b64u(ECDSA P-256 r||s over "whitebox.v2 hub-auth\0" + part1)
//     Verified against the device's signing key in the camera's registry.

import { fromBase64Url, toBase64Url, utf8Decoder, utf8Encoder } from "../lib/base64.ts";

export const MAX_SKEW_MS = 5 * 60 * 1000;
const NONCE_PATTERN = /^[A-Za-z0-9_-]{16,32}$/;

export type AuthPurpose = "ws" | "ice" | "cloud";

export interface VerifiedDeviceToken {
	device: string;
	nonce: string;
	/** Token timestamp (ms): nonce must be remembered until `t + MAX_SKEW_MS`. */
	t: number;
}

export interface VerifiedCameraToken {
	camera: string;
	nonce: string;
	/** Token timestamp (ms): nonce must be remembered until `t + MAX_SKEW_MS`. */
	t: number;
}

/** Constant-time string compare (hashes both sides so lengths never leak). */
export async function safeEqual(a: string, b: string): Promise<boolean> {
	const [ha, hb] = await Promise.all([
		crypto.subtle.digest("SHA-256", utf8Encoder.encode(a)),
		crypto.subtle.digest("SHA-256", utf8Encoder.encode(b)),
	]);
	// Cloudflare Workers exposes crypto.subtle.timingSafeEqual; fall back for Node tests.
	const subtle = crypto.subtle as SubtleCrypto & {
		timingSafeEqual?: (x: ArrayBufferView | ArrayBuffer, y: ArrayBufferView | ArrayBuffer) => boolean;
	};
	if (typeof subtle.timingSafeEqual === "function") {
		return subtle.timingSafeEqual(ha, hb);
	}
	const va = new Uint8Array(ha);
	const vb = new Uint8Array(hb);
	let diff = 0;
	for (let i = 0; i < va.length; i++) {
		diff |= va[i]! ^ vb[i]!;
	}
	return diff === 0;
}

/** A key's id, matching wb-trust: b64u(SHA-256(sig_pub)[0..16]). */
export async function keyId(sigPub: Uint8Array<ArrayBuffer>): Promise<string> {
	const digest = await crypto.subtle.digest("SHA-256", sigPub);
	return toBase64Url(new Uint8Array(digest).slice(0, 16));
}

async function verifyEcdsaP256(
	rawPublicKey: Uint8Array<ArrayBuffer>,
	signatureB64u: string,
	signedInput: string,
): Promise<boolean> {
	const key = await crypto.subtle.importKey("raw", rawPublicKey, { name: "ECDSA", namedCurve: "P-256" }, false, [
		"verify",
	]);
	return crypto.subtle.verify(
		{ name: "ECDSA", hash: "SHA-256" },
		key,
		fromBase64Url(signatureB64u),
		utf8Encoder.encode(signedInput),
	);
}

/** Verify a device token for `camera`'s `purpose` endpoint. Caller must still reject reused nonces. */
export async function verifyDeviceToken(
	token: string,
	camera: string,
	purpose: AuthPurpose,
	keyOf: (deviceId: string) => string | null,
	now = Date.now(),
): Promise<VerifiedDeviceToken | null> {
	try {
		const [payload, sig] = token.split(".");
		if (!payload || !sig) return null;

		const claims = JSON.parse(utf8Decoder.decode(fromBase64Url(payload))) as {
			d?: unknown;
			t?: unknown;
			c?: unknown;
			p?: unknown;
			n?: unknown;
		};
		if (typeof claims.d !== "string" || typeof claims.t !== "number") return null;
		if (Math.abs(now - claims.t) > MAX_SKEW_MS) return null;
		if (claims.c !== camera || claims.p !== purpose) return null;
		if (typeof claims.n !== "string" || !NONCE_PATTERN.test(claims.n)) return null;

		const pubB64u = keyOf(claims.d);
		if (!pubB64u) return null;

		const valid = await verifyEcdsaP256(fromBase64Url(pubB64u), sig, `whitebox.v2 hub-auth\0${payload}`);
		return valid ? { device: claims.d, nonce: claims.n, t: claims.t } : null;
	} catch {
		return null;
	}
}

/** Verify a self-certifying camera sign-in token. Caller must still reject reused nonces. */
export async function verifyCameraToken(token: string, now = Date.now()): Promise<VerifiedCameraToken | null> {
	try {
		const [payload, sig] = token.split(".");
		if (!payload || !sig) return null;

		const claims = JSON.parse(utf8Decoder.decode(fromBase64Url(payload))) as {
			k?: unknown;
			t?: unknown;
			n?: unknown;
		};
		if (typeof claims.k !== "string" || typeof claims.t !== "number") return null;
		if (Math.abs(now - claims.t) > MAX_SKEW_MS) return null;
		if (typeof claims.n !== "string" || !NONCE_PATTERN.test(claims.n)) return null;

		const pub = fromBase64Url(claims.k);
		const valid = await verifyEcdsaP256(pub, sig, `whitebox.v2 camera-auth\0${payload}`);
		return valid ? { camera: await keyId(pub), nonce: claims.n, t: claims.t } : null;
	} catch {
		return null;
	}
}
