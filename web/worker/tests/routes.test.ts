// End-to-end HTTP route tests against the Hono app with mocked bindings & Hub stub.
import assert from "node:assert/strict";
import { test } from "node:test";
import type {
	ApiError,
	CloudDeleteResponse,
	CloudPutResponse,
	CloudQuotaExceededError,
	CloudQuotaResponse,
	FeedbackCreatedResponse,
	FeedbackReportsResponse,
	IceResponse,
	OkResponse,
	VersionResponse,
} from "../../shared/api.ts";
import { app } from "../app.ts";
import type { Bindings } from "../env.ts";

interface StoredR2Object {
	data: Uint8Array;
	contentType: string;
	etag: string;
}

function createMockR2() {
	const store = new Map<string, StoredR2Object>();
	const bucket = {
		async put(key: string, value: ReadableStream | ArrayBuffer | ArrayBufferView | string | null, opts?: R2PutOptions) {
			let bytes: Uint8Array;
			if (value === null) {
				bytes = new Uint8Array(0);
			} else if (value instanceof ArrayBuffer) {
				bytes = new Uint8Array(value);
			} else if (ArrayBuffer.isView(value)) {
				bytes = new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
			} else if (typeof value === "string") {
				bytes = new TextEncoder().encode(value);
			} else {
				bytes = new Uint8Array(await new Response(value).arrayBuffer());
			}
			const contentType =
				(opts?.httpMetadata && "contentType" in opts.httpMetadata && opts.httpMetadata.contentType) ||
				"application/octet-stream";
			const etag = `"etag-${key}"`;
			store.set(key, { data: bytes, contentType, etag });
			return { size: bytes.byteLength, httpEtag: etag };
		},
		async head(key: string) {
			const obj = store.get(key);
			if (!obj) return null;
			return { size: obj.data.byteLength, httpEtag: obj.etag, httpMetadata: { contentType: obj.contentType } };
		},
		async get(key: string, opts?: { range?: { offset: number; length: number } }) {
			const obj = store.get(key);
			if (!obj) return null;
			const slice = opts?.range
				? obj.data.slice(opts.range.offset, opts.range.offset + opts.range.length)
				: obj.data;
			return {
				body: slice,
				size: obj.data.byteLength,
				httpEtag: obj.etag,
				httpMetadata: { contentType: obj.contentType },
			};
		},
		async delete(keys: string | string[]) {
			for (const k of Array.isArray(keys) ? keys : [keys]) {
				store.delete(k);
			}
		},
	};
	return { store, bucket: bucket as unknown as R2Bucket };
}

function createMockFeedbackDb() {
	const rows = new Map<string, Record<string, unknown>>();
	const db = {
		prepare(sql: string) {
			let args: unknown[] = [];
			const stmt = {
				bind(...values: unknown[]) {
					args = values;
					return stmt;
				},
				async run() {
					if (sql.startsWith("INSERT INTO feedback_reports")) {
						const [id, created_ms, category, message, device_id, camera_id, camera_name, app_version, ios_version, device_model, network_type, diagnostics_json] = args;
						rows.set(String(id), {
							id,
							created_ms,
							status: "open",
							category,
							message,
							device_id,
							camera_id,
							camera_name,
							app_version,
							ios_version,
							device_model,
							network_type,
							diagnostics_json,
						});
						return { meta: { changes: 1 } };
					}
					if (sql.startsWith("UPDATE feedback_reports")) {
						const [status, id] = args;
						const existing = rows.get(String(id));
						if (!existing) return { meta: { changes: 0 } };
						existing.status = status;
						return { meta: { changes: 1 } };
					}
					if (sql.startsWith("DELETE FROM feedback_reports")) {
						const [id] = args;
						const deleted = rows.delete(String(id));
						return { meta: { changes: deleted ? 1 : 0 } };
					}
					return { meta: { changes: 0 } };
				},
				async all() {
					return { results: [...rows.values()] };
				},
				async first() {
					const [id] = args;
					return rows.get(String(id)) ?? null;
				},
			};
			return stmt;
		},
	};
	return { rows, db: db as unknown as D1Database };
}

