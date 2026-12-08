// Shared base64url and UTF-8 encoding utilities.

export const utf8Encoder = new TextEncoder();
export const utf8Decoder = new TextDecoder();

/** Encode bytes to unpadded base64url (RFC 4648 section 5). */
export function toBase64Url(input: ArrayBuffer | Uint8Array): string {
	const bytes = input instanceof Uint8Array ? input : new Uint8Array(input);
	let binary = "";
	for (const byte of bytes) {
		binary += String.fromCharCode(byte);
	}
	return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

/** Decode unpadded (or padded) base64url into an owned Uint8Array. */
export function fromBase64Url(encoded: string): Uint8Array<ArrayBuffer> {
	const base64 = encoded.replace(/-/g, "+").replace(/_/g, "/") + "===".slice((encoded.length + 3) % 4);
	const binary = atob(base64);
	const out = new Uint8Array(binary.length);
	for (let i = 0; i < binary.length; i++) {
		out[i] = binary.charCodeAt(i);
	}
	return out;
}
