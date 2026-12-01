// One viewer's connection to one camera: hub signaling, the WebRTC peer
// connection, and the "control" data channel. Framework-free; React reads it
// through `useSessionState` (useSyncExternalStore) and calls its actions.
//
// Media follows whitebox-rebirth: the offer has 4 m-lines — live video, live
// audio (sendrecv: talk-back), recorded video, recorded audio — plus the
// "control" data channel. Live and recorded pairs share one connection; the
// camera pauses live for this viewer while it plays a recording.
import type { CameraState, HubFrame, MotionSpan, NightMode, RecordingSpan } from "@proto";
import type { IceServer } from "@shared/api";
import { Control, CONTROL_CHANNEL, type Reply, type Request } from "./control";
import { HubClient } from "./hub-client";

export type StreamStatus = "connecting" | "live" | "offline" | "reconnecting" | "error";
export type ViewMode = "live" | "playback";

export interface StreamStats {
  width: number | null;
  height: number | null;
  fps: number;
  kbps: number;
}

export interface Recordings {
  spans: RecordingSpan[];
  motion: MotionSpan[];
  /** Camera clock when the list was taken. */
  nowMs: number;
}

export interface PlaybackState {
  positionMs: number;
  speed: number;
  paused: boolean;
}

/** Connected streams on the camera right now, including this one. */
export interface ViewerCounts {
  live: number;
  playback: number;
}

export interface SessionState {
  status: StreamStatus;
  /** Human-readable detail for the current status (shown over the video). */
  message: string | null;
  mode: ViewMode;
  /** The stream to show: live or recorded, per `mode`. */
  stream: MediaStream | null;
  camera: CameraState | null;
  motion: boolean;
  recordings: Recordings | null;
  playback: PlaybackState | null;
  talking: boolean;
  stats: StreamStats | null;
  /** Null until the camera has reported them (or while not connected). */
  viewers: ViewerCounts | null;
}

export interface SessionOptions {
  cameraId: string;
  iceServers: IceServer[];
  /** A command failed or something needs the user's attention. */
  onNotice?: (kind: "error" | "info", message: string) => void;
}

const INITIAL: SessionState = {
  status: "connecting",
  message: "Connecting…",
  mode: "live",
  stream: null,
  camera: null,
  motion: false,
  recordings: null,
  playback: null,
  talking: false,
  stats: null,
  viewers: null,
};

const DAY_MS = 24 * 3600 * 1000;

export class CameraSession {
  private state: SessionState = INITIAL;
  private listeners = new Set<() => void>();
  private opts: SessionOptions;
  private hub: HubClient;

  private pc: RTCPeerConnection | null = null;
  private control: Control | null = null;
  private session: string | null = null;
  private talkSender: RTCRtpSender | null = null;
  private micTrack: MediaStreamTrack | null = null;
  private liveStream = new MediaStream();
  private recStream = new MediaStream();
  private retryTimer: ReturnType<typeof setTimeout> | undefined;
  private answerTimer: ReturnType<typeof setTimeout> | undefined;
  private statsTimer: ReturnType<typeof setInterval> | undefined;
  private lastBytes = 0;
  private lastTs = 0;

  constructor(opts: SessionOptions) {
    this.opts = opts;
    this.hub = new HubClient(
      (f) => this.onHubFrame(f),
      (s) => {
        if (s === "closed") {
          this.stopStream();
          this.set({ status: "reconnecting", message: "Lost the server connection. Reconnecting…" });
        } else if (s === "connecting" && this.state.status !== "live") {
          this.set({ status: "connecting", message: "Connecting to server…" });
        }
      },
    );
  }

  // ── store ───────────────────────────────────────────────────────────────
  subscribe = (fn: () => void) => {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  };
  getState = () => this.state;
  private set(patch: Partial<SessionState>) {
    this.state = { ...this.state, ...patch };
    for (const fn of this.listeners) fn();
  }