function createMockEnv(overrides: {
	hubStub?: Record<string, unknown>;
	withR2?: boolean;
	withD1?: boolean;
} = {}) {
	const r2 = createMockR2();
	const d1 = createMockFeedbackDb();
	let forwardedWsReq: Request | null = null;

	const defaultStub = {
		async fetch(req: Request) {
			forwardedWsReq = req;
			return new Response("hub-ok", { status: 200 });
		},
		async verifyDevice(camera: string, token: string) {
			return camera === "pan" && token === "valid-dev-tok" ? "dev-1" : null;
		},
		async verifyCameraAuth() {
			return null;
		},
		async presence(_camera: string, device: string) {
			return device === "dev-1" ? 204 : 404;
		},
		async alertImage(_camera: string, id: string) {
			if (id === "rate-limited") return 429;
			if (id === "img-1") return new Uint8Array([1, 2, 3, 4]).buffer;
			return null;
		},
		async cloudCommitPut(_cam: string, _nonce: unknown, key: string, bytes: number) {
			if (key === "over-quota.wbrec") {
				return { status: "quota", used_bytes: 100, quota_bytes: 100 };
			}
			return { status: "ok", used_bytes: bytes, quota_bytes: 10_000 };
		},
		async cloudRecordDelete(_cam: string, keys: string[]) {
			return { ok: true, deleted: keys.length, used_bytes: 0, quota_bytes: 10_000 };
		},
		async cloudListObjects() {
			return { objects: [], used_bytes: 0, quota_bytes: 10_000 };
		},
		async cloudCameraUsage(camera: string) {
			return {
				camera,
				used_bytes: 512,
				quota_bytes: 10_000,
				object_count: 1,
				segment_count: 1,
				oldest_ms: 1000,
				newest_ms: 2000,
			};
		},
		async cloudUsageForDevice() {
			return { total_used_bytes: 512, total_quota_bytes: 10_000, cameras: [] };
		},
		async setCloudQuota(_cam: string, bytes: number) {
			return { ok: true, quota_bytes: bytes, used_bytes: 0 };
		},
		async debugSockets() {
			return [];
		},
		...overrides.hubStub,
	};

	const env = {
		CF_VERSION: { id: "build-abc", tag: "", timestamp: "2026-12-07T00:00:00Z" },
		CAMERA_ID: "pan",
		CAMERA_TOKEN: "cam-secret",
		DASH_TOKEN: "dash-secret",
		APNS_TEAM_ID: "4VLGT28337",
		APNS_TOPIC: "sh.whitebox.app",
		HUB: {
			idFromName: (name: string) => name,
			get: () => defaultStub,
		},
		...(overrides.withR2 === false ? {} : { RECORDINGS: r2.bucket }),
		...(overrides.withD1 === false ? {} : { FEEDBACK_DB: d1.db }),
	} as unknown as Bindings;

	return { env, r2, d1, getForwardedWsReq: () => forwardedWsReq };
}

test("GET /api/version returns build id and no-store header", async () => {
	const { env } = createMockEnv();
	const res = await app.fetch(new Request("https://dash.whitebox.sh/api/version"), env);
	assert.equal(res.status, 200);
	assert.equal(res.headers.get("Cache-Control"), "no-store");
	const body = (await res.json()) as VersionResponse;
	assert.equal(body.build, "build-abc");
});

