// User feedback & diagnostics collection + admin dashboard API routes (D1).

import { Hono } from "hono";
import type {
	FeedbackCreatedResponse,
	FeedbackDetailRow,
	FeedbackReportsResponse,
	OkResponse,
} from "../../shared/api.ts";
import { safeEqual } from "../auth/crypto.ts";
import { extractDeviceToken, hasBearer } from "../auth/headers.ts";
import { DASH_COOKIE_NAME, requireDashboardAdmin, requireFeedbackDb } from "../auth/middleware.ts";
import { type AppEnv, getHub } from "../env.ts";
import {
	deleteFeedback,
	getFeedback,
	insertFeedback,
	listFeedback,
	parseFeedbackFilterStatus,
	setFeedbackStatus,
} from "../feedback/store.ts";
import { jsonError, parseIntQuery, parseJsonBody } from "../lib/http.ts";
import {
	validateFeedbackLoginRequest,
	validateFeedbackStatusUpdateRequest,
	validateFeedbackSubmissionRequest,
} from "./validators.ts";

const DASH_COOKIE_MAX_AGE_SECS = 2_592_000; // 30 days

export const feedbackRoutes = new Hono<AppEnv>()
	.post("/", requireFeedbackDb, async (c) => {
		const db = c.get("feedbackDb");

		let deviceId: string | null = null;
		const camera = c.req.query("camera") ?? "";
		const devToken = extractDeviceToken(c.req.raw);

		if (devToken && camera) {
			deviceId = await getHub(c.env).verifyDevice(camera, devToken, "cloud");
			if (!deviceId) return jsonError(c, "unauthorized", 401);
		} else if (c.env.DASH_TOKEN && (await hasBearer(c.req.raw, c.env.DASH_TOKEN))) {
			deviceId = "admin";
		} else {
			return jsonError(c, "unauthorized", 401);
		}

		const parsed = await parseJsonBody(c, validateFeedbackSubmissionRequest);
		if (!parsed.ok) return jsonError(c, parsed.error, 400);

		const created = await insertFeedback(db, deviceId, parsed.data);
		return c.json<FeedbackCreatedResponse, 201>(created, 201);
	})
	.post("/login", async (c) => {
		const secret = c.env.DASH_TOKEN ?? "";
		if (!secret) return jsonError(c, "dashboard token not configured", 503);

		const parsed = await parseJsonBody(c, validateFeedbackLoginRequest);
		if (!parsed.ok || !(await safeEqual(parsed.data.token, secret))) {
			return jsonError(c, "invalid token", 401);
		}

		c.header(
			"Set-Cookie",
			`${DASH_COOKIE_NAME}=${encodeURIComponent(secret)}; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=${DASH_COOKIE_MAX_AGE_SECS}`,
		);
		return c.json<OkResponse>({ ok: true });
	})
	.post("/logout", (c) => {
		c.header("Set-Cookie", `${DASH_COOKIE_NAME}=; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=0`);
		return c.json<OkResponse>({ ok: true });
	})
	.get("/reports", requireFeedbackDb, requireDashboardAdmin, async (c) => {
		const db = c.get("feedbackDb");
		const status = parseFeedbackFilterStatus(c.req.query("status"));
		const query = c.req.query("q") ?? "";
		const limit = parseIntQuery(c, "limit", 100);
		const reports = await listFeedback(db, status, query, limit);
		return c.json<FeedbackReportsResponse>({ reports });
	})
	.get("/reports/:id", requireFeedbackDb, requireDashboardAdmin, async (c) => {
		const db = c.get("feedbackDb");
		const row = await getFeedback(db, c.req.param("id"));
		if (!row) return jsonError(c, "not found", 404);
		return c.json<FeedbackDetailRow>(row);
	})
	.patch("/reports/:id", requireFeedbackDb, requireDashboardAdmin, async (c) => {
		const db = c.get("feedbackDb");
		const parsed = await parseJsonBody(c, validateFeedbackStatusUpdateRequest);
		if (!parsed.ok) return jsonError(c, parsed.error, 400);

		const updated = await setFeedbackStatus(db, c.req.param("id"), parsed.data.status);
		if (!updated) return jsonError(c, "not found or invalid status", 400);
		return c.json<OkResponse>({ ok: true });
	})
	.delete("/reports/:id", requireFeedbackDb, requireDashboardAdmin, async (c) => {
		const db = c.get("feedbackDb");
		const deleted = await deleteFeedback(db, c.req.param("id"));
		if (!deleted) return jsonError(c, "not found", 404);
		return c.json<OkResponse>({ ok: true });
	});
