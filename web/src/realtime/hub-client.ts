// Typed client for the hub WebSocket (protocol: crates/wb-proto, whitebox.v1).
import type { HubFrame, HubMsg } from "@proto";

export const VERSION = 1;
export const SUBPROTOCOL = "whitebox.v1";

type Handler = (frame: HubFrame) => void;
export type HubState = "connecting" | "open" | "closed";

export class HubClient {
  private ws: WebSocket | null = null;
  private retry: ReturnType<typeof setTimeout> | undefined;
  private closed = false;
  private deep: ReturnType<typeof setInterval> | undefined;
  private deepPending: { id: number; at: number } | null = null;
  private deepId = 0;
  myId: string | null = null;
  build: string | null = null;

  private onFrame: Handler;
  private onState: (s: HubState) => void;

  constructor(onFrame: Handler, onState: (s: HubState) => void) {
    this.onFrame = onFrame;
    this.onState = onState;
  }

  connect() {
    this.closed = false;
    if (this.ws && this.ws.readyState <= WebSocket.OPEN) return;
    this.onState("connecting");
    const ws = new WebSocket(`${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/api/ws`, [SUBPROTOCOL]);
    this.ws = ws;
    ws.onopen = () => {
      this.send({ type: "hello", role: "viewer", client: `pwa/${__APP_VERSION__}`, capabilities: ["webrtc", "talkback", "playback"] });
      this.onState("open");
      // Deep ping (has an id ⇒ wakes the hub object, not just the edge): after
      // a deploy, that wake-up makes an old-version hub close us (1012) so we
      // reconnect to the new one; no answer at all also means reconnect.
      clearInterval(this.deep);
      this.deepPending = null;
      this.deep = setInterval(() => {
        if (this.deepPending && Date.now() - this.deepPending.at > 10_000) return ws.close();
        if (this.deepPending) return;
        const id = ++this.deepId;
        this.deepPending = { id, at: Date.now() };
        if (ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ v: VERSION, id, type: "ping" }));
      }, 30_000);
    };
    ws.onmessage = (ev) => {
      let frame: HubFrame;
      try {
        frame = JSON.parse(ev.data);
      } catch {
        return;
      }
      if (frame.v !== VERSION) return console.warn("hub: ignoring frame of version", frame.v);
      if (frame.type === "welcome") {
        this.myId = frame.peer_id;
        this.build = frame.build ?? null;
      }
      if (frame.type === "pong" && frame.id != null && frame.id === this.deepPending?.id) {
        this.deepPending = null;
        return;
      }
      this.onFrame(frame);
    };
    ws.onclose = () => {
      clearInterval(this.deep);
      this.onState("closed");
      if (!this.closed) this.retry = setTimeout(() => this.connect(), 2000);
    };
  }

  close() {
    this.closed = true;
    clearTimeout(this.retry);
    this.ws?.close();
    this.ws = null;
  }

  /** Send a message, optionally addressed to a peer. */
  send(msg: HubMsg, to?: string) {
    if (this.ws?.readyState !== WebSocket.OPEN) return false;
    const frame: HubFrame = { v: VERSION, ...(to ? { to } : {}), ...msg };
    this.ws.send(JSON.stringify(frame));
    return true;
  }
}
