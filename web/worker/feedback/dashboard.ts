// Built-in single-page web dashboard served at GET /feedback.

export const FEEDBACK_DASH_HTML = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>Whitebox Feedback & Diagnostics</title>
<style>
  :root {
    --bg: #0c0f14; --panel: #141922; --panel2: #1b2230; --border: #263042;
    --text: #e6ecf5; --muted: #8a97ad; --accent: #4c9aff; --green: #2ecc71;
    --orange: #f39c12; --red: #e74c3c; --purple: #9b59b6;
  }
  * { box-sizing: border-box; }
  body { margin: 0; font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; background: var(--bg); color: var(--text); height: 100vh; display: flex; flex-direction: column; }
  header { display: flex; align-items: center; justify-content: space-between; padding: 12px 18px; border-bottom: 1px solid var(--border); background: var(--panel); gap: 12px; }
  header h1 { margin: 0; font-size: 16px; font-weight: 650; display: flex; align-items: center; gap: 8px; }
  .pill { font-size: 11px; padding: 2px 8px; border-radius: 999px; font-weight: 600; text-transform: uppercase; letter-spacing: .04em; }
  .pill.open { background: rgba(243,156,18,.18); color: var(--orange); }
  .pill.resolved { background: rgba(46,204,113,.16); color: var(--green); }
  .pill.bug { background: rgba(231,76,60,.18); color: #ff7b72; }
  .pill.playback { background: rgba(155,89,182,.2); color: #d2a8ff; }
  .pill.connectivity { background: rgba(76,154,255,.18); color: #79c0ff; }
  .pill.feature { background: rgba(46,204,113,.16); color: #7ee787; }
  .pill.other { background: rgba(138,151,173,.18); color: var(--muted); }
  button, input, select { font: inherit; color: var(--text); background: var(--panel2); border: 1px solid var(--border); border-radius: 7px; padding: 7px 11px; }
  button { cursor: pointer; font-weight: 550; }
  button:hover { border-color: var(--accent); }
  button.primary { background: var(--accent); border-color: var(--accent); color: #06101e; font-weight: 650; }
  button.danger { color: #ff7b72; border-color: rgba(231,76,60,.4); }
  #login { margin: auto; width: min(380px, 92vw); background: var(--panel); border: 1px solid var(--border); border-radius: 12px; padding: 24px; display: none; flex-direction: column; gap: 14px; }
  #login h2 { margin: 0; font-size: 18px; }
  #login p { margin: 0; font-size: 13px; color: var(--muted); }
  #app { flex: 1; display: none; min-height: 0; }
  .sidebar { width: 360px; max-width: 42vw; border-right: 1px solid var(--border); display: flex; flex-direction: column; min-height: 0; background: var(--panel); }
  .filters { padding: 10px; border-bottom: 1px solid var(--border); display: flex; gap: 8px; flex-wrap: wrap; }
  .filters input { flex: 1; min-width: 120px; }
  .list { flex: 1; overflow-y: auto; }
  .item { padding: 12px 14px; border-bottom: 1px solid var(--border); cursor: pointer; display: flex; flex-direction: column; gap: 6px; }
  .item:hover { background: rgba(76,154,255,.06); }
  .item.active { background: rgba(76,154,255,.14); border-left: 3px solid var(--accent); padding-left: 11px; }
  .item-top { display: flex; justify-content: space-between; align-items: center; gap: 6px; }
  .item-msg { font-size: 13px; line-height: 1.35; display: -webkit-box; -webkit-line-clamp: 2; -webkit-box-orient: vertical; overflow: hidden; }
  .item-meta { font-size: 11px; color: var(--muted); display: flex; gap: 8px; flex-wrap: wrap; }
  .detail { flex: 1; overflow-y: auto; padding: 20px 24px; display: flex; flex-direction: column; gap: 16px; min-width: 0; }
  .empty { margin: auto; color: var(--muted); text-align: center; }
  .card { background: var(--panel); border: 1px solid var(--border); border-radius: 10px; padding: 14px 16px; }
  .card h3 { margin: 0 0 10px 0; font-size: 13px; text-transform: uppercase; letter-spacing: .05em; color: var(--muted); }
  .meta-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(170px, 1fr)); gap: 10px; }
  .kv { background: var(--panel2); border-radius: 7px; padding: 8px 10px; }
  .kv .k { font-size: 11px; color: var(--muted); }
  .kv .v { font-size: 13px; font-weight: 600; margin-top: 2px; word-break: break-word; }
  .msg-box { white-space: pre-wrap; line-height: 1.5; font-size: 14px; }
  .actions { display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }
  .log-controls { display: flex; gap: 8px; margin-bottom: 10px; flex-wrap: wrap; }
  .logs { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 11.5px; line-height: 1.45; max-height: 460px; overflow-y: auto; background: #090c10; border: 1px solid var(--border); border-radius: 8px; padding: 8px; }
  .log-row { display: flex; gap: 8px; padding: 2px 4px; border-bottom: 1px solid rgba(255,255,255,.03); }
  .log-ts { color: #6e7681; white-space: nowrap; }
  .log-cat { color: #79c0ff; min-width: 72px; white-space: nowrap; }
  .log-lvl-E { color: #ff7b72; font-weight: 700; }
  .log-lvl-W { color: #f2cc60; font-weight: 700; }
  .log-lvl-I { color: #7ee787; }
  .log-lvl-D { color: #8b949e; }
  .log-msg { white-space: pre-wrap; word-break: break-word; flex: 1; }
  pre.json { margin: 0; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 11.5px; background: #090c10; border: 1px solid var(--border); border-radius: 8px; padding: 10px; overflow-x: auto; max-height: 360px; }
  .toast { position: fixed; bottom: 18px; right: 18px; background: var(--accent); color: #06101e; font-weight: 650; padding: 9px 14px; border-radius: 8px; display: none; }
</style>
</head>
<body>
<header>
  <h1>Whitebox Feedback &amp; Diagnostics</h1>
  <div class="actions" id="hdr-actions" style="display:none">
    <button onclick="loadList()">Refresh</button>
    <button onclick="logout()">Sign out</button>
  </div>
</header>

<div id="login">
  <h2>Dashboard Sign In</h2>
  <p>Enter your Whitebox dashboard token to view feedback &amp; debug reports stored in D1.</p>
  <input id="token-input" type="password" placeholder="DASH_TOKEN" autocomplete="current-password" />
  <div id="login-err" style="color:#ff7b72;font-size:12px;display:none"></div>
  <button class="primary" onclick="doLogin()">Sign In</button>
</div>

<div id="app">
  <div class="sidebar">
    <div class="filters">
      <input id="search" placeholder="Search reports..." oninput="debouncedLoad()" />
      <select id="status-filter" onchange="loadList()">
        <option value="all">All</option>
        <option value="open" selected>Open</option>
        <option value="resolved">Resolved</option>
      </select>
    </div>
    <div class="list" id="list"></div>
  </div>
  <div class="detail" id="detail">
    <div class="empty">Select a feedback report to inspect diagnostics and WebRTC/app logs.</div>
  </div>
</div>

<div class="toast" id="toast"></div>

<script>
let reports = [];
let selectedId = null;
let currentDetail = null;
let searchTimer = null;

function esc(s) {
  return String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;","'":"&#39;" }[c]));
}
function fmtTime(ms) {
  if (!ms) return "—";
  const d = new Date(ms);
  return d.toLocaleString();
}
function relTime(ms) {
  const s = Math.max(0, Math.floor((Date.now() - ms) / 1000));
  if (s < 60) return s + "s ago";
  if (s < 3600) return Math.floor(s / 60) + "m ago";
  if (s < 86400) return Math.floor(s / 3600) + "h ago";
  return Math.floor(s / 86400) + "d ago";
}
function toast(msg) {
  const el = document.getElementById("toast");
  el.textContent = msg;
  el.style.display = "block";
  setTimeout(() => { el.style.display = "none"; }, 2200);
}
function debouncedLoad() {
  clearTimeout(searchTimer);
  searchTimer = setTimeout(loadList, 250);
}

async function doLogin() {
  const token = document.getElementById("token-input").value.trim();
  const err = document.getElementById("login-err");
  err.style.display = "none";
  const res = await fetch("/api/feedback/login", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ token }),
  });
  if (!res.ok) {
    err.textContent = "Invalid token";
    err.style.display = "block";
    return;
  }
  showApp();
}
document.getElementById("token-input").addEventListener("keydown", (e) => { if (e.key === "Enter") doLogin(); });

async function logout() {
  await fetch("/api/feedback/logout", { method: "POST" });
  location.reload();
}

function showLogin() {
  document.getElementById("login").style.display = "flex";
  document.getElementById("app").style.display = "none";
  document.getElementById("hdr-actions").style.display = "none";
}
function showApp() {
  document.getElementById("login").style.display = "none";
  document.getElementById("app").style.display = "flex";
  document.getElementById("hdr-actions").style.display = "flex";
  loadList();
}

async function loadList() {
  const status = document.getElementById("status-filter").value;
  const q = document.getElementById("search").value;
  const res = await fetch("/api/feedback/reports?status=" + encodeURIComponent(status) + "&q=" + encodeURIComponent(q));
  if (res.status === 401) { showLogin(); return; }
  const data = await res.json();
  reports = data.reports || [];
  renderList();
  if (selectedId && reports.some((r) => r.id === selectedId)) {
    loadDetail(selectedId);
  } else if (reports.length > 0 && !selectedId) {
    loadDetail(reports[0].id);
  } else if (reports.length === 0) {
    selectedId = null;
    document.getElementById("detail").innerHTML = '<div class="empty">No matching feedback reports.</div>';
  }
}

function renderList() {
  const el = document.getElementById("list");
  if (!reports.length) {
    el.innerHTML = '<div style="padding:20px;color:var(--muted);text-align:center">No reports</div>';
    return;
  }
  el.innerHTML = reports.map((r) => \`
    <div class="item \${r.id === selectedId ? "active" : ""}" onclick="loadDetail('\${esc(r.id)}')">
      <div class="item-top">
        <div style="display:flex;gap:6px;align-items:center">
          <span class="pill \${esc(r.category)}">\${esc(r.category)}</span>
          <span class="pill \${esc(r.status)}">\${esc(r.status)}</span>
        </div>
        <span style="font-size:11px;color:var(--muted)">\${relTime(r.created_ms)}</span>
      </div>
      <div class="item-msg">\${esc(r.message)}</div>
      <div class="item-meta">
        \${r.camera_name ? "<span>📷 " + esc(r.camera_name) + "</span>" : ""}
        \${r.device_model ? "<span>" + esc(r.device_model) + "</span>" : ""}
        \${r.ios_version ? "<span>iOS " + esc(r.ios_version) + "</span>" : ""}
      </div>
    </div>\`).join("");
}

async function loadDetail(id) {
  selectedId = id;
  renderList();
  const res = await fetch("/api/feedback/reports/" + encodeURIComponent(id));
  if (!res.ok) return;
  currentDetail = await res.json();
  renderDetail();
}

function renderDetail() {
  const r = currentDetail;
  if (!r) return;
  let diag = {};
  try { diag = JSON.parse(r.diagnostics_json || "{}"); } catch {}
  const logs = Array.isArray(diag.logs) ? diag.logs : [];
  const cameras = Array.isArray(diag.cameras) ? diag.cameras : [];
  const nextStatus = r.status === "open" ? "resolved" : "open";
  const el = document.getElementById("detail");
  el.innerHTML = \`
    <div style="display:flex;justify-content:space-between;align-items:flex-start;gap:12px;flex-wrap:wrap">
      <div>
        <div style="display:flex;gap:8px;align-items:center;margin-bottom:6px">
          <span class="pill \${esc(r.category)}">\${esc(r.category)}</span>
          <span class="pill \${esc(r.status)}">\${esc(r.status)}</span>
          <span style="font-size:12px;color:var(--muted)">\${esc(r.id)} · \${esc(fmtTime(r.created_ms))}</span>
        </div>
      </div>
      <div class="actions">
        <button class="primary" onclick="copyReport()">Copy Full JSON</button>
        <button onclick="toggleStatus('\${esc(r.id)}','\${nextStatus}')">\${r.status === "open" ? "Mark Resolved" : "Reopen"}</button>
        <button class="danger" onclick="removeReport('\${esc(r.id)}')">Delete</button>
      </div>
    </div>

    <div class="card">
      <h3>Feedback</h3>
      <div class="msg-box">\${esc(r.message)}</div>
    </div>

    <div class="card">
      <h3>Device &amp; Environment</h3>
      <div class="meta-grid">
        <div class="kv"><div class="k">Camera</div><div class="v">\${esc(r.camera_name || r.camera_id || "—")}</div></div>
        <div class="kv"><div class="k">App Version</div><div class="v">\${esc(r.app_version || "—")}</div></div>
        <div class="kv"><div class="k">Device</div><div class="v">\${esc(r.device_model || "—")}</div></div>
        <div class="kv"><div class="k">iOS</div><div class="v">\${esc(r.ios_version || "—")}</div></div>
        <div class="kv"><div class="k">Network</div><div class="v">\${esc(r.network_type || "—")}</div></div>
        <div class="kv"><div class="k">Device ID</div><div class="v">\${esc(r.device_id || "—")}</div></div>
      </div>
    </div>

    \${cameras.length ? \`
    <div class="card">
      <h3>Camera &amp; WebRTC Snapshots (\${cameras.length})</h3>
      <pre class="json">\${esc(JSON.stringify(cameras, null, 2))}</pre>
    </div>\` : ""}

    <div class="card">
      <h3>Debug Logs (\${logs.length} entries)</h3>
      <div class="log-controls">
        <input id="log-q" placeholder="Filter logs..." oninput="renderLogs()" style="flex:1;min-width:160px" />
        <select id="log-cat" onchange="renderLogs()">
          <option value="">All subsystems</option>
          \${[...new Set(logs.map((l) => l.c).filter(Boolean))].sort().map((c) => \`<option value="\${esc(c)}">\${esc(c)}</option>\`).join("")}
        </select>
        <select id="log-lvl" onchange="renderLogs()">
          <option value="">All levels</option>
          <option value="E">Errors only</option>
          <option value="W">Warn + Error</option>
        </select>
      </div>
      <div class="logs" id="logs-box"></div>
    </div>
  \`;
  window._currentLogs = logs;
  renderLogs();
}

function renderLogs() {
  const logs = window._currentLogs || [];
  const q = (document.getElementById("log-q")?.value || "").toLowerCase();
  const cat = document.getElementById("log-cat")?.value || "";
  const lvl = document.getElementById("log-lvl")?.value || "";
  const filtered = logs.filter((l) => {
    if (cat && l.c !== cat) return false;
    if (lvl === "E" && l.l !== "E") return false;
    if (lvl === "W" && l.l !== "E" && l.l !== "W") return false;
    if (q && !(String(l.m || "").toLowerCase().includes(q) || String(l.c || "").toLowerCase().includes(q))) return false;
    return true;
  });
  const box = document.getElementById("logs-box");
  if (!box) return;
  if (!filtered.length) {
    box.innerHTML = '<div style="color:var(--muted);padding:8px">No matching log lines.</div>';
    return;
  }
  box.innerHTML = filtered.map((l) => {
    const t = l.t ? new Date(l.t).toISOString().slice(11, 23) : "";
    return \`<div class="log-row"><span class="log-ts">\${esc(t)}</span><span class="log-lvl-\${esc(l.l || "I")}">\${esc(l.l || "I")}</span><span class="log-cat">\${esc(l.c || "")}</span><span class="log-msg">\${esc(l.m || "")}</span></div>\`;
  }).join("");
}

async function copyReport() {
  if (!currentDetail) return;
  let diag = {};
  try { diag = JSON.parse(currentDetail.diagnostics_json || "{}"); } catch {}
  const payload = { ...currentDetail, diagnostics: diag };
  delete payload.diagnostics_json;
  await navigator.clipboard.writeText(JSON.stringify(payload, null, 2));
  toast("Copied report JSON!");
}

async function toggleStatus(id, status) {
  await fetch("/api/feedback/reports/" + encodeURIComponent(id), {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ status }),
  });
  toast("Updated to " + status);
  loadList();
}

async function removeReport(id) {
  if (!confirm("Delete this feedback report permanently?")) return;
  await fetch("/api/feedback/reports/" + encodeURIComponent(id), { method: "DELETE" });
  selectedId = null;
  toast("Deleted");
  loadList();
}

// Probe auth on load.
(async () => {
  const res = await fetch("/api/feedback/reports?limit=1");
  if (res.status === 401) showLogin();
  else showApp();
})();
</script>
</body>
</html>`;
