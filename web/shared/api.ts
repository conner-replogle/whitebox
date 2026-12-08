// Strongly-typed HTTP API contracts for the Whitebox relay (worker/routes/*).
// Realtime WebSocket + control channel types live in proto/ts.

// ──────────────────────────── Common Responses ────────────────────────────

export interface ApiError {
	error: string;
}

export interface OkResponse {
	ok: true;
}

export interface VersionResponse {
	build: string;
}

// ──────────────────────────── Relay & Signaling ───────────────────────────

export interface IceServer {
	urls: string | string[];
	username?: string;
	credential?: string;
}

export interface IceResponse {
	iceServers: IceServer[];
}

export interface PresenceRequest {
	/** Device id. */
	d: string;
	/** Sealed presence ciphertext (base64url). */
	p: string;
}

export interface DebugSocketAttachment {
	kind: "camera" | "device" | "guest";
	id: string;
	client?: string;
	expires?: number;
	frames?: number;
	rv?: string;
	ip?: string;
	camera?: string;
}

export interface DebugSocketInfo {
	tags: string[];
	attachment: DebugSocketAttachment;
	readyState: number;
}

export type DebugSocketsResponse = DebugSocketInfo[];

// ──────────────────────────── E2E Cloud Storage ───────────────────────────

export const CLOUD_OBJECT_KINDS = ["seg", "idx", "thm", "manifest", "keyring"] as const;
export type CloudObjectKind = (typeof CLOUD_OBJECT_KINDS)[number];

export interface CloudObjectInfo {
	key: string;
	bytes: number;
	kind: CloudObjectKind;
	epoch: number;
	start_ms: number;
	end_ms: number;
	updated_ms: number;
}

export interface CloudCameraUsage {
	camera: string;
	used_bytes: number;
	quota_bytes: number;
	object_count: number;
	segment_count: number;
	oldest_ms: number | null;
	newest_ms: number | null;
}

export interface CloudUsageResponse {
	total_used_bytes: number;
	total_quota_bytes: number;
	cameras: CloudCameraUsage[];
}

export interface CloudListResponse {
	objects: CloudObjectInfo[];
	used_bytes: number;
	quota_bytes: number;
}

export interface CloudPutResponse {
	key: string;
	bytes: number;
	used_bytes: number;
	quota_bytes: number;
}

export interface CloudQuotaExceededError extends ApiError {
	used_bytes: number;
	quota_bytes: number;
}

export interface CloudDeleteRequest {
	keys: string[];
}

export interface CloudDeleteResponse {
	deleted: number;
	used_bytes: number;
	quota_bytes: number;
}

export interface CloudQuotaRequest {
	quota_bytes: number;
}

export interface CloudQuotaResponse {
	quota_bytes: number;
	used_bytes: number;
}

// ──────────────────────── Feedback & Diagnostics ──────────────────────────

export const FEEDBACK_CATEGORIES = ["bug", "playback", "connectivity", "feature", "other"] as const;
export type FeedbackCategory = (typeof FEEDBACK_CATEGORIES)[number];

export const FEEDBACK_STATUSES = ["open", "resolved"] as const;
export type FeedbackStatus = (typeof FEEDBACK_STATUSES)[number];
export type FeedbackFilterStatus = FeedbackStatus | "all";

export interface FeedbackSubmissionRequest {
	category?: FeedbackCategory;
	message: string;
	camera_id?: string | null;
	camera_name?: string | null;
	app_version?: string | null;
	ios_version?: string | null;
	device_model?: string | null;
	network_type?: string | null;
	diagnostics?: unknown;
}

export interface FeedbackCreatedResponse {
	id: string;
	created_ms: number;
}

export interface FeedbackSummaryRow {
	id: string;
	created_ms: number;
	status: FeedbackStatus;
	category: FeedbackCategory;
	message: string;
	device_id: string | null;
	camera_id: string | null;
	camera_name: string | null;
	app_version: string | null;
	ios_version: string | null;
	device_model: string | null;
	network_type: string | null;
}

export interface FeedbackDetailRow extends FeedbackSummaryRow {
	diagnostics_json: string;
}

export interface FeedbackReportsResponse {
	reports: FeedbackSummaryRow[];
}

export interface FeedbackLoginRequest {
	token: string;
}

export interface FeedbackStatusUpdateRequest {
	status: FeedbackStatus;
}

// ───────────────────────── Hub DO RPC Result Types ────────────────────────

export interface CameraNonce {
	n: string;
	t: number;
}

export type CloudCommitPutResult =
	| { status: "ok"; used_bytes: number; quota_bytes: number }
	| { status: "unauthorized" }
	| { status: "quota"; used_bytes: number; quota_bytes: number };

export type CloudDeleteRpcResult =
	| { ok: true; deleted: number; used_bytes: number; quota_bytes: number }
	| { ok: false };

export type CloudQuotaRpcResult =
	| { ok: true; quota_bytes: number; used_bytes: number }
	| { ok: false };

export type PresenceStatus = 204 | 400 | 404 | 429;
