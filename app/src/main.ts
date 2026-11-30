// whitebox viewer (PWA). Protocol: crates/wb-proto (whitebox.v1); types are
// generated into proto/ts by `cargo xtask proto`.
//
// Media follows whitebox-rebirth: the offer has 4 m-lines — live video, live
// audio (sendrecv: talk-back), recorded video, recorded audio — plus the
// "control" data channel. Live and recorded pairs share one connection; the
// camera pauses live for this viewer while it plays a recording.
import type { HubFrame, MotionSpan, NightMode, RecordingSpan } from "../../proto/ts";
import { Control, CONTROL_CHANNEL, ControlError } from "./control";
import { HubClient } from "./hub";

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
const DAY_MS = 24 * 3600 * 1000;

let cameraId = "";
let iceServers: RTCIceServer[] = [];
let pc: RTCPeerConnection | null = null;
let control: Control | null = null;
let session: string | null = null;
let talkSender: RTCRtpSender | null = null;
let micTrack: MediaStreamTrack | null = null;
let liveStream = new MediaStream();
let recStream = new MediaStream();
let playing = false;
let retryTimer: ReturnType<typeof setTimeout> | undefined;
let answerTimer: ReturnType<typeof setTimeout> | undefined;
let statsTimer: ReturnType<typeof setInterval> | undefined;

const hub = new HubClient(onHubFrame, (s) => {
  if (s !== "open") setStatus(s === "connecting" ? "connecting…" : "reconnecting…");
  if (s === "closed") stopStream();
});

// ── basics ──────────────────────────────────────────────────────────────
async function api<T>(path: string, opts: RequestInit = {}): Promise<T> {
  const res = await fetch(`/api/${path}`, { ...opts, headers: { "Content-Type": "application/json" }, credentials: "same-origin" });
  const body = await res.json().catch(() => ({}));
  if (!res.ok) throw Object.assign(new Error(body.error || res.statusText), { status: res.status });
  return body as T;
}
const show = (w: "login" | "viewer") => {
  $("login").hidden = w !== "login";
  $("viewer").hidden = w !== "viewer";
};
const overlay = (t = "") => ($("overlay").textContent = t);
const setStatus = (t: string, live = false) => {
  $("status").textContent = t;
  $("status").classList.toggle("live", live);
};
const note = (t: string) => ($("ack").textContent = t);
const fmtTime = (ms: number) => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" });

async function boot() {
  try {
    const me = await api<{ cameras: string[] }>("me");
    cameraId = me.cameras[0];
    iceServers = (await api<{ iceServers: RTCIceServer[] }>("ice")).iceServers;
    show("viewer");
    hub.connect();
  } catch {
    show("login");
  }
}

$("login-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  $("login-error").textContent = "";
  try {
    await api("login", { method: "POST", body: JSON.stringify({ password: $<HTMLInputElement>("password").value }) });
    boot();
  } catch (err) {
    $("login-error").textContent = (err as Error).message;
  }
});
$("logout").addEventListener("click", async () => {
  stopStream();
  hub.close();
  await api("logout", { method: "POST" }).catch(() => {});
  show("login");
});
$("reconnect").addEventListener("click", () => startStream());
$("unmute").addEventListener("click", () => {
  const v = $<HTMLVideoElement>("video");
  v.muted = !v.muted;
  $("unmute").textContent = v.muted ? "Unmute" : "Mute";
});

// ── hub ─────────────────────────────────────────────────────────────────
function onHubFrame(f: HubFrame) {
  switch (f.type) {
    case "cameras": {
      const cam = f.cameras.find((c) => c.id === cameraId);
      if (!cam?.online) {
        stopStream();
        setStatus("offline");
        overlay("Camera is offline");
      } else if (!pc || ["failed", "closed"].includes(pc.connectionState)) startStream();
      break;
    }
    case "answer":
      if (pc && f.session === session && pc.signalingState === "have-local-offer") {
        pc.setRemoteDescription({ type: "answer", sdp: f.sdp }).catch((e) => {
          overlay(`Bad answer: ${e.message}`);
          retry(5000);
        });
      }
      break;
    case "error":
      if (!f.session || f.session === session) {
        overlay(`Camera: ${f.message}`);
        retry(5000);
      }
      break;
    case "event":
      if (f.event.kind === "motion_started") setMotion(true);
      if (f.event.kind === "motion_ended") {
        setMotion(false);
        loadRecordings();
      }
      break;
  }
}

