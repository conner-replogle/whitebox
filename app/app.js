// whitebox viewer. Signaling (through the hub DO, envelope {to, from, data_type, data}):
//   → camera  Offer  {session, sdp}   (non-trickle: all candidates included)
//   ← camera  Answer {session, sdp} | Error {session, message}
//   → camera  Hangup {session}
// Media follows whitebox-rebirth: 4 recvonly m-lines (live video+audio, then a
// recorded pair reserved for playback) and a "control" data channel.

const $ = (id) => document.getElementById(id);
let ws = null, pc = null, control = null, session = null, cameraId = null;
let iceServers = [], statsTimer = null, retryTimer = null, answerTimer = null;

async function api(path, opts = {}) {
  const res = await fetch(`/api/${path}`, { ...opts, headers: { "Content-Type": "application/json" }, credentials: "same-origin" });
  const body = await res.json().catch(() => ({}));
  if (!res.ok) throw Object.assign(new Error(body.error || res.statusText), { status: res.status });
  return body;
}
const show = (w) => { $("login").hidden = w !== "login"; $("viewer").hidden = w !== "viewer"; };
const overlay = (t) => { $("overlay").textContent = t || ""; };
const setStatus = (t, live = false) => { $("status").textContent = t; $("status").classList.toggle("live", live); };

async function boot() {
  try {
    const me = await api("me");
    cameraId = me.cameras[0];
    iceServers = (await api("ice")).iceServers;
    show("viewer");
    connectHub();
  } catch { show("login"); }
}

$("login-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  $("login-error").textContent = "";
  try { await api("login", { method: "POST", body: JSON.stringify({ password: $("password").value }) }); boot(); }
  catch (err) { $("login-error").textContent = err.message; }
});
$("logout").addEventListener("click", async () => { closeAll(); await api("logout", { method: "POST" }).catch(() => {}); show("login"); });
$("reconnect").addEventListener("click", () => startStream());
$("unmute").addEventListener("click", () => { const v = $("video"); v.muted = !v.muted; $("unmute").textContent = v.muted ? "Unmute" : "Mute"; });

// ── controls (data channel) ─────────────────────────────────────────────
function sendControl(cmd) {
  if (control?.readyState === "open") control.send(JSON.stringify(cmd));
  else $("ack").textContent = "not connected";
}
document.querySelectorAll("[data-ptz]").forEach((b) => b.addEventListener("click", () => {
  const [pan, tilt] = b.dataset.ptz.split(",").map(Number);
  sendControl({ type: "ptz", pan, tilt });
}));
document.querySelector("[data-ptz-stop]").addEventListener("click", () => sendControl({ type: "ptz_stop" }));
document.querySelectorAll("[data-night]").forEach((b) => b.addEventListener("click", () => sendControl({ type: "night", mode: b.dataset.night })));

// ── hub ─────────────────────────────────────────────────────────────────
function connectHub() {
  if (ws && ws.readyState <= 1) return;
  setStatus("connecting…");
  ws = new WebSocket(`${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/api/ws`);
  ws.onmessage = (ev) => {
    const msg = JSON.parse(ev.data);
    if (msg.data_type === "CameraList") onCameraList(msg.data);
    else if (msg.data_type === "Answer") onAnswer(msg.data);
    else if (msg.data_type === "Error" && msg.data?.session === session) { overlay(`Camera: ${msg.data.message}`); retry(5000); }
  };
  ws.onclose = () => { stopStream(); setStatus("reconnecting…"); clearTimeout(retryTimer); retryTimer = setTimeout(connectHub, 2000); };
}
const send = (data_type, data) => { if (ws?.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ to: cameraId, data_type, data })); };

function onCameraList(list) {
  if (!list.includes(cameraId)) { stopStream(); setStatus("offline"); overlay("Camera is offline"); }
  else if (!pc || ["failed", "closed"].includes(pc.connectionState)) startStream();
}

// ── WebRTC ──────────────────────────────────────────────────────────────
function stopStream() {
  clearInterval(statsTimer); clearTimeout(answerTimer);
  if (session) send("Hangup", { session });
  if (pc) pc.close();
  pc = null; control = null; session = null;
}
function closeAll() { clearTimeout(retryTimer); stopStream(); if (ws) { ws.onclose = null; ws.close(); ws = null; } }
function retry(ms) { clearTimeout(retryTimer); retryTimer = setTimeout(startStream, ms); }

async function startStream() {
  stopStream();
  setStatus("connecting…"); overlay("Connecting…");
  const id = `s-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
  session = id;
  const conn = new RTCPeerConnection({ iceServers, bundlePolicy: "max-bundle" });
  pc = conn;
  // Live pair first, recorded (playback) pair second — order matters.
  conn.addTransceiver("video", { direction: "recvonly" });
  conn.addTransceiver("audio", { direction: "recvonly" });
  conn.addTransceiver("video", { direction: "recvonly" });
  conn.addTransceiver("audio", { direction: "recvonly" });
  control = conn.createDataChannel("control");
  control.onmessage = (e) => { try { const m = JSON.parse(e.data); $("ack").textContent = m.type === "ack" ? (m.ok ? "✓ " : "✗ ") + m.message : ""; } catch {} };

  const live = new MediaStream();
  $("video").srcObject = live;
  const [liveV, liveA] = conn.getTransceivers();
  conn.ontrack = (ev) => { if (ev.transceiver === liveV || ev.transceiver === liveA) live.addTrack(ev.track); };
  conn.onconnectionstatechange = () => {
    if (pc !== conn) return;
    const s = conn.connectionState;
    if (s === "connected") { setStatus("live", true); overlay(""); }
    else if (s === "failed" || s === "disconnected") { setStatus(s); overlay("Connection lost. Retrying…"); retry(2000); }
  };

  await conn.setLocalDescription(await conn.createOffer());
  await gatheringComplete(conn, 3000);
  if (pc !== conn) return;
  send("Offer", { session: id, sdp: conn.localDescription.sdp });
  statsTimer = setInterval(updateStats, 1000);
  answerTimer = setTimeout(() => { if (pc === conn && !conn.remoteDescription) { overlay("No answer from camera. Retrying…"); startStream(); } }, 10000);
}

function gatheringComplete(conn, timeoutMs) {
  if (conn.iceGatheringState === "complete") return Promise.resolve();
  return new Promise((resolve) => {
    const t = setTimeout(resolve, timeoutMs);
    conn.addEventListener("icegatheringstatechange", () => { if (conn.iceGatheringState === "complete") { clearTimeout(t); resolve(); } });
  });
}

async function onAnswer({ session: s, sdp }) {
  if (!pc || s !== session || pc.signalingState !== "have-local-offer") return;
  try { await pc.setRemoteDescription({ type: "answer", sdp }); }
  catch (err) { console.error(err); overlay(`Bad answer: ${err.message}`); retry(5000); }
}

let lastBytes = 0, lastTs = 0;
async function updateStats() {
  if (!pc) return;
  (await pc.getStats()).forEach((s) => {
    if (s.type === "inbound-rtp" && s.kind === "video" && s.bytesReceived > 0) {
      const kbps = lastTs ? Math.round(((s.bytesReceived - lastBytes) * 8) / (s.timestamp - lastTs)) : 0;
      lastBytes = s.bytesReceived; lastTs = s.timestamp;
      $("stats").textContent = `${s.frameWidth || "?"}×${s.frameHeight || "?"} · ${Math.round(s.framesPerSecond || 0)} fps · ${kbps} kbps`;
    }
  });
}

if ("serviceWorker" in navigator) navigator.serviceWorker.register("/sw.js");
boot();
