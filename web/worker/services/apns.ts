// Apple Push Notification service, token-based (.p8 key), over Workers fetch (HTTP/2).
// Alert contents are sealed end-to-end; Apple only receives a generic fallback alert
// plus ciphertext opened by the iOS Notification Service Extension (docs/security.md).

import { toBase64Url, utf8Encoder } from "../lib/base64.ts";

export interface ApnsEnv {
	APNS_KEY?: string;
	APNS_KEY_ID?: string;
	APNS_TEAM_ID?: string;
	APNS_TOPIC?: string;
}

export interface PushRequest {
	token: string;
	env: "sandbox" | "production";
	/** The camera's key id: the phone's extension selects the decryption key with it. */
	camera: string;
	/** Sealed alert note (base64url). */
	payload: string;
}

export interface PushResult {
	ok: boolean;
	status: number;
	reason: string;
	/** True when the device token is permanently dead and the camera should forget it. */
	gone: boolean;
}

interface CachedProviderToken {
	jwt: string;
	createdAt: number;
	keyId: string;
}

// Apple wants a provider token refreshed at most every 20 min and accepts it
// for up to an hour; reuse one per isolate for 30 min.
const PROVIDER_TOKEN_TTL_MS = 30 * 60 * 1000;
const ALERT_EXPIRATION_SECS = 300;
const MAX_COLLAPSE_ID_LEN = 64;

let cachedToken: CachedProviderToken | null = null;

export function isApnsConfigured(env: ApnsEnv): boolean {
	return Boolean(env.APNS_KEY && env.APNS_KEY_ID && env.APNS_TEAM_ID && env.APNS_TOPIC);
}

async function getProviderToken(env: ApnsEnv): Promise<string> {
	const now = Date.now();
	if (cachedToken && cachedToken.keyId === env.APNS_KEY_ID && now - cachedToken.createdAt < PROVIDER_TOKEN_TTL_MS) {
		return cachedToken.jwt;
	}

	const pemBody = env.APNS_KEY!.replace(/-----[^-]+-----/g, "").replace(/\s+/g, "");
	const der = Uint8Array.from(atob(pemBody), (ch) => ch.charCodeAt(0));
	const key = await crypto.subtle.importKey("pkcs8", der, { name: "ECDSA", namedCurve: "P-256" }, false, ["sign"]);

	const header = toBase64Url(utf8Encoder.encode(JSON.stringify({ alg: "ES256", kid: env.APNS_KEY_ID })));
	const claims = toBase64Url(
		utf8Encoder.encode(JSON.stringify({ iss: env.APNS_TEAM_ID, iat: Math.floor(now / 1000) })),
	);
	// WebCrypto ECDSA signatures are raw r||s, which matches JWS ES256 directly.
	const sig = await crypto.subtle.sign(
		{ name: "ECDSA", hash: "SHA-256" },
		key,
		utf8Encoder.encode(`${header}.${claims}`),
	);

	cachedToken = {
		jwt: `${header}.${claims}.${toBase64Url(sig)}`,
		createdAt: now,
		keyId: env.APNS_KEY_ID!,
	};
	return cachedToken.jwt;
}

/** Send one sealed motion alert via APNs. Never throws. */
export async function sendPush(env: ApnsEnv, req: PushRequest): Promise<PushResult> {
	if (!isApnsConfigured(env)) {
		return { ok: false, status: 0, reason: "push is not configured on the relay", gone: false };
	}

	try {
		const host = req.env === "sandbox" ? "api.sandbox.push.apple.com" : "api.push.apple.com";
		const payload = {
			// Shown verbatim only if the iOS Notification Service Extension cannot open the sealed note.
			aps: {
				alert: { title: "Whitebox", body: "Motion detected" },
				sound: "default",
				"mutable-content": 1,
				"thread-id": req.camera,
			},
			c: req.camera,
			p: req.payload,
		};

		const res = await fetch(`https://${host}/3/device/${req.token}`, {
			method: "POST",
			headers: {
				authorization: `bearer ${await getProviderToken(env)}`,
				"apns-topic": env.APNS_TOPIC!,
				"apns-push-type": "alert",
				"apns-priority": "10",
				"apns-expiration": String(Math.floor(Date.now() / 1000) + ALERT_EXPIRATION_SECS),
				"apns-collapse-id": `motion-${req.camera}`.slice(0, MAX_COLLAPSE_ID_LEN),
				"content-type": "application/json",
			},
			body: JSON.stringify(payload),
		});

		if (res.ok) {
			return { ok: true, status: res.status, reason: "", gone: false };
		}

		const body = (await res.json().catch(() => ({}))) as { reason?: string };
		const reason = body.reason ?? res.statusText;
		if (reason === "ExpiredProviderToken" || reason === "InvalidProviderToken") {
			cachedToken = null;
		}
		const gone = res.status === 410 || reason === "BadDeviceToken" || reason === "DeviceTokenNotForTopic";
		return { ok: false, status: res.status, reason, gone };
	} catch (err) {
		return { ok: false, status: 0, reason: String(err), gone: false };
	}
}