test("GET /api/ws validates upgrade, subprotocol, and rewrites auth headers", async () => {
	const { env, getForwardedWsReq } = createMockEnv();

	// Missing Upgrade header
	const r1 = await app.fetch(new Request("https://dash.whitebox.sh/api/ws"), env);
	assert.equal(r1.status, 426);

	// Missing subprotocol
	const r2 = await app.fetch(
		new Request("https://dash.whitebox.sh/api/ws", { headers: { Upgrade: "websocket" } }),
		env,
	);
	assert.equal(r2.status, 400);

	// Valid guest with rendezvous; spoofed X-Entity-Kind must be stripped
	const r3 = await app.fetch(
		new Request("https://dash.whitebox.sh/api/ws?guest=1&rendezvous=abcd1234", {
			headers: {
				Upgrade: "websocket",
				"Sec-WebSocket-Protocol": "whitebox.v2",
				"X-Entity-Kind": "camera",
				"CF-Connecting-IP": "198.51.100.1",
			},
		}),
		env,
	);
	assert.equal(r3.status, 200);
	const forwarded = getForwardedWsReq();
	assert.equal(forwarded?.headers.get("X-Entity-Kind"), "guest");
	assert.equal(forwarded?.headers.get("X-Rendezvous"), "abcd1234");
	assert.equal(forwarded?.headers.get("X-Client-IP"), "198.51.100.1");
});

test("GET /api/ice enforces device auth and returns STUN server", async () => {
	const { env } = createMockEnv();

	const unauth = await app.fetch(new Request("https://dash.whitebox.sh/api/ice?camera=pan"), env);
	assert.equal(unauth.status, 401);

	const ok = await app.fetch(
		new Request("https://dash.whitebox.sh/api/ice?camera=pan", {
			headers: { Authorization: "Whitebox valid-dev-tok" },
		}),
		env,
	);
	assert.equal(ok.status, 200);
	const body = (await ok.json()) as IceResponse;
	assert.equal(body.iceServers.length, 1);
	assert.deepEqual(body.iceServers[0]?.urls, ["stun:stun.cloudflare.com:3478"]);
});

test("POST /api/presence validates body and maps Hub status codes", async () => {
	const { env } = createMockEnv();

	const bad = await app.fetch(
		new Request("https://dash.whitebox.sh/api/presence?camera=pan", {
			method: "POST",
			body: JSON.stringify({ d: 123 }),
		}),
		env,
	);
	assert.equal(bad.status, 400);

	const ok = await app.fetch(
		new Request("https://dash.whitebox.sh/api/presence?camera=pan", {
			method: "POST",
			body: JSON.stringify({ d: "dev-1", p: "sealedblob" }),
		}),
		env,
	);
	assert.equal(ok.status, 204);

	const missing = await app.fetch(
		new Request("https://dash.whitebox.sh/api/presence?camera=pan", {
			method: "POST",
			body: JSON.stringify({ d: "unknown", p: "sealedblob" }),
		}),
		env,
	);
	assert.equal(missing.status, 404);
	assert.deepEqual((await missing.json()) as ApiError, { error: "unknown device" });
});

test("Cloud routes handle PUT, Range GET, quota rollback, delete, and quota update", async () => {
	const { env, r2 } = createMockEnv();
	const camHeaders = { Authorization: "Bearer cam-secret" };

	// Upload object
	const putRes = await app.fetch(
		new Request("https://dash.whitebox.sh/api/cloud/object?key=segs/1/test.wbrec", {
			method: "PUT",
			headers: { ...camHeaders, "X-WB-Kind": "seg" },
			body: "0123456789",
		}),
		env,
	);
	assert.equal(putRes.status, 200);
	const putBody = (await putRes.json()) as CloudPutResponse;
	assert.equal(putBody.key, "segs/1/test.wbrec");
	assert.equal(putBody.bytes, 10);

	// Range GET 206
	const rangeRes = await app.fetch(
		new Request("https://dash.whitebox.sh/api/cloud/object?camera=pan&key=segs/1/test.wbrec", {
			headers: { Authorization: "Whitebox valid-dev-tok", Range: "bytes=2-5" },
		}),
		env,
	);
	assert.equal(rangeRes.status, 206);
	assert.equal(rangeRes.headers.get("Content-Range"), "bytes 2-5/10");
	assert.equal(await rangeRes.text(), "2345");

	// Quota exceeded rolls back R2 object and returns 507
	const quotaRes = await app.fetch(
		new Request("https://dash.whitebox.sh/api/cloud/object?key=over-quota.wbrec", {
			method: "PUT",
			headers: { ...camHeaders, "X-WB-Kind": "seg" },
			body: "too-big",
		}),
		env,
	);
	assert.equal(quotaRes.status, 507);
	const quotaErr = (await quotaRes.json()) as CloudQuotaExceededError;
	assert.equal(quotaErr.error, "cloud storage quota exceeded");
	assert.equal(r2.store.has("pan/over-quota.wbrec"), false);

	// Delete object
	const delRes = await app.fetch(
		new Request("https://dash.whitebox.sh/api/cloud/delete", {
			method: "POST",
			headers: { ...camHeaders, "Content-Type": "application/json" },
			body: JSON.stringify({ keys: ["segs/1/test.wbrec"] }),
		}),
		env,
	);
	assert.equal(delRes.status, 200);
	const delBody = (await delRes.json()) as CloudDeleteResponse;
	assert.equal(delBody.deleted, 1);
	assert.equal(r2.store.has("pan/segs/1/test.wbrec"), false);

	// Update quota
	const setQuotaRes = await app.fetch(
		new Request("https://dash.whitebox.sh/api/cloud/quota", {
			method: "PUT",
			headers: { ...camHeaders, "Content-Type": "application/json" },
			body: JSON.stringify({ quota_bytes: 500_000_000 }),
		}),
		env,
	);
	assert.equal(setQuotaRes.status, 200);
	assert.deepEqual((await setQuotaRes.json()) as CloudQuotaResponse, { quota_bytes: 500_000_000, used_bytes: 0 });
});

