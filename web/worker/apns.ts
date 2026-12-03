// Apple Push Notification service, token-based (a .p8 key), over the Workers
// fetch (which speaks HTTP/2 to Apple). The hub sends alerts the camera asks
// for; their content is sealed end to end, so what goes to Apple is a generic
// alert plus ciphertext the phone's notification extension opens
// (docs/security.md, "Push alerts").
//
// Configuration: APNS_KEY (secret: the .p8 file's text), APNS_KEY_ID (secret
// or var), APNS_TEAM_ID and APNS_TOPIC (the app's bundle id) as vars.

export interface ApnsEnv {
	APNS_KEY?: string;
	APNS_KEY_ID?: string;
	APNS_TEAM_ID?: string;
	APNS_TOPIC?: string;
}

export interface PushRequest {
	token: string;
	env: "sandbox" | "production";
	/** The camera's key id: the phone's extension picks the key with it. */
	camera: string;
	/** Sealed note (b64u). */
	payload: string;
}

export interface PushResult {
	ok: boolean;
	status: number;
	reason: string;
	/** The token is dead: the camera should forget it. */
	gone: boolean;
}

const enc = new TextEncoder();
const b64u = (b: ArrayBuffer | Uint8Array) =>
	btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");

export const apnsConfigured = (env: ApnsEnv) => !!(env.APNS_KEY && env.APNS_KEY_ID && env.APNS_TEAM_ID && env.APNS_TOPIC);

// Apple wants a provider token refreshed at most every 20 min and accepts it
// for an hour; reuse one per isolate for 30 min.
let cached: { jwt: string; at: number; kid: string } | null = null;
const TOKEN_TTL_MS = 30 * 60 * 1000;

async function providerToken(env: ApnsEnv): Promise<string> {
	const now = Date.now();
	if (cached && cached.kid === env.APNS_KEY_ID && now - cached.at < TOKEN_TTL_MS) return cached.jwt;
	const pem = env.APNS_KEY!.replace(/-----[^-]+-----/g, "").replace(/\s+/g, "");
	const der = Uint8Array.from(atob(pem), (c) => c.charCodeAt(0));
	const key = await crypto.subtle.importKey("pkcs8", der, { name: "ECDSA", namedCurve: "P-256" }, false, ["sign"]);
	const header = b64u(enc.encode(JSON.stringify({ alg: "ES256", kid: env.APNS_KEY_ID })));
	const claims = b64u(enc.encode(JSON.stringify({ iss: env.APNS_TEAM_ID, iat: Math.floor(now / 1000) })));
	// WebCrypto ECDSA signatures are raw r‖s, which is what JWS ES256 wants.
	const sig = await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, key, enc.encode(`${header}.${claims}`));
	cached = { jwt: `${header}.${claims}.${b64u(sig)}`, at: now, kid: env.APNS_KEY_ID! };
	return cached.jwt;
}

/** Send one motion alert. Never throws. */
export async function sendPush(env: ApnsEnv, req: PushRequest): Promise<PushResult> {
	if (!apnsConfigured(env)) return { ok: false, status: 0, reason: "push is not configured on the relay", gone: false };
	try {
		const host = req.env === "sandbox" ? "api.sandbox.push.apple.com" : "api.push.apple.com";
		const body = {
			// Shown as is only if the extension can't open the note.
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
				authorization: `bearer ${await providerToken(env)}`,
				"apns-topic": env.APNS_TOPIC!,
				"apns-push-type": "alert",
				"apns-priority": "10",
				// A motion alert is stale after a few minutes.
				"apns-expiration": String(Math.floor(Date.now() / 1000) + 300),
				"apns-collapse-id": `motion-${req.camera}`.slice(0, 64),
				"content-type": "application/json",
			},
			body: JSON.stringify(body),
		});
		if (res.ok) return { ok: true, status: res.status, reason: "", gone: false };
		const reason = ((await res.json().catch(() => ({}))) as { reason?: string }).reason ?? res.statusText;
		if (reason === "ExpiredProviderToken" || reason === "InvalidProviderToken") cached = null;
		const gone = res.status === 410 || reason === "BadDeviceToken" || reason === "DeviceTokenNotForTopic";
		return { ok: false, status: res.status, reason, gone };
	} catch (e) {
		return { ok: false, status: 0, reason: String(e), gone: false };
	}
}
