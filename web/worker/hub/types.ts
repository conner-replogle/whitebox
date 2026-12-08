import type { DebugSocketAttachment } from "../../shared/api.ts";

// Protocol constants (must match crates/wb-proto byte-for-byte).
export const PROTOCOL_VERSION = 2;
export const SUBPROTOCOL = "whitebox.v2";
export const PING_TEXT = '{"v":2,"type":"ping"}';
export const PONG_TEXT = '{"v":2,"type":"pong"}';

/** Largest frame relayed. Sealed SDP is a few KiB. */
export const MAX_FRAME_BYTES = 64 * 1024;

export const MINUTE_MS = 60 * 1000;
export const HOUR_MS = 60 * MINUTE_MS;

// Guest admission & budget limits (setup guests and invite guests have separate pools).
export const GUEST_MAX = 8;
export const RV_GUEST_MAX = 8;
export const GUEST_MAX_PER_IP = 2;
export const GUEST_TTL_MS = 3 * MINUTE_MS;
export const GUEST_MAX_FRAMES = 16;
export const GUEST_CONNECTS_PER_IP = 6;
export const GUEST_CONNECTS_TOTAL = 60;

// Camera sign-in rate limits.
export const CAMERA_CONNECTS_PER_IP = 10;
export const CAMERA_CONNECTS_TOTAL = 120;

// Push alert & presence rate limits.
export const PUSHES_PER_MINUTE = 30;
export const PRESENCE_PER_HOUR = 30;

// Sealed alert image constraints & limits.
export const ALERT_IMAGE_BYTES = 12 + 40 * 1024 + 16;
export const ALERT_IMAGE_TTL_MS = 10 * MINUTE_MS;
export const ALERT_IMAGES_PER_MINUTE = 10;
export const ALERT_IMAGES_HELD = 20;
export const ALERT_IMAGE_FETCHES_PER_IP = 60;

export const RENDEZVOUS_ID_PATTERN = /^[A-Za-z0-9_-]{8,32}$/;
export const RENDEZVOUS_TARGET_PATTERN = /^rv:[A-Za-z0-9_-]{8,32}$/;
export const ALERT_IMAGE_ID_PATTERN = /^[A-Za-z0-9_-]{22}$/;
export const BASE64URL_PATTERN = /^[A-Za-z0-9_-]+$/;
export const PRESENCE_BLOB_PATTERN = /^[A-Za-z0-9_-]{8,700}$/;
export const APNS_TOKEN_PATTERN = /^[0-9a-fA-F]{32,200}$/;

export type EntityKind = "camera" | "device" | "guest";
export type SocketAttachment = DebugSocketAttachment;

export const GUEST_ALLOWED_FRAME_TYPES = new Set(["hello", "ping", "pong", "sealed"]);

export const socketTag = (kind: EntityKind, id: string): string => `${kind}:${id}`;
export const presenceKey = (camera: string, device: string): string => `presence:${camera}:${device}`;
export const presencePrefix = (camera: string): string => `presence:${camera}:`;
export const registryKey = (camera: string): string => `devices:${camera}`;
export const guestsOpenKey = (camera: string): string => `guests:${camera}`;

/** Per-client rate-limit bucket key: exact IPv4 address, or /64 prefix for IPv6. */
export function clientKey(ip: string): string {
	if (!ip.includes(":")) return ip;
	return `${ip.split(":").slice(0, 4).join(":")}::/64`;
}