test("Feedback routes handle submission, admin login cookie, list, patch, and delete", async () => {
	const { env } = createMockEnv();

	// Submit feedback via device token
	const createRes = await app.fetch(
		new Request("https://dash.whitebox.sh/api/feedback?camera=pan", {
			method: "POST",
			headers: { Authorization: "Whitebox valid-dev-tok", "Content-Type": "application/json" },
			body: JSON.stringify({ category: "bug", message: "Audio cuts out" }),
		}),
		env,
	);
	assert.equal(createRes.status, 201);
	const created = (await createRes.json()) as FeedbackCreatedResponse;
	assert.ok(created.id.startsWith("fb_"));

	// Unauthenticated reports list is rejected
	const unauthList = await app.fetch(new Request("https://dash.whitebox.sh/api/feedback/reports"), env);
	assert.equal(unauthList.status, 401);

	// Login sets cookie
	const loginRes = await app.fetch(
		new Request("https://dash.whitebox.sh/api/feedback/login", {
			method: "POST",
			headers: { "Content-Type": "application/json" },
			body: JSON.stringify({ token: "dash-secret" }),
		}),
		env,
	);
	assert.equal(loginRes.status, 200);
	assert.deepEqual((await loginRes.json()) as OkResponse, { ok: true });
	const setCookie = loginRes.headers.get("Set-Cookie") ?? "";
	assert.ok(setCookie.includes("wb_dash=dash-secret"));

	// Authenticated list via cookie
	const listRes = await app.fetch(
		new Request("https://dash.whitebox.sh/api/feedback/reports", {
			headers: { Cookie: "wb_dash=dash-secret" },
		}),
		env,
	);
	assert.equal(listRes.status, 200);
	const listBody = (await listRes.json()) as FeedbackReportsResponse;
	assert.equal(listBody.reports.length, 1);
	assert.equal(listBody.reports[0]?.id, created.id);

	// Patch status
	const patchRes = await app.fetch(
		new Request(`https://dash.whitebox.sh/api/feedback/reports/${created.id}`, {
			method: "PATCH",
			headers: { Authorization: "Bearer dash-secret", "Content-Type": "application/json" },
			body: JSON.stringify({ status: "resolved" }),
		}),
		env,
	);
	assert.equal(patchRes.status, 200);

	// Delete report
	const delRes = await app.fetch(
		new Request(`https://dash.whitebox.sh/api/feedback/reports/${created.id}`, {
			method: "DELETE",
			headers: { Authorization: "Bearer dash-secret" },
		}),
		env,
	);
	assert.equal(delRes.status, 200);
});
