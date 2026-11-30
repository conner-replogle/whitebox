// The WebRTC "control" data channel as typed request/response RPC.
import type { ControlFrame, ControlMsg, ErrorCode } from "@proto";

export const CONTROL_CHANNEL = "control";
const VERSION = 1;

export type Reply = Exclude<ControlMsg, { type: RequestType }>;
type RequestType = "ptz" | "ptz_stop" | "night" | "get_state" | "list_recordings" | "play" | "pause" | "resume" | "set_speed" | "live";
export type Request = Extract<ControlMsg, { type: RequestType }>;

export class ControlError extends Error {
  code: ErrorCode | null | undefined;
  constructor(code: ErrorCode | null | undefined, message: string) {
    super(message);
    this.code = code;
  }
}

export class Control {
  private nextId = 1;
  private pending = new Map<number, { resolve: (m: Reply) => void; reject: (e: Error) => void; timer: ReturnType<typeof setTimeout> }>();

  private dc: RTCDataChannel;

  constructor(dc: RTCDataChannel, onNotify: (m: Reply) => void) {
    this.dc = dc;
    dc.onmessage = (ev) => {
      let f: ControlFrame;
      try {
        f = JSON.parse(ev.data);
      } catch {
        return;
      }
      if (f.v !== VERSION) return;
      const p = f.id != null ? this.pending.get(f.id) : undefined;
      if (!p) return onNotify(f as Reply);
      this.pending.delete(f.id!);
      clearTimeout(p.timer);
      if (f.type === "ack" && !f.ok) p.reject(new ControlError(f.code, f.message ?? "failed"));
      else p.resolve(f as Reply);
    };
    dc.onclose = () => {
      for (const p of this.pending.values()) p.reject(new ControlError("unavailable", "control channel closed"));
      this.pending.clear();
    };
  }

  get open() {
    return this.dc.readyState === "open";
  }

  request(msg: Request, timeoutMs = 5000): Promise<Reply> {
    if (!this.open) return Promise.reject(new ControlError("unavailable", "not connected"));
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new ControlError("unavailable", `${msg.type} timed out`));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer });
      const frame: ControlFrame = { v: VERSION, id, ...msg };
      this.dc.send(JSON.stringify(frame));
    });
  }
}
