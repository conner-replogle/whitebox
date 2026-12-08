// Runtime validators that narrow unknown JSON bodies into strongly-typed API request contracts.

import type {
	CloudDeleteRequest,
	CloudQuotaRequest,
	FeedbackLoginRequest,
	FeedbackStatusUpdateRequest,
	FeedbackSubmissionRequest,
	PresenceRequest,
} from "../../shared/api.ts";
import { MAX_DELETE_KEYS, validateCloudKey } from "../cloud/keys.ts";
import { isFeedbackCategory, isFeedbackStatus } from "../feedback/store.ts";
import { fail, isRecord, ok, type ParseResult } from "../lib/http.ts";

export function validatePresenceRequest(raw: unknown): ParseResult<PresenceRequest> {
	if (!isRecord(raw) || typeof raw.d !== "string" || typeof raw.p !== "string") {
		return fail("bad request");
	}
	return ok({ d: raw.d, p: raw.p });
}

export function validateCloudDeleteRequest(raw: unknown): ParseResult<CloudDeleteRequest> {
	if (!isRecord(raw) || !Array.isArray(raw.keys) || raw.keys.length > MAX_DELETE_KEYS) {
		return fail("bad request");
	}
	const keys = raw.keys.filter((k): k is string => typeof k === "string" && validateCloudKey(k));
	return ok({ keys });
}

export function validateCloudQuotaRequest(raw: unknown): ParseResult<CloudQuotaRequest> {
	if (
		!isRecord(raw) ||
		typeof raw.quota_bytes !== "number" ||
		!Number.isFinite(raw.quota_bytes) ||
		raw.quota_bytes <= 0
	) {
		return fail("bad request");
	}
	return ok({ quota_bytes: raw.quota_bytes });
}

function optionalString(value: unknown): string | null | undefined {
	if (value === undefined || value === null) return value;
	return typeof value === "string" ? value : undefined;
}

export function validateFeedbackSubmissionRequest(raw: unknown): ParseResult<FeedbackSubmissionRequest> {
	if (!isRecord(raw) || typeof raw.message !== "string" || !raw.message.trim()) {
		return fail("message is required");
	}
	return ok({
		category: isFeedbackCategory(raw.category) ? raw.category : undefined,
		message: raw.message,
		camera_id: optionalString(raw.camera_id),
		camera_name: optionalString(raw.camera_name),
		app_version: optionalString(raw.app_version),
		ios_version: optionalString(raw.ios_version),
		device_model: optionalString(raw.device_model),
		network_type: optionalString(raw.network_type),
		diagnostics: raw.diagnostics,
	});
}

export function validateFeedbackLoginRequest(raw: unknown): ParseResult<FeedbackLoginRequest> {
	if (!isRecord(raw) || typeof raw.token !== "string") {
		return fail("invalid token");
	}
	return ok({ token: raw.token });
}

export function validateFeedbackStatusUpdateRequest(raw: unknown): ParseResult<FeedbackStatusUpdateRequest> {
	if (!isRecord(raw) || typeof raw.status !== "string") {
		return fail("bad request");
	}
	if (!isFeedbackStatus(raw.status)) {
		return fail("not found or invalid status");
	}
	return ok({ status: raw.status });
}
