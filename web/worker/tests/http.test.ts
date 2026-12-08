// Tests for HTTP helpers, request validators, client IP bucketing, and rate limiters.
import assert from "node:assert/strict";
import { test } from "node:test";
import { clientKey } from "../hub/types.ts";
import { getCookie } from "../lib/http.ts";
import { GlobalAndKeyedRateLimiter, KeyedRateLimiter } from "../lib/rate-limit.ts";
import {
	validateCloudDeleteRequest,
	validateCloudQuotaRequest,
	validateFeedbackLoginRequest,
	validateFeedbackStatusUpdateRequest,
	validateFeedbackSubmissionRequest,
	validatePresenceRequest,
} from "../routes/validators.ts";

test("getCookie extracts exact cookie and handles malformed encoding safely", () => {
	const req = new Request("https://example.test", {
		headers: { Cookie: "a=1; wb_dash=hello%20world; bad=%E0%A4%A" },
	});
	assert.equal(getCookie(req, "wb_dash"), "hello world");
	assert.equal(getCookie(req, "a"), "1");
	assert.equal(getCookie(req, "missing"), null);
	assert.equal(getCookie(req, "bad"), null);
});

test("clientKey keeps IPv4 intact and buckets IPv6 by /64", () => {
	assert.equal(clientKey("203.0.113.42"), "203.0.113.42");
	assert.equal(clientKey("2001:db8:abcd:0012:ffff:1:2:3"), "2001:db8:abcd:0012::/64");
});

test("KeyedRateLimiter enforces sliding window per key", () => {
	const limiter = new KeyedRateLimiter(60_000, 2);
	assert.equal(limiter.allow("cam1", 1000), true);
	assert.equal(limiter.allow("cam1", 2000), true);
	assert.equal(limiter.allow("cam1", 3000), false);
	assert.equal(limiter.allow("cam2", 3000), true);
	// After window passes, cam1 is allowed again.
	assert.equal(limiter.allow("cam1", 62_000), true);
});

test("GlobalAndKeyedRateLimiter enforces both per-key and total limits", () => {
	const limiter = new GlobalAndKeyedRateLimiter(60_000, 2, 3);
	assert.equal(limiter.allow("ip1", 1000), true);
	assert.equal(limiter.allow("ip1", 1001), true);
	assert.equal(limiter.allow("ip1", 1002), false); // per-key limit
	assert.equal(limiter.allow("ip2", 1003), true); // global = 3
	assert.equal(limiter.allow("ip3", 1004), false); // global limit reached
	assert.equal(limiter.allow("ip3", 62_000), true); // window rolled over
});

test("request validators narrow valid payloads and reject invalid ones", () => {
	assert.deepEqual(validatePresenceRequest({ d: "dev1", p: "blob" }), { ok: true, data: { d: "dev1", p: "blob" } });
	assert.equal(validatePresenceRequest({ d: 123, p: "blob" }).ok, false);

	assert.deepEqual(validateCloudDeleteRequest({ keys: ["keyring.json", "../bad", 42] }), {
		ok: true,
		data: { keys: ["keyring.json"] },
	});
	assert.equal(validateCloudDeleteRequest({ keys: new Array(501).fill("a") }).ok, false);

	assert.deepEqual(validateCloudQuotaRequest({ quota_bytes: 1024 }), { ok: true, data: { quota_bytes: 1024 } });
	assert.equal(validateCloudQuotaRequest({ quota_bytes: 0 }).ok, false);
	assert.equal(validateCloudQuotaRequest({ quota_bytes: Number.NaN }).ok, false);

	assert.equal(validateFeedbackSubmissionRequest({ message: "   " }).ok, false);
	assert.deepEqual(validateFeedbackSubmissionRequest({ category: "playback", message: "stutters", camera_id: "cam1" }), {
		ok: true,
		data: {
			category: "playback",
			message: "stutters",
			camera_id: "cam1",
			camera_name: undefined,
			app_version: undefined,
			ios_version: undefined,
			device_model: undefined,
			network_type: undefined,
			diagnostics: undefined,
		},
	});

	assert.deepEqual(validateFeedbackLoginRequest({ token: "abc" }), { ok: true, data: { token: "abc" } });
	assert.equal(validateFeedbackLoginRequest({}).ok, false);

	assert.deepEqual(validateFeedbackStatusUpdateRequest({ status: "resolved" }), {
		ok: true,
		data: { status: "resolved" },
	});
	assert.equal(validateFeedbackStatusUpdateRequest({ status: "archived" }).ok, false);
});
