// Hono application wiring for the Whitebox relay.
// Kept separate from `index.ts` (which exports the `Hub` Durable Object) so HTTP
// routes can be imported and tested in Node without loading `cloudflare:workers`.

import { Hono } from "hono";
import type { AppEnv } from "./env.ts";
import { FEEDBACK_DASH_HTML } from "./feedback/dashboard.ts";
import { jsonError } from "./lib/http.ts";
import { cloudRoutes } from "./routes/cloud.ts";
import { feedbackRoutes } from "./routes/feedback.ts";
import { relayRoutes } from "./routes/relay.ts";

const api = new Hono<AppEnv>()
	.use(async (c, next) => {
		await next();
		c.header("Cache-Control", "no-store");
	})
	.route("/", relayRoutes)
	.route("/cloud", cloudRoutes)
	.route("/feedback", feedbackRoutes);

export const app = new Hono<AppEnv>()
	.get("/feedback", (c) => c.html(FEEDBACK_DASH_HTML))
	.route("/api", api)
	.all("/api/*", (c) => jsonError(c, "not found", 404))
	.get("/", (c) => c.text("whitebox relay. Cameras are viewed in the Whitebox iPhone app.\n"))
	.all("*", (c) => c.text("not found\n", 404));

app.onError((err, c) => {
	console.error(err);
	return jsonError(c, "internal error", 500);
});

/** Exported Hono RPC route schema for strongly-typed clients. */
export type AppType = typeof app;
