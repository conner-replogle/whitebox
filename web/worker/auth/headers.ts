import { safeEqual } from "./crypto.ts";

/** Constant-time check for `Authorization: Bearer <expected>`. */
export async function hasBearer(req: Request, expected: string): Promise<boolean> {
	const header = req.headers.get("Authorization") ?? "";
	if (!header.startsWith("Bearer ") || !expected) return false;
	return safeEqual(header.slice(7), expected);
}

/** Extract the device token from `Authorization: Whitebox <token>`, if present. */
export function extractDeviceToken(req: Request): string | null {
	const header = req.headers.get("Authorization") ?? "";
	return header.startsWith("Whitebox ") ? header.slice(9).trim() : null;
}

/** Extract the camera token from `Authorization: WhiteboxCamera <token>`, if present. */
export function extractCameraToken(req: Request): string | null {
	const header = req.headers.get("Authorization") ?? "";
	return header.startsWith("WhiteboxCamera ") ? header.slice(15).trim() : null;
}
