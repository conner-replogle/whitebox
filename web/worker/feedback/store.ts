// D1 repository for user feedback & debug diagnostics reports.

import {
	FEEDBACK_CATEGORIES,
	FEEDBACK_STATUSES,
	type FeedbackCategory,
	type FeedbackCreatedResponse,
	type FeedbackDetailRow,
	type FeedbackFilterStatus,
	type FeedbackStatus,
	type FeedbackSubmissionRequest,
	type FeedbackSummaryRow,
} from "../../shared/api.ts";

const VALID_CATEGORIES = new Set<string>(FEEDBACK_CATEGORIES);
const VALID_STATUSES = new Set<string>(FEEDBACK_STATUSES);

const MAX_MESSAGE_LEN = 8000;
const MAX_DIAGNOSTICS_LEN = 450_000;
const MAX_LIST_LIMIT = 250;

export function isFeedbackCategory(value: unknown): value is FeedbackCategory {
	return typeof value === "string" && VALID_CATEGORIES.has(value);
}

export function isFeedbackStatus(value: unknown): value is FeedbackStatus {
	return typeof value === "string" && VALID_STATUSES.has(value);
}

export function parseFeedbackFilterStatus(value: string | undefined): FeedbackFilterStatus {
	return isFeedbackStatus(value) ? value : "all";
}

function cleanOptionalText(value: unknown, maxLen: number): string | null {
	if (typeof value !== "string") return null;
	const trimmed = value.trim();
	return trimmed ? trimmed.slice(0, maxLen) : null;
}

function serializeDiagnostics(diagnostics: unknown): string {
	if (diagnostics === undefined) return "{}";
	const raw = JSON.stringify(diagnostics);
	if (raw.length <= MAX_DIAGNOSTICS_LEN) return raw;
	return JSON.stringify({ truncated: true, preview: raw.slice(0, MAX_DIAGNOSTICS_LEN - 64) });
}

export async function insertFeedback(
	db: D1Database,
	deviceId: string | null,
	input: FeedbackSubmissionRequest,
): Promise<FeedbackCreatedResponse> {
	const created_ms = Date.now();
	const id = `fb_${created_ms.toString(36)}_${crypto.randomUUID().slice(0, 8)}`;
	const category: FeedbackCategory = isFeedbackCategory(input.category) ? input.category : "bug";
	const message = input.message.trim().slice(0, MAX_MESSAGE_LEN);
	if (!message) throw new Error("message is required");

	const diagnosticsJson = serializeDiagnostics(input.diagnostics);

	await db
		.prepare(
			`INSERT INTO feedback_reports
			 (id, created_ms, status, category, message, device_id, camera_id, camera_name, app_version, ios_version, device_model, network_type, diagnostics_json)
			 VALUES (?, ?, 'open', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
		)
		.bind(
			id,
			created_ms,
			category,
			message,
			deviceId,
			cleanOptionalText(input.camera_id, 64),
			cleanOptionalText(input.camera_name, 64),
			cleanOptionalText(input.app_version, 64),
			cleanOptionalText(input.ios_version, 64),
			cleanOptionalText(input.device_model, 64),
			cleanOptionalText(input.network_type, 32),
			diagnosticsJson,
		)
		.run();

	return { id, created_ms };
}

export async function listFeedback(
	db: D1Database,
	status: FeedbackFilterStatus,
	query: string,
	limit = 100,
): Promise<FeedbackSummaryRow[]> {
	const cap = Math.max(1, Math.min(limit, MAX_LIST_LIMIT));
	const clauses: string[] = [];
	const binds: unknown[] = [];

	if (status !== "all") {
		clauses.push("status = ?");
		binds.push(status);
	}

	const trimmed = query.trim();
	if (trimmed) {
		clauses.push("(message LIKE ? OR camera_name LIKE ? OR category LIKE ? OR id LIKE ?)");
		const pattern = `%${trimmed}%`;
		binds.push(pattern, pattern, pattern, pattern);
	}

	const where = clauses.length > 0 ? `WHERE ${clauses.join(" AND ")}` : "";
	binds.push(cap);

	const result = await db
		.prepare(
			`SELECT id, created_ms, status, category, message, device_id, camera_id, camera_name, app_version, ios_version, device_model, network_type
			 FROM feedback_reports ${where}
			 ORDER BY created_ms DESC LIMIT ?`,
		)
		.bind(...binds)
		.all<FeedbackSummaryRow>();

	return result.results ?? [];
}

export async function getFeedback(db: D1Database, id: string): Promise<FeedbackDetailRow | null> {
	return db
		.prepare(
			`SELECT id, created_ms, status, category, message, device_id, camera_id, camera_name, app_version, ios_version, device_model, network_type, diagnostics_json
			 FROM feedback_reports WHERE id = ?`,
		)
		.bind(id)
		.first<FeedbackDetailRow>();
}

export async function setFeedbackStatus(
	db: D1Database,
	id: string,
	status: FeedbackStatus,
): Promise<boolean> {
	const result = await db
		.prepare("UPDATE feedback_reports SET status = ? WHERE id = ?")
		.bind(status, id)
		.run();
	return (result.meta.changes ?? 0) > 0;
}

export async function deleteFeedback(db: D1Database, id: string): Promise<boolean> {
	const result = await db.prepare("DELETE FROM feedback_reports WHERE id = ?").bind(id).run();
	return (result.meta.changes ?? 0) > 0;
}