  // ── lifecycle ───────────────────────────────────────────────────────────
  start() {
    this.hub.connect();
  }

  dispose() {
    this.stopStream();
    this.hub.close();
  }

  reconnect() {
    void this.startStream();
  }

  // ── commands (all resolve to whether they succeeded) ────────────────────
  ptz(pan: number, tilt: number) {
    return this.call({ type: "ptz", pan, tilt }).then(Boolean);
  }
  ptzStop() {
    return this.call({ type: "ptz_stop" }).then(Boolean);
  }
  async setNight(mode: NightMode) {
    const ok = Boolean(await this.call({ type: "night", mode }));
    if (ok && this.state.camera) this.set({ camera: { ...this.state.camera, night: mode } });
    return ok;
  }

  async refreshRecordings() {
    const to = Date.now();
    const r = await this.call({ type: "list_recordings", from_ms: to - DAY_MS, to_ms: to });
    if (r?.type !== "recordings") return false;
    this.set({ recordings: { spans: r.spans, motion: r.motion, nowMs: r.now_ms } });
    return true;
  }

  async play(startMs: number) {
    const r = await this.call({ type: "play", start_ms: Math.round(startMs), speed: 1 });
    if (r) this.setMode("playback", { positionMs: startMs, speed: 1, paused: false });
    return Boolean(r);
  }
  async pause() {
    const ok = Boolean(await this.call({ type: "pause" }));
    if (ok) this.patchPlayback({ paused: true });
    return ok;
  }
  async resume() {
    const ok = Boolean(await this.call({ type: "resume" }));
    if (ok) this.patchPlayback({ paused: false });
    return ok;
  }
  async setSpeed(speed: number) {
    const ok = Boolean(await this.call({ type: "set_speed", speed }));
    if (ok) this.patchPlayback({ speed });
    return ok;
  }
  async goLive() {
    await this.call({ type: "live" });
    this.setMode("live");
  }

  async startTalk() {
    if (!this.talkSender || this.micTrack) return;
    try {
      const stream = await navigator.mediaDevices.getUserMedia({ audio: { echoCancellation: true, noiseSuppression: true } });
      this.micTrack = stream.getAudioTracks()[0];
      await this.talkSender.replaceTrack(this.micTrack);
      this.set({ talking: true });
    } catch (e) {
      this.opts.onNotice?.("error", `Microphone unavailable: ${(e as Error).message}`);
    }
  }
  stopTalk() {
    this.talkSender?.replaceTrack(null).catch(() => {});
    this.micTrack?.stop();
    this.micTrack = null;
    if (this.state.talking) this.set({ talking: false });
  }

  // ── hub ─────────────────────────────────────────────────────────────────
  private onHubFrame(f: HubFrame) {
    switch (f.type) {
      case "cameras": {
        const cam = f.cameras.find((c) => c.id === this.opts.cameraId);
        if (!cam?.online) {
          this.stopStream();
          this.set({ status: "offline", message: "The camera is offline." });
        } else if (!this.pc || ["failed", "closed"].includes(this.pc.connectionState)) {
          void this.startStream();
        }
        break;
      }
      case "answer":
        if (this.pc && f.session === this.session && this.pc.signalingState === "have-local-offer") {
          this.pc.setRemoteDescription({ type: "answer", sdp: f.sdp }).catch((e) => {
            this.set({ status: "error", message: `Bad answer from camera: ${e.message}` });
            this.retry(5000);
          });
        }
        break;
      case "error":
        if (!f.session || f.session === this.session) {
          this.set({ status: "error", message: f.message });
          this.retry(5000);
        }
        break;
      case "event":
        if (f.event.kind === "motion_started") this.set({ motion: true });
        if (f.event.kind === "motion_ended") {
          this.set({ motion: false });
          void this.refreshRecordings();
        }
        break;
    }
  }

