// Single-account auth for now: one viewer password -> signed session cookie,
// and one bearer token per camera deployment for WHIP ingest.

const COOKIE = "wb_session";
const SESSION_TTL_S = 60 * 60 * 24 * 30;
const enc = new TextEncoder();

function b64url(buf: ArrayBuffer): string {
	return btoa(String.fromCharCode(...new Uint8Array(buf)))
		.replace(/\+/g, "-")
		.replace(/\//g, "_")
		.replace(/=+$/, "");
}

async function hmac(secret: string, data: string): Promise<string> {
	const key = await crypto.subtle.importKey("raw", enc.encode(secret), { name: "HMAC", hash: "SHA-256" }, false, [
		"sign",
	]);
	return b64url(await crypto.subtle.sign("HMAC", key, enc.encode(data)));
}

/** Constant-time string compare (hashes both sides so lengths never leak). */
export async function safeEqual(a: string, b: string): Promise<boolean> {
	const [ha, hb] = await Promise.all([
		crypto.subtle.digest("SHA-256", enc.encode(a)),
		crypto.subtle.digest("SHA-256", enc.encode(b)),
	]);
	return crypto.subtle.timingSafeEqual(ha, hb);
}

export async function makeSessionCookie(secret: string): Promise<string> {
	const exp = Math.floor(Date.now() / 1000) + SESSION_TTL_S;
	const payload = `v1.${exp}`;
	const sig = await hmac(secret, payload);
	return `${COOKIE}=${payload}.${sig}; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age=${SESSION_TTL_S}`;
}

export function clearSessionCookie(): string {
	return `${COOKIE}=; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age=0`;
}

export async function hasValidSession(req: Request, secret: string): Promise<boolean> {
	const raw = req.headers.get("Cookie") ?? "";
	const m = new RegExp(`(?:^|;\\s*)${COOKIE}=([^;]+)`).exec(raw);
	if (!m) return false;
	const parts = m[1].split(".");
	if (parts.length !== 3 || parts[0] !== "v1") return false;
	const exp = Number(parts[1]);
	if (!Number.isFinite(exp) || exp < Date.now() / 1000) return false;
	return safeEqual(parts[2], await hmac(secret, `v1.${parts[1]}`));
}

export async function hasBearer(req: Request, token: string): Promise<boolean> {
	const h = req.headers.get("Authorization") ?? "";
	if (!h.startsWith("Bearer ") || !token) return false;
	return safeEqual(h.slice(7), token);
}
