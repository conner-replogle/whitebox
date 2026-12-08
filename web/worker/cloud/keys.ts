import { CLOUD_OBJECT_KINDS, type CloudObjectKind } from "../../shared/api.ts";

export const KEYRING_OBJECT_KEY = "keyring.json";
export const MAX_CLOUD_OBJECT_BYTES = 96 * 1024 * 1024; // 96 MiB safety cap per PUT
export const MAX_KEYRING_BYTES = 512 * 1024; // 512 KiB
export const MAX_DELETE_KEYS = 500;

const VALID_KINDS = new Set<string>(CLOUD_OBJECT_KINDS);
const SAFE_KEY_PATTERN = /^[A-Za-z0-9_./-]+$/;

export function isCloudObjectKind(value: string): value is CloudObjectKind {
	return VALID_KINDS.has(value);
}

/** Strict relative R2 object key check (prevents path traversal or escaping `<camera>/`). */
export function validateCloudKey(key: string): boolean {
	if (!key || key.length > 200) return false;
	if (key.startsWith("/") || key.endsWith("/") || key.includes("..") || key.includes("//")) return false;
	return SAFE_KEY_PATTERN.test(key);
}

/** Build the namespaced R2 key for a camera's object. */
export function r2KeyFor(camera: string, objKey: string): string {
	return `${camera}/${objKey}`;
}

export function contentTypeForKind(kind: CloudObjectKind): string {
	return kind === "manifest" || kind === "keyring" ? "application/json" : "application/octet-stream";
}