// ── WebRTC ──────────────────────────────────────────────────────────────
function stopStream() {
  clearInterval(statsTimer);
  clearTimeout(answerTimer);
  if (session) hub.send({ type: "hangup", session }, cameraId);
  stopTalk();
  pc?.close();
  pc = null;
  control = null;
  session = null;
  setPlaying(false);
}
function retry(ms: number) {
  clearTimeout(retryTimer);
  retryTimer = setTimeout(startStream, ms);
}

async function startStream() {
  stopStream();
  setStatus("connecting…");
  overlay("Connecting…");
  const id = `s-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
  session = id;
  const conn = new RTCPeerConnection({ iceServers, bundlePolicy: "max-bundle" });
  pc = conn;
  // Order matters: live pair first, recorded pair second.
  const liveV = conn.addTransceiver("video", { direction: "recvonly" });
  const liveA = conn.addTransceiver("audio", { direction: "sendrecv" }); // talk-back
  const recV = conn.addTransceiver("video", { direction: "recvonly" });
  const recA = conn.addTransceiver("audio", { direction: "recvonly" });
  talkSender = liveA.sender;
  liveStream = new MediaStream();
  recStream = new MediaStream();
  conn.ontrack = (ev) => {
    if (ev.transceiver === liveV || ev.transceiver === liveA) liveStream.addTrack(ev.track);
    if (ev.transceiver === recV || ev.transceiver === recA) recStream.addTrack(ev.track);
  };
  $<HTMLVideoElement>("video").srcObject = liveStream;

  const dc = conn.createDataChannel(CONTROL_CHANNEL);
  control = new Control(dc, onNotify);
  dc.onopen = async () => {
    await refreshState();
    loadRecordings();
  };

  conn.onconnectionstatechange = () => {
    if (pc !== conn) return;
    const s = conn.connectionState;
    if (s === "connected") {
      setStatus("live", true);
      overlay();
    } else if (s === "failed" || s === "disconnected") {
      setStatus(s);
      overlay("Connection lost. Retrying…");
      retry(2000);
    }
  };

  await conn.setLocalDescription(await conn.createOffer());
  await gatheringComplete(conn, 3000);
  if (pc !== conn) return;
  hub.send({ type: "offer", session: id, sdp: conn.localDescription!.sdp }, cameraId);
  statsTimer = setInterval(updateStats, 1000);
  answerTimer = setTimeout(() => {
    if (pc === conn && !conn.remoteDescription) {
      overlay("No answer from camera. Retrying…");
      startStream();
    }
  }, 10000);
}

function gatheringComplete(conn: RTCPeerConnection, timeoutMs: number) {
  if (conn.iceGatheringState === "complete") return Promise.resolve();
  return new Promise<void>((resolve) => {
    const t = setTimeout(resolve, timeoutMs);
    conn.addEventListener("icegatheringstatechange", () => {
      if (conn.iceGatheringState === "complete") {
        clearTimeout(t);
        resolve();
      }
    });
  });
}

// ── control: notifications + requests ───────────────────────────────────
function onNotify(m: Parameters<ConstructorParameters<typeof Control>[1]>[0]) {
  switch (m.type) {
    case "motion":
      setMotion(m.active);
      break;
    case "playback":
      $("pb-pos").textContent = `${fmtTime(m.position_ms)}${m.paused ? " (paused)" : ""} · ${m.speed}×`;
      movePlayhead(m.position_ms);
      break;
    case "playback_ended":
      note("end of recording");
      setPlaying(false);
      break;
  }
}

async function call(req: Parameters<Control["request"]>[0]) {
  if (!control) {
    note("not connected");
    return null;
  }
  try {
    const r = await control.request(req);
    note(r.type === "ack" ? "✓" : "");
    return r;
  } catch (e) {
    note(`✗ ${e instanceof ControlError ? `${e.code}: ` : ""}${(e as Error).message}`);
    return null;
  }
}

async function refreshState() {
  const r = await call({ type: "get_state" });
  if (r?.type !== "state") return;
  setNight(r.state.night ?? null);
  $("talk").hidden = !r.state.talkback;
  $("refresh").hidden = !r.state.recording;
}

function setNight(mode: NightMode | null) {
  document.querySelectorAll<HTMLButtonElement>("[data-night]").forEach((b) => b.classList.toggle("on", b.dataset.night === mode));
}
function setMotion(active: boolean) {
  $("motion").hidden = !active;
}

document.querySelectorAll<HTMLButtonElement>("[data-ptz]").forEach((b) =>
  b.addEventListener("click", () => {
    const [pan, tilt] = b.dataset.ptz!.split(",").map(Number);
    call({ type: "ptz", pan, tilt });
  }),
);
document.querySelector("[data-ptz-stop]")!.addEventListener("click", () => call({ type: "ptz_stop" }));
document.querySelectorAll<HTMLButtonElement>("[data-night]").forEach((b) =>
  b.addEventListener("click", async () => {
    const mode = b.dataset.night as NightMode;
    if (await call({ type: "night", mode })) setNight(mode);
  }),
);

// ── talk-back (push to talk) ─────────────────────────────────────────────
async function startTalk() {
  if (!talkSender || micTrack) return;
  try {
    const stream = await navigator.mediaDevices.getUserMedia({ audio: { echoCancellation: true, noiseSuppression: true } });
    micTrack = stream.getAudioTracks()[0];
    await talkSender.replaceTrack(micTrack);
    $("talk").classList.add("active");
  } catch (e) {
    note(`mic: ${(e as Error).message}`);
  }
}
function stopTalk() {
  talkSender?.replaceTrack(null).catch(() => {});
  micTrack?.stop();
  micTrack = null;
  $("talk").classList.remove("active");
}
const talk = $("talk");
talk.addEventListener("pointerdown", startTalk);
for (const ev of ["pointerup", "pointerleave", "pointercancel"]) talk.addEventListener(ev, stopTalk);

// ── recordings + playback ────────────────────────────────────────────────
let lastWindow: { from: number; to: number } = { from: Date.now() - DAY_MS, to: Date.now() };

async function loadRecordings() {
  const to = Date.now();
  const from = to - DAY_MS;
  const r = await call({ type: "list_recordings", from_ms: from, to_ms: to });
  if (r?.type !== "recordings") return;
  // Zoom to the recorded data (at least 10 minutes, at most 24 hours).
  const earliest = r.spans.length ? Math.min(...r.spans.map((s) => s.start_ms)) : from;
  const span = Math.min(DAY_MS, Math.max(10 * 60 * 1000, (r.now_ms - earliest) * 1.05));
  lastWindow = { from: r.now_ms - span, to: r.now_ms };
  $("window").textContent = span >= DAY_MS ? "Last 24 hours" : `Last ${Math.round(span / 60000)} min`;
  drawTimeline(r.spans, r.motion);
  note(`${r.spans.length} recorded span(s), ${r.motion.length} motion event(s)`);
}

function xOf(ms: number) {
  return ((ms - lastWindow.from) / (lastWindow.to - lastWindow.from)) * 100;
}

function drawTimeline(spans: RecordingSpan[], motion: MotionSpan[]) {
  const tl = $("timeline");
  tl.querySelectorAll(".span,.mark").forEach((e) => e.remove());
  for (const s of spans) {
    const el = document.createElement("div");
    el.className = "span";
    el.style.left = `${Math.max(0, xOf(s.start_ms))}%`;
    el.style.width = `${Math.max(0.2, xOf(s.end_ms) - Math.max(0, xOf(s.start_ms)))}%`;
    el.title = `${fmtTime(s.start_ms)} – ${fmtTime(s.end_ms)}`;
    tl.appendChild(el);
  }
  for (const m of motion) {
    const el = document.createElement("div");
    el.className = "mark";
    el.style.left = `${xOf(m.start_ms)}%`;
    el.title = `motion ${fmtTime(m.start_ms)} (peak ${m.peak_permille}‰)`;
    el.dataset.start = String(m.start_ms);
    tl.appendChild(el);
  }
}

function movePlayhead(ms: number) {
  const ph = $("playhead");
  ph.hidden = false;
  ph.style.left = `${xOf(ms)}%`;
}

$("timeline").addEventListener("mousemove", (e) => {
  const tl = $("timeline").getBoundingClientRect();
  const ms = lastWindow.from + ((e.clientX - tl.left) / tl.width) * (lastWindow.to - lastWindow.from);
  $("cursor").textContent = fmtTime(ms);
});
$("timeline").addEventListener("click", async (e) => {
  const target = e.target as HTMLElement;
  const tl = $("timeline").getBoundingClientRect();
  // Motion marks start a few seconds early; clicks elsewhere start where clicked.
  const ms = target.dataset.start
    ? Number(target.dataset.start) - 3000
    : lastWindow.from + ((e.clientX - tl.left) / tl.width) * (lastWindow.to - lastWindow.from);
  const r = await call({ type: "play", start_ms: Math.round(ms), speed: 1 });
  if (r) setPlaying(true);
});
$("refresh").addEventListener("click", loadRecordings);
$("pb-toggle").addEventListener("click", async () => {
  const pause = $("pb-toggle").textContent === "Pause";
  if (await call({ type: pause ? "pause" : "resume" })) $("pb-toggle").textContent = pause ? "Resume" : "Pause";
});
document.querySelectorAll<HTMLButtonElement>("[data-speed]").forEach((b) =>
  b.addEventListener("click", async () => {
    if (await call({ type: "set_speed", speed: Number(b.dataset.speed) })) {
      document.querySelectorAll("[data-speed]").forEach((x) => x.classList.toggle("on", x === b));
    }
  }),
);
$("pb-live").addEventListener("click", async () => {
  await call({ type: "live" });
  setPlaying(false);
});

function setPlaying(on: boolean) {
  playing = on;
  $("playback-bar").hidden = !on;
  $("playhead").hidden = !on;
  $("mode").textContent = on ? "playback" : "live";
  $("mode").classList.toggle("live", on);
  $("pb-toggle").textContent = "Pause";
  $<HTMLVideoElement>("video").srcObject = on ? recStream : liveStream;
}

// ── stats ───────────────────────────────────────────────────────────────
let lastBytes = 0;
let lastTs = 0;
async function updateStats() {
  if (!pc) return;
  const want = playing ? 2 : 0; // transceiver index of the video being shown
  const mid = pc.getTransceivers()[want]?.mid;
  (await pc.getStats()).forEach((s) => {
    if (s.type === "inbound-rtp" && s.kind === "video" && s.mid === mid && s.bytesReceived > 0) {
      const kbps = lastTs ? Math.round(((s.bytesReceived - lastBytes) * 8) / (s.timestamp - lastTs)) : 0;
      lastBytes = s.bytesReceived;
      lastTs = s.timestamp;
      $("stats").textContent = `${s.frameWidth ?? "?"}×${s.frameHeight ?? "?"} · ${Math.round(s.framesPerSecond ?? 0)} fps · ${kbps} kbps`;
    }
  });
}

if ("serviceWorker" in navigator) navigator.serviceWorker.register("/sw.js");
boot();
