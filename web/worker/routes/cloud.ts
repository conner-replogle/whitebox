// E2E encrypted cloud recording storage routes (Cloudflare R2 + Hub DO accounting).

import { Hono } from "hono";
import type {
	CloudDeleteResponse,
	CloudListResponse,
	CloudPutResponse,
	CloudQuotaExceededError,
	CloudQuotaResponse,
	CloudUsageResponse,
} from "../../shared/api.ts";
import { extractDeviceToken } from "../auth/headers.ts";
import {
	authenticateCameraLocal,
	authenticateCameraOrDevice,
	requireCameraLocal,
	requireRecordingsBucket,
} from "../auth/middleware.ts";
import {
	contentTypeForKind,
	isCloudObjectKind,
	KEYRING_OBJECT_KEY,
	MAX_CLOUD_OBJECT_BYTES,
	MAX_KEYRING_BYTES,
	r2KeyFor,
	validateCloudKey,
} from "../cloud/keys.ts";
import { type AppEnv, getHub } from "../env.ts";
import { jsonError, parseByteRange, parseIntQuery, parseJsonBody, parseNumericHeader } from "../lib/http.ts";
import { validateCloudDeleteRequest, validateCloudQuotaRequest } from "./validators.ts";

export const cloudRoutes = new Hono<AppEnv>()
	.put("/keyring", requireRecordingsBucket, requireCameraLocal, async (c) => {
		const bucket = c.get("recordings");
		const auth = c.get("cameraAuth");

		const body = await c.req.arrayBuffer();
		if (body.byteLength === 0 || body.byteLength > MAX_KEYRING_BYTES) {
			return jsonError(c, "invalid keyring size", 400);
		}

		await bucket.put(r2KeyFor(auth.camera, KEYRING_OBJECT_KEY), body, {
			httpMetadata: { contentType: "application/json" },
		});

		const commit = await getHub(c.env).cloudCommitPut(
			auth.camera,
			auth.nonce,
			KEYRING_OBJECT_KEY,
			body.byteLength,
			"keyring",
			0,
			0,
			0,
			false,
		);
		if (commit.status !== "ok") {
			return jsonError(c, "unauthorized", 401);
		}

		return c.json<CloudPutResponse>({
			key: KEYRING_OBJECT_KEY,
			bytes: body.byteLength,
			used_bytes: commit.used_bytes,
			quota_bytes: commit.quota_bytes,
		});
	})
	.get("/keyring", requireRecordingsBucket, async (c) => {
		const bucket = c.get("recordings");
		const camera = c.req.query("camera") ?? "";
		const actor = await authenticateCameraOrDevice(c.req.raw, c.env, camera);
		if (!actor) return jsonError(c, "unauthorized", 401);

		const targetCamera = camera || actor.id;
		const obj = await bucket.get(r2KeyFor(targetCamera, KEYRING_OBJECT_KEY));
		if (!obj) return jsonError(c, "not found", 404);

		return new Response(obj.body, {
			status: 200,
			headers: {
				"Content-Type": "application/json",
				"Cache-Control": "no-store",
				ETag: obj.httpEtag,
			},
		});
	})
	.put("/object", requireRecordingsBucket, requireCameraLocal, async (c) => {
		const bucket = c.get("recordings");
		const auth = c.get("cameraAuth");

		const key = c.req.query("key") ?? "";
		if (!validateCloudKey(key)) return jsonError(c, "invalid object key", 400);

		const rawKind = c.req.header("X-WB-Kind") ?? "seg";
		if (!isCloudObjectKind(rawKind)) return jsonError(c, "invalid object kind", 400);

		const epoch = parseNumericHeader(c, "X-WB-Epoch", 0);
		const startMs = parseNumericHeader(c, "X-WB-Start", 0);
		const endMs = parseNumericHeader(c, "X-WB-End", 0);
		const declaredLen = parseNumericHeader(c, "Content-Length", 0);
		if (declaredLen > MAX_CLOUD_OBJECT_BYTES) {
			return jsonError(c, "object too large", 413);
		}

		// Keyring and manifests are always allowed so retention/revocation never deadlocks.
		const enforceQuota = rawKind !== "keyring" && rawKind !== "manifest";
		const r2Key = r2KeyFor(auth.camera, key);
		const put = await bucket.put(r2Key, c.req.raw.body, {
			httpMetadata: { contentType: contentTypeForKind(rawKind) },
		});
		if (!put) return jsonError(c, "upload failed", 500);

		// Single atomic DO RPC: checks replay nonce + enforces quota + records accounting.
		const commit = await getHub(c.env).cloudCommitPut(
			auth.camera,
			auth.nonce,
			key,
			put.size,
			rawKind,
			epoch,
			startMs,
			endMs,
			enforceQuota,
		);
		if (commit.status === "unauthorized") {
			await bucket.delete(r2Key);
			return jsonError(c, "unauthorized", 401);
		}
		if (commit.status === "quota") {
			await bucket.delete(r2Key);
			return c.json<CloudQuotaExceededError, 507>(
				{
					error: "cloud storage quota exceeded",
					used_bytes: commit.used_bytes,
					quota_bytes: commit.quota_bytes,
				},
				507,
			);
		}

		return c.json<CloudPutResponse>({
			key,
			bytes: put.size,
			used_bytes: commit.used_bytes,
			quota_bytes: commit.quota_bytes,
		});
	})
	.get("/object", requireRecordingsBucket, async (c) => {
		const bucket = c.get("recordings");
		const camera = c.req.query("camera") ?? "";
		const key = c.req.query("key") ?? "";
		if (!validateCloudKey(key)) return jsonError(c, "invalid object key", 400);

		const actor = await authenticateCameraOrDevice(c.req.raw, c.env, camera);
		if (!actor) return jsonError(c, "unauthorized", 401);

		const targetCamera = camera || actor.id;
		const r2Key = r2KeyFor(targetCamera, key);
		const rangeHeader = c.req.header("Range") ?? null;

		if (rangeHeader) {
			const head = await bucket.head(r2Key);
			if (!head) return jsonError(c, "not found", 404);

			const parsed = parseByteRange(rangeHeader, head.size);
			if (parsed === "invalid" || !parsed) {
				return new Response(null, {
					status: 416,
					headers: { "Content-Range": `bytes */${head.size}` },
				});
			}

			const obj = await bucket.get(r2Key, { range: { offset: parsed.offset, length: parsed.length } });
			if (!obj) return jsonError(c, "not found", 404);

			return new Response(obj.body, {
				status: 206,
				headers: {
					"Content-Type": obj.httpMetadata?.contentType ?? "application/octet-stream",
					"Content-Length": String(parsed.length),
					"Content-Range": `bytes ${parsed.offset}-${parsed.offset + parsed.length - 1}/${head.size}`,
					"Accept-Ranges": "bytes",
					"Cache-Control": "no-store",
					ETag: obj.httpEtag,
				},
			});
		}

		const obj = await bucket.get(r2Key);
		if (!obj) return jsonError(c, "not found", 404);

		return new Response(obj.body, {
			status: 200,
			headers: {
				"Content-Type": obj.httpMetadata?.contentType ?? "application/octet-stream",
				"Content-Length": String(obj.size),
				"Accept-Ranges": "bytes",
				"Cache-Control": "no-store",
				ETag: obj.httpEtag,
			},
		});
	})
	.post("/delete", requireRecordingsBucket, requireCameraLocal, async (c) => {
		const bucket = c.get("recordings");
		const auth = c.get("cameraAuth");

		const parsed = await parseJsonBody(c, validateCloudDeleteRequest);
		if (!parsed.ok) return jsonError(c, parsed.error, 400);

		const res = await getHub(c.env).cloudRecordDelete(auth.camera, parsed.data.keys, auth.nonce);
		if (!res.ok) return jsonError(c, "unauthorized", 401);

		if (parsed.data.keys.length > 0) {
			await bucket.delete(parsed.data.keys.map((k) => r2KeyFor(auth.camera, k)));
		}

		return c.json<CloudDeleteResponse>({
			deleted: res.deleted,
			used_bytes: res.used_bytes,
			quota_bytes: res.quota_bytes,
		});
	})
	.get("/list", async (c) => {
		const camera = c.req.query("camera") ?? "";
		const prefix = c.req.query("prefix") ?? "";
		const limit = parseIntQuery(c, "limit", 2000);

		const camAuth = await authenticateCameraLocal(c.req.raw, c.env);
		if (camAuth) {
			if (camera && camera !== camAuth.camera) return jsonError(c, "unauthorized", 401);
			const list = await getHub(c.env).cloudListObjects(camAuth.camera, prefix, limit, camAuth.nonce);
			if (!list) return jsonError(c, "unauthorized", 401);
			return c.json<CloudListResponse>(list);
		}

		const devToken = extractDeviceToken(c.req.raw);
		if (!devToken || !camera || !(await getHub(c.env).verifyDevice(camera, devToken, "cloud"))) {
			return jsonError(c, "unauthorized", 401);
		}
		const list = await getHub(c.env).cloudListObjects(camera, prefix, limit);
		if (!list) return jsonError(c, "unauthorized", 401);
		return c.json<CloudListResponse>(list);
	})
	.get("/usage", async (c) => {
		const camera = c.req.query("camera") ?? "";

		const camAuth = await authenticateCameraLocal(c.req.raw, c.env);
		if (camAuth) {
			if (camera && camera !== camAuth.camera) return jsonError(c, "unauthorized", 401);
			const usage = await getHub(c.env).cloudCameraUsage(camAuth.camera, camAuth.nonce);
			if (!usage) return jsonError(c, "unauthorized", 401);
			return c.json<CloudUsageResponse>({
				total_used_bytes: usage.used_bytes,
				total_quota_bytes: usage.quota_bytes,
				cameras: [usage],
			});
		}

		const devToken = extractDeviceToken(c.req.raw);
		if (!devToken || !camera) return jsonError(c, "unauthorized", 401);
		const deviceId = await getHub(c.env).verifyDevice(camera, devToken, "cloud");
		if (!deviceId) return jsonError(c, "unauthorized", 401);

		const usage = await getHub(c.env).cloudUsageForDevice(deviceId);
		return c.json<CloudUsageResponse>(usage);
	})
	.put("/quota", requireCameraLocal, async (c) => {
		const auth = c.get("cameraAuth");
		const parsed = await parseJsonBody(c, validateCloudQuotaRequest);
		if (!parsed.ok) return jsonError(c, parsed.error, 400);

		const res = await getHub(c.env).setCloudQuota(auth.camera, parsed.data.quota_bytes, auth.nonce);
		if (!res.ok) return jsonError(c, "unauthorized", 401);

		return c.json<CloudQuotaResponse>({
			quota_bytes: res.quota_bytes,
			used_bytes: res.used_bytes,
		});
	});
