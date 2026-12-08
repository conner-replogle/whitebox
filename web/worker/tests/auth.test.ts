// Cross-language camera auth test (Rust wb-trust vectors) + device token & header tests.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { keyId, safeEqual, verifyCameraToken, verifyDeviceToken } from "../auth/crypto.ts";
import { extractCameraToken, extractDeviceToken, hasBearer } from "../auth/headers.ts";
import { toBase64Url, utf8Encoder } from "../lib/base64.ts";

const vector = JSON.parse(
	readFileSync(fileURLToPath(new URL("../../../proto/fixtures/crypto/camera-auth.json", import.meta.url).href), "utf8"),
);

test("a Rust-made camera token verifies and names the camera", async () => {
	const got = await verifyCameraToken(vector.token, vector.t + 60_000);
	assert.equal(got?.camera, vector.camera_id);
});

test("a camera token naming another key fails", async () => {
	assert.equal(await verifyCameraToken(vector.forged, vector.t), null);
});

test("an expired camera token fails", async () => {
	assert.equal(await verifyCameraToken(vector.token, vector.t + 6 * 60_000), null);
});

test("verifyDeviceToken validates camera, purpose, skew, nonce, and ECDSA P-256 signature", async () => {
	const keyPair = (await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, [
		"sign",
		"verify",
	])) as CryptoKeyPair;
	const rawPub = new Uint8Array((await crypto.subtle.exportKey("raw", keyPair.publicKey)) as ArrayBuffer);
	const pubB64u = toBase64Url(rawPub);
	const deviceId = await keyId(rawPub);
	const now = 1_765_000_000_000;

	async function signToken(claims: Record<string, unknown>): Promise<string> {
		const payload = toBase64Url(utf8Encoder.encode(JSON.stringify(claims)));
		const sig = await crypto.subtle.sign(
			{ name: "ECDSA", hash: "SHA-256" },
			keyPair.privateKey,
			utf8Encoder.encode(`whitebox.v2 hub-auth\0${payload}`),
		);
		return `${payload}.${toBase64Url(sig)}`;
	}

	const nonce = "abcdefghijklmnop1234";
	const token = await signToken({ d: deviceId, t: now, c: "cam-1", p: "cloud", n: nonce });
	const keyOf = (id: string) => (id === deviceId ? pubB64u : null);

	const ok = await verifyDeviceToken(token, "cam-1", "cloud", keyOf, now + 10_000);
	assert.deepEqual(ok, { device: deviceId, nonce, t: now });

	// Wrong camera, wrong purpose, expired, unknown device, short nonce.
	assert.equal(await verifyDeviceToken(token, "cam-2", "cloud", keyOf, now), null);
	assert.equal(await verifyDeviceToken(token, "cam-1", "ice", keyOf, now), null);
	assert.equal(await verifyDeviceToken(token, "cam-1", "cloud", keyOf, now + 10 * 60_000), null);
	assert.equal(await verifyDeviceToken(token, "cam-1", "cloud", () => null, now), null);

	const shortNonceToken = await signToken({ d: deviceId, t: now, c: "cam-1", p: "cloud", n: "short" });
	assert.equal(await verifyDeviceToken(shortNonceToken, "cam-1", "cloud", keyOf, now), null);
});

test("safeEqual and Authorization header extractors", async () => {
	assert.equal(await safeEqual("secret-token", "secret-token"), true);
	assert.equal(await safeEqual("secret-token", "secret-tokeN"), false);
	assert.equal(await safeEqual("short", "much-longer-string"), false);

	const bearerReq = new Request("https://example.test", { headers: { Authorization: "Bearer my-secret" } });
	assert.equal(await hasBearer(bearerReq, "my-secret"), true);
	assert.equal(await hasBearer(bearerReq, "wrong"), false);
	assert.equal(await hasBearer(bearerReq, ""), false);

	const devReq = new Request("https://example.test", { headers: { Authorization: "Whitebox dev.sig" } });
	assert.equal(extractDeviceToken(devReq), "dev.sig");
	assert.equal(extractCameraToken(devReq), null);

	const camReq = new Request("https://example.test", { headers: { Authorization: "WhiteboxCamera cam.sig" } });
	assert.equal(extractCameraToken(camReq), "cam.sig");
	assert.equal(extractDeviceToken(camReq), null);
});
