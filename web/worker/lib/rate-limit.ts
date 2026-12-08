// In-memory sliding-window rate limiters for Durable Object hot paths.
// Because a Durable Object only hibernates when idle, its sliding window has
// already expired by the time it wakes up.

const MAX_TRACKED_KEYS = 1000;

/** Per-key sliding-window rate limiter. */
export class KeyedRateLimiter {
	private readonly events = new Map<string, number[]>();
	private readonly windowMs: number;
	private readonly limit: number;

	constructor(windowMs: number, limit: number) {
		this.windowMs = windowMs;
		this.limit = limit;
	}

	/** Record an event for `key` if under the window limit; returns false when rate-limited. */
	allow(key: string, now = Date.now()): boolean {
		const since = now - this.windowMs;
		this.pruneIfNeeded(since);
		const recent = (this.events.get(key) ?? []).filter((ts) => ts > since);
		if (recent.length >= this.limit) {
			this.events.set(key, recent);
			return false;
		}
		recent.push(now);
		this.events.set(key, recent);
		return true;
	}

	private pruneIfNeeded(since: number): void {
		if (this.events.size <= MAX_TRACKED_KEYS) return;
		for (const [k, timestamps] of this.events) {
			if (!timestamps.some((ts) => ts > since)) {
				this.events.delete(k);
			}
		}
	}
}

/** Combined per-key and global sliding-window rate limiter (e.g. socket connects). */
export class GlobalAndKeyedRateLimiter {
	private readonly byKey = new Map<string, number[]>();
	private all: number[] = [];
	private readonly windowMs: number;
	private readonly perKeyLimit: number;
	private readonly totalLimit: number;

	constructor(windowMs: number, perKeyLimit: number, totalLimit: number) {
		this.windowMs = windowMs;
		this.perKeyLimit = perKeyLimit;
		this.totalLimit = totalLimit;
	}

	/** Record an event if both per-key and global limits allow it. */
	allow(key: string, now = Date.now()): boolean {
		const since = now - this.windowMs;
		this.all = this.all.filter((ts) => ts > since);

		if (this.byKey.size > MAX_TRACKED_KEYS) {
			for (const [k, timestamps] of this.byKey) {
				if (!timestamps.some((ts) => ts > since)) {
					this.byKey.delete(k);
				}
			}
		}

		const mine = (this.byKey.get(key) ?? []).filter((ts) => ts > since);
		if (mine.length >= this.perKeyLimit || this.all.length >= this.totalLimit) {
			this.byKey.set(key, mine);
			return false;
		}

		mine.push(now);
		this.byKey.set(key, mine);
		this.all.push(now);
		return true;
	}
}
