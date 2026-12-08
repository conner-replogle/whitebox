import type { Context } from "hono";
import type { ContentfulStatusCode } from "hono/utils/http-status";
import type { ApiError } from "../../shared/api.ts";

// ────────────────────── Typed Validation & JSON Parsing ────────────────────

export type ParseResult<T> = { ok: true; data: T } | { ok: false; error: string };
export type Validator<T> = (raw: unknown) => ParseResult<T>;

export const ok = <T>(data: T): ParseResult<T> => ({ ok: true, data });
export const fail = (error: string): ParseResult<never> => ({ ok: false, error });

export function isRecord(value: unknown): value is Record<string, unknown> {
	return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** Parse and validate a JSON request body into a strongly-typed value `T`. */
export async function parseJsonBody<T>(c: Context, validate: Validator<T>): Promise<ParseResult<T>> {
	let raw: unknown;
	try {
		raw = await c.req.json();
	} catch {
		return fail("bad request");
	}
	return validate(raw);
}

/** Send a strongly-typed JSON error response conforming to `ApiError`. */
export function jsonError<S extends ContentfulStatusCode>(c: Context, error: string, status: S) {
	return c.json<ApiError, S>({ error }, status);
}

// ───────────────────────── Header & Query Helpers ─────────────────────────

/** Parse a non-negative integer header value, falling back to `fallback`. */
export function parseNumericHeader(c: Context, name: string, fallback = 0): number {
	const value = Number(c.req.header(name) ?? String(fallback));
	return Number.isFinite(value) ? value : fallback;
}

/** Parse a bounded integer query parameter. */
export function parseIntQuery(c: Context, name: string, fallback: number): number {
	const raw = c.req.query(name);
	if (!raw) return fallback;
	const value = Number(raw);
	return Number.isFinite(value) && value !== 0 ? value : fallback;
}

/** Extract a URL-decoded cookie value by exact name from the Cookie header. */
export function getCookie(req: Request, name: string): string | null {
	const raw = req.headers.get("Cookie") ?? "";
	for (const part of raw.split(";")) {
		const idx = part.indexOf("=");
		if (idx < 0) continue;
		if (part.slice(0, idx).trim() === name) {
			try {
				return decodeURIComponent(part.slice(idx + 1).trim());
			} catch {
				return null;
			}
		}
	}
	return null;
}

// ──────────────────────────── HTTP Byte Ranges ────────────────────────────

export interface ByteRange {
	offset: number;
	length: number;
}

/** Parse a single `Range: bytes=start-end` header against a known object size. */
export function parseByteRange(header: string | null, total: number): ByteRange | "invalid" | null {
	if (!header) return null;
	const match = /^bytes=(\d*)-(\d*)$/.exec(header.trim());
	if (!match) return "invalid";
	const [, rawStart, rawEnd] = match;
	if (rawStart === "" && rawEnd === "") return "invalid";
	if (total <= 0) return "invalid";

	let start: number;
	let end: number;
	if (rawStart === "") {
		const suffix = Number(rawEnd);
		if (!Number.isSafeInteger(suffix) || suffix <= 0) return "invalid";
		start = Math.max(0, total - suffix);
		end = total - 1;
	} else {
		start = Number(rawStart);
		end = rawEnd === "" ? total - 1 : Math.min(Number(rawEnd), total - 1);
		if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start < 0 || start >= total || end < start) {
			return "invalid";
		}
	}
	return { offset: start, length: end - start + 1 };
}
