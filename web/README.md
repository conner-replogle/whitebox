# web: Whitebox cloud + app

One Cloudflare Worker serves everything: the API and signaling hub (Hono +
a Durable Object) and the React PWA (static assets). They build and deploy
together, so the app and the API it talks to can never drift apart.

```
npm install
npm run dev        # Vite + workerd: app, API and Hub DO on http://localhost:5173
npm run typecheck  # app, worker and config projects
npm run deploy     # build both, then `wrangler deploy` (one Worker)
npm run cf-typegen # regenerate worker/worker-configuration.d.ts after editing wrangler.jsonc
```

Local secrets go in `.dev.vars` (`CAMERA_TOKEN`, `VIEWER_PASSWORD`,
`SESSION_SECRET`); production secrets via `wrangler secret put`.

## Layout

```
worker/            Hono app (index.ts), Hub Durable Object (hub.ts), session auth (auth.ts)
shared/            HTTP API types shared by worker and app
../proto/ts        realtime protocol types (generated: cargo xtask proto)
src/
  main.tsx         providers: theme, React Query, tooltips, toasts
  app.tsx          auth gate: login page or camera page
  lib/             api.ts (typed fetch + query hooks), format.ts, utils.ts (cn)
  realtime/        framework-free hub client, control-channel RPC, CameraSession
                   (WebRTC); session-context.tsx binds it to React
  components/ui/   shadcn/ui primitives (generated: npx shadcn add <name>)
  components/      app-wide building blocks (shell, status badge, icon button…)
  features/        screens, one folder each (auth/, camera/)
```

Routing in the Worker: `/api/*` runs the Hono app first; every other path is
served from the built assets, with SPA fallback to `index.html`.

## UI conventions

These keep the app consistent; follow them when adding screens.

* **Primitives come from shadcn/ui** (`components/ui`). Don't hand-roll a
  button, input, badge or menu; add the shadcn component instead. Editing a
  primitive changes it everywhere, which is the point (e.g. `toggle.tsx`'s
  "on" state is the primary color for every segmented control).
* **Color comes from tokens, never raw values.** Neutral UI uses the shadcn
  tokens (`bg-card`, `text-muted-foreground`, `border`…). Meaningful states use
  the app's semantic tokens in `index.css`: `live` (red), `motion` (amber),
  `recording` (blue), `success`. Both light and dark themes define all of them.
* **One component per recurring pattern** in `components/`:
  * `StatusBadge` / `STATUS`: how a connection state looks, everywhere.
  * `IconButton`: icon-only buttons always carry a label, shown as a tooltip.
  * `PropertyList`: label/value facts.
  * `EmptyState`: "nothing here yet" inside a card.
  * `AppShell`: header and page width for signed-in screens.
* **Cards are the unit of layout.** Each panel is a `Card` with `CardHeader`
  (title, one-line description, optional `CardAction`) and `CardContent`.
  Pages use the shared two-column `PageLayout` (main + 20rem aside, stacked on
  small screens) with `gap-4 lg:gap-6`.
* **Feedback:** command failures and one-off notices are toasts (`sonner`);
  persistent states (offline, reconnecting) are shown in place, where the
  user is looking (the video overlay), never as toasts.
* **Disabled, not hidden:** controls that need a live camera are disabled
  while it's unavailable, with the reason visible nearby.
* **Times** go through `lib/format.ts` so every timestamp reads the same.
* **Accessibility:** every control has a visible or `aria-label`; the
  timeline is a keyboard slider (←/→ move, Shift for larger steps, +/− zoom,
  Enter plays); arrow keys pan/tilt when nothing is focused; push-to-talk
  works with Space.

## Recordings timeline

Always covers the last 24 hours (`features/camera/timeline*.ts(x)`). The view
zooms from the whole day down to one minute: wheel or trackpad pinch (anchored
under the pointer), two-finger pinch on touch, the 24h/6h/1h/10m/1m presets or
−/+. Drag (or scroll sideways) to pan; click/tap to play from that moment
(clicks near a motion event start just before it). The overview strip under it
shows the whole day and the zoomed window: click or drag it to jump. During
playback the view follows the playhead until you move it yourself. The window
math is pure and lives in `timeline-window.ts`.

## State

* Server state (session, ICE servers) is React Query (`lib/api.ts`).
* Realtime state lives in `CameraSession`, a plain class with an immutable
  snapshot. Components subscribe to slices with
  `useSessionState(s => s.field)` and call actions on `useCameraSession()`.
  Select fields, not new objects, or the component re-renders forever.
