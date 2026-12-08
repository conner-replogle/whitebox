import { MAX_SKEW_MS } from "../auth/crypto.ts";

/**
 * Single-use token nonce store backed by Durable Object SQLite.
 * Remembers each nonce until its timestamp validity window expires (`t + MAX_SKEW_MS`).
 */
export class NonceStore {
	private initialized = false;
	private readonly sql: SqlStorage;

	constructor(sql: SqlStorage) {
		this.sql = sql;
	}

	private ensureSchema(): SqlStorage {
		if (!this.initialized) {
			this.sql.exec("CREATE TABLE IF NOT EXISTS token_nonces (n TEXT PRIMARY KEY, expires INTEGER NOT NULL)");
			this.initialized = true;
		}
		return this.sql;
	}

	/** Consume `nonce` for timestamp `t`; returns false if it has already been seen. */
	consume(nonce: string, t: number, now = Date.now()): boolean {
		const sql = this.ensureSchema();
		sql.exec("DELETE FROM token_nonces WHERE expires < ?", now);
		const exists = sql.exec("SELECT 1 FROM token_nonces WHERE n = ?", nonce).toArray().length > 0;
		if (exists) return false;
		sql.exec("INSERT INTO token_nonces (n, expires) VALUES (?, ?)", nonce, t + MAX_SKEW_MS);
		return true;
	}
}
