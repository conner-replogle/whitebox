import type { IceServer } from "../../shared/api.ts";

export interface TurnEnv {
	TURN_KEY_ID?: string;
	TURN_KEY_API_TOKEN?: string;
}

const DEFAULT_STUN_SERVER: IceServer = {
	urls: ["stun:stun.cloudflare.com:3478"],
};

const TURN_CREDENTIAL_TTL_SECS = 86_400; // 24 hours

interface CloudflareTurnResponse {
	iceServers: IceServer[] | IceServer;
}

/** Return STUN always, plus 24-hour Cloudflare TURN credentials when configured. */
export async function fetchIceServers(env: TurnEnv): Promise<IceServer[]> {
	if (!env.TURN_KEY_ID || !env.TURN_KEY_API_TOKEN) {
		return [DEFAULT_STUN_SERVER];
	}

	try {
		const endpoint = `https://rtc.live.cloudflare.com/v1/turn/keys/${env.TURN_KEY_ID}/credentials/generate-ice-servers`;
		const res = await fetch(endpoint, {
			method: "POST",
			headers: {
				Authorization: `Bearer ${env.TURN_KEY_API_TOKEN}`,
				"Content-Type": "application/json",
			},
			body: JSON.stringify({ ttl: TURN_CREDENTIAL_TTL_SECS }),
		});
		if (!res.ok) {
			throw new Error(`TURN ${res.status}: ${await res.text()}`);
		}
		const body = await res.json<CloudflareTurnResponse>();
		const servers = Array.isArray(body.iceServers) ? body.iceServers : [body.iceServers];
		return [DEFAULT_STUN_SERVER, ...servers];
	} catch (err) {
		console.error("turn credentials", err);
		return [DEFAULT_STUN_SERVER];
	}
}