  // ── WebRTC ──────────────────────────────────────────────────────────────
  private stopStream() {
    clearInterval(this.statsTimer);
    clearTimeout(this.answerTimer);
    clearTimeout(this.retryTimer);
    if (this.session) this.hub.send({ type: "hangup", session: this.session }, this.opts.cameraId);
    this.stopTalk();
    this.pc?.close();
    this.pc = null;
    this.control = null;
    this.session = null;
    this.set({ mode: "live", playback: null, stream: null, stats: null, viewers: null });
  }

  private retry(ms: number) {
    clearTimeout(this.retryTimer);
    this.retryTimer = setTimeout(() => void this.startStream(), ms);
  }

  private async startStream() {
    this.stopStream();
    this.set({ status: "connecting", message: "Connecting to camera…" });
    const id = `s-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
    this.session = id;
    // `?relay=1` forces every packet through TURN: a test that the relay path works
    // (it is what a viewer behind a strict NAT or firewall would end up using).
    const relayOnly = new URLSearchParams(location.search).get("relay") === "1";
    const conn = new RTCPeerConnection({
      iceServers: this.opts.iceServers,
      bundlePolicy: "max-bundle",
      iceTransportPolicy: relayOnly ? "relay" : "all",
    });
    this.pc = conn;
    // Order matters: live pair first, recorded pair second.
    const liveV = conn.addTransceiver("video", { direction: "recvonly" });
    const liveA = conn.addTransceiver("audio", { direction: "sendrecv" }); // talk-back
    const recV = conn.addTransceiver("video", { direction: "recvonly" });
    const recA = conn.addTransceiver("audio", { direction: "recvonly" });
    this.talkSender = liveA.sender;
    this.liveStream = new MediaStream();
    this.recStream = new MediaStream();
    conn.ontrack = (ev) => {
      if (ev.transceiver === liveV || ev.transceiver === liveA) this.liveStream.addTrack(ev.track);
      if (ev.transceiver === recV || ev.transceiver === recA) this.recStream.addTrack(ev.track);
    };
    this.set({ stream: this.liveStream });

    const dc = conn.createDataChannel(CONTROL_CHANNEL);
    this.control = new Control(dc, (m) => this.onNotify(m));
    dc.onopen = async () => {
      await this.refreshState();
      await this.refreshRecordings();
    };

    conn.onconnectionstatechange = () => {
      if (this.pc !== conn) return;
      const s = conn.connectionState;
      if (s === "connected") {
        this.set({ status: "live", message: null });
      } else if (s === "failed" || s === "disconnected") {
        this.set({ status: "reconnecting", message: "Connection lost. Retrying…" });
        this.retry(2000);
      }
    };

    await conn.setLocalDescription(await conn.createOffer());
    await candidatesSettled(conn);
    if (this.pc !== conn) return;
    this.hub.send({ type: "offer", session: id, sdp: conn.localDescription!.sdp }, this.opts.cameraId);
    this.lastBytes = 0;
    this.lastTs = 0;
    this.statsTimer = setInterval(() => void this.updateStats(), 1000);
    this.answerTimer = setTimeout(() => {
      if (this.pc === conn && !conn.remoteDescription) {
        this.set({ status: "reconnecting", message: "No answer from the camera. Retrying…" });
        void this.startStream();
      }
    }, 10_000);
  }

  // ── control channel ─────────────────────────────────────────────────────
  private onNotify(m: Reply) {
    switch (m.type) {
      case "motion":
        this.set({ motion: m.active });
        break;
      case "playback":
        this.patchPlayback({ positionMs: m.position_ms, speed: m.speed, paused: m.paused });
        break;
      case "viewers":
        this.set({ viewers: { live: m.live, playback: m.playback } });
        break;
      case "playback_ended":
        this.opts.onNotice?.("info", "Reached the end of the recording.");
        this.setMode("live");
        break;
    }
  }

  private async call(req: Request): Promise<Reply | null> {
    if (!this.control) {
      this.opts.onNotice?.("error", "Not connected to the camera.");
      return null;
    }
    try {
      return await this.control.request(req);
    } catch (e) {
      this.opts.onNotice?.("error", capitalize((e as Error).message));
      return null;
    }
  }

  private async refreshState() {
    const r = await this.call({ type: "get_state" });
    if (r?.type === "state") {
      const { viewers = 0, playback_viewers = 0 } = r.state;
      this.set({ camera: r.state, viewers: { live: viewers - playback_viewers, playback: playback_viewers } });
    }
  }

  private setMode(mode: ViewMode, playback: PlaybackState | null = null) {
    this.lastBytes = 0;
    this.lastTs = 0;
    this.set({
      mode,
      playback: mode === "playback" ? playback : null,
      stream: this.pc ? (mode === "playback" ? this.recStream : this.liveStream) : null,
    });
  }

  private patchPlayback(patch: Partial<PlaybackState>) {
    if (this.state.mode !== "playback") return;
    this.set({ playback: { positionMs: 0, speed: 1, paused: false, ...this.state.playback, ...patch } });
  }

  private async updateStats() {
    const pc = this.pc;
    if (!pc) return;
    const index = this.state.mode === "playback" ? 2 : 0; // transceiver of the video being shown
    const mid = pc.getTransceivers()[index]?.mid;
    (await pc.getStats()).forEach((s) => {
      if (s.type !== "inbound-rtp" || s.kind !== "video" || s.mid !== mid || !(s.bytesReceived > 0)) return;
      const first = !this.lastTs;
      const kbps = first ? 0 : Math.round(((s.bytesReceived - this.lastBytes) * 8) / (s.timestamp - this.lastTs));
      this.lastBytes = s.bytesReceived;
      this.lastTs = s.timestamp;
      if (this.pc === pc && !first) {
        this.set({ stats: { width: s.frameWidth ?? null, height: s.frameHeight ?? null, fps: Math.round(s.framesPerSecond ?? 0), kbps } });
      }
    });
  }
}

const capitalize = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

/**
 * Wait until the offer carries the candidates worth having, then send it
 * (non-trickle). Gathering often never reports "complete" with Cloudflare's
 * STUN/TURN list (measured: every candidate, relays included, by ~130 ms, then
 * nothing for 12 s+), so waiting for "complete" meant always sitting out the
 * timeout: ~3.4 s per connect. Instead: once a server-reflexive or relay
 * candidate is in, send after `settleMs` with no new candidate; never wait
 * longer than `capMs`.
 */
function candidatesSettled(conn: RTCPeerConnection, settleMs = 150, capMs = 1500) {
  if (conn.iceGatheringState === "complete") return Promise.resolve();
  return new Promise<void>((resolve) => {
    let quiet: ReturnType<typeof setTimeout> | undefined;
    let haveRemoteUseful = false;
    const done = () => {
      clearTimeout(cap);
      clearTimeout(quiet);
      conn.removeEventListener("icecandidate", onCandidate);
      conn.removeEventListener("icegatheringstatechange", onState);
      resolve();
    };
    const onCandidate = (e: RTCPeerConnectionIceEvent) => {
      if (!e.candidate) return done(); // end of candidates
      if (e.candidate.type === "srflx" || e.candidate.type === "relay") haveRemoteUseful = true;
      if (haveRemoteUseful) {
        clearTimeout(quiet);
        quiet = setTimeout(done, settleMs);
      }
    };
    const onState = () => {
      if (conn.iceGatheringState === "complete") done();
    };
    const cap = setTimeout(done, capMs);
    // Candidates that arrived before we started listening are already in the SDP.
    if (/ typ (srflx|relay) /.test(conn.localDescription?.sdp ?? "")) {
      haveRemoteUseful = true;
      quiet = setTimeout(done, settleMs);
    }
    conn.addEventListener("icecandidate", onCandidate);
    conn.addEventListener("icegatheringstatechange", onState);
  });
}
