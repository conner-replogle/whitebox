// Cross-language check: a camera token made by wb-trust (Rust) verifies here
// and names the same camera. Run: npm test (node --test).
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { verifyCameraToken } from "./auth.ts";

const v = JSON.parse(readFileSync(new URL("../../proto/fixtures/crypto/camera-auth.json", import.meta.url), "utf8"));

test("a Rust-made camera token verifies and names the camera", async () => {
	const got = await verifyCameraToken(v.token, v.t + 60_000);
	assert.equal(got?.camera, v.camera_id);
});

test("a token naming another key fails", async () => {
	assert.equal(await verifyCameraToken(v.forged, v.t), null);
});

test("an old token fails", async () => {
	assert.equal(await verifyCameraToken(v.token, v.t + 6 * 60_000), null);
});
