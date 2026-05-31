const SLOT_URL = (() => {
  const m = /\/admin\/p\/([1-4])$/.exec(location.pathname);
  return m ? parseInt(m[1], 10) : 1;
})();
const SLOT = SLOT_URL - 1;
document.getElementById("title").textContent = `Admin · Player ${SLOT_URL}`;
document.title = `Admin P${SLOT_URL} — mupen64plus-input-zmq`;

// STICK_MAX is already declared in SHARED_JS — don't re-declare.
const TICK_HZ = 120;

// Build the controller card on the left exactly like the public
// per-player page, then attach a live state stream.
(function buildPlayerCard() {
  const card = document.getElementById("player-card");
  card.id = `p${SLOT}`;
  card.classList.add("player-card");
  card.innerHTML = `
    <header>
      <h2>PLAYER ${SLOT_URL}</h2>
      <span class="hb" id="hb-card">●</span>
      <span class="header-override">
        <span class="label">override</span>
        <span class="state-pill" id="state-pill">OFF</span>
        <span class="filter-toggle">
          <input type="checkbox" id="override-toggle">
          <span class="filter-toggle-slider"></span>
        </span>
      </span>
    </header>
    ${controllerSVG(SLOT)}
  `;
})();

const held = new Set();   // physical key codes (e.code)
let shift = false;

let overrideOn = false;
let ws = null;
let inputTimer = null;

const overrideToggle = document.getElementById("override-toggle");
const playerCard     = document.getElementById(`p${SLOT}`);
const statePill      = document.getElementById("state-pill");
const connState      = document.getElementById("connstate");

// Single source of truth for the keymap, so the keydown filter and the
// state builder can't drift.
//   physical key code  →  N64 button name (or special "stick"/"shift" handling)
const BTN_MAP = {
  "KeyN":         "a",
  "KeyH":         "b",
  "KeyZ":         "z",
  "Enter":        "start",
  "BracketLeft":  "l",
  "BracketRight": "r",
  "KeyI":         "cup",
  "KeyJ":         "cleft",
  "KeyK":         "cdown",
  "KeyL":         "cright",
};
const STICK_CODES = new Set(["KeyW", "KeyA", "KeyS", "KeyD"]);
const SHIFT_CODES = new Set(["ShiftLeft", "ShiftRight"]);

function isOurCode(code) {
  return BTN_MAP.hasOwnProperty(code) || STICK_CODES.has(code) || SHIFT_CODES.has(code);
}

function computeState() {
  const buttons = [];
  for (const [code, name] of Object.entries(BTN_MAP)) {
    if (held.has(code)) buttons.push(name);
  }
  let sx = 0, sy = 0;
  if (shift) {
    if (held.has("KeyW")) buttons.push("dup");
    if (held.has("KeyA")) buttons.push("dleft");
    if (held.has("KeyS")) buttons.push("ddown");
    if (held.has("KeyD")) buttons.push("dright");
  } else {
    if (held.has("KeyW")) sy = +STICK_MAX;
    if (held.has("KeyS")) sy = -STICK_MAX;
    if (held.has("KeyA")) sx = -STICK_MAX;
    if (held.has("KeyD")) sx = +STICK_MAX;
  }
  return { buttons, stick: [sx, sy] };
}

document.addEventListener("keydown", (e) => {
  if (SHIFT_CODES.has(e.code)) shift = true;
  if (!isOurCode(e.code)) return;
  if (overrideOn) e.preventDefault();
  held.add(e.code);
});

document.addEventListener("keyup", (e) => {
  if (SHIFT_CODES.has(e.code)) shift = false;
  if (!isOurCode(e.code)) return;
  if (overrideOn) e.preventDefault();
  held.delete(e.code);
});

window.addEventListener("blur", () => {
  held.clear(); shift = false;
});

function setOverrideUi(on) {
  playerCard.classList.toggle("on", on);
  statePill.textContent = on ? "ON" : "OFF";
  overrideToggle.checked = on;
}

function startTicker() {
  if (inputTimer) return;
  inputTimer = setInterval(() => {
    if (!overrideOn || !ws || ws.readyState !== WebSocket.OPEN) return;
    const st = computeState();
    ws.send(JSON.stringify({ type: "input", buttons: st.buttons, stick: st.stick }));
  }, Math.round(1000 / TICK_HZ));
}
function stopTicker() {
  if (inputTimer) { clearInterval(inputTimer); inputTimer = null; }
}

function setOverride(on) {
  overrideOn = on;
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify({ type: "override", on }));
  }
  setOverrideUi(on);
  if (on) startTicker(); else stopTicker();
}
overrideToggle.addEventListener("change", (e) => setOverride(e.target.checked));

// Admin control WebSocket: tells the server about override toggles
// and ships our keyboard state at 120 Hz when override is on.
function connectAdmin() {
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  ws = new WebSocket(`${proto}//${location.host}/ws/admin/p/${SLOT_URL}`);
  ws.onopen = () => {
    connState.textContent = "connected";
    connState.classList.add("ok"); connState.classList.remove("error");
  };
  ws.onclose = () => {
    connState.textContent = "disconnected — reconnecting…";
    connState.classList.add("error"); connState.classList.remove("ok");
    if (overrideOn) setOverrideUi(false);
    setTimeout(connectAdmin, 1500);
  };
  ws.onerror = () => { connState.textContent = "ws error"; };
}
connectAdmin();

// --- Admin: glitch pool +/- and per-glitch status/trigger pills ------------
// The proxy is the source of truth; we drive its admin-ctrl endpoint
// via the /admin/set_glitches and /admin/trigger_glitch HTTP routes, and re-read
// the live snapshot to update displayed state. No optimistic UI.

(function mountAdminControls() {
  const glitchVal   = document.getElementById("glitch-val");
  const glitchInc   = document.getElementById("glitch-inc");
  const glitchDec   = document.getElementById("glitch-dec");
  const pillBox    = document.getElementById("glitch-pills");
  const adminGlitch = document.getElementById("glitch-admin-toggle");

  // Reflect current glitch count from the proxy snapshot stream.
  let currentGlitches = null;
  function applyGlitches(snap) {
    const s = (snap.glitches || [])[SLOT];
    currentGlitches = (typeof s === "number") ? s : null;
    glitchVal.textContent = (currentGlitches === null) ? "…" : String(currentGlitches);
    glitchDec.disabled = currentGlitches === null || currentGlitches <= 0;
  }

  async function setGlitches(n) {
    const clamped = Math.max(0, Math.min(99, n|0));
    try {
      const r = await fetch(`/admin/set_glitches?slot=${SLOT}&count=${clamped}`,
                            { credentials: "same-origin" });
      if (!r.ok) alert(`set_glitches failed: ${r.status}`);
    } catch (e) { alert("set_glitches failed: " + e); }
  }
  glitchInc.addEventListener("click", () => setGlitches((currentGlitches ?? 0) + 1));
  glitchDec.addEventListener("click", () => setGlitches((currentGlitches ?? 0) - 1));

  // Build one pill per known glitch. Pills double as live state
  // indicators (active class + countdown) and triggers:
  //   - click pill body → afflict THIS player (re-arms if already active)
  //   - click the × on the right (visible only when active) → clear it
  const glitchNames = Object.keys(GLITCH_LABELS);
  pillBox.innerHTML = glitchNames.map(n =>
    `<button type="button" class="glitch-cast-pill" data-glitch="${n}">` +
      `<span class="name">${glitchLabel(n)}</span>` +
      `<span class="countdown"></span>` +
      `<span class="clear" role="button" tabindex="0" title="clear this glitch">×</span>` +
    `</button>`
  ).join("");
  const pillByName = {};
  for (const btn of pillBox.querySelectorAll(".glitch-cast-pill")) {
    pillByName[btn.dataset.glitch] = btn;
  }
  async function postGlitch(action, glitch) {
    try {
      const r = await fetch(`/admin/${action}?slot=${SLOT}&glitch=${glitch}`,
                            { credentials: "same-origin" });
      if (!r.ok) alert(`${action} failed: ${r.status}`);
    } catch (e) { alert(`${action} failed: ` + e); }
  }
  pillBox.addEventListener("click", (e) => {
    const clearEl = e.target.closest(".clear");
    if (clearEl) {
      e.stopPropagation();
      const pill = clearEl.closest(".glitch-cast-pill");
      if (pill) postGlitch("clear_glitch", pill.dataset.glitch);
      return;
    }
    const pill = e.target.closest(".glitch-cast-pill");
    if (pill) postGlitch("trigger_glitch", pill.dataset.glitch);
  });

  function paintGlitches(snap, serverNow) {
    if (!snap || !snap.active_glitches) return;
    for (const name of glitchNames) {
      const c = snap.active_glitches[name];
      const until = (c?.active_until_ms || [])[SLOT] || 0;
      const active = until > serverNow;
      const pill = pillByName[name];
      if (!pill) continue;
      pill.classList.toggle("active", active);
      pill.querySelector(".countdown").textContent =
        active ? fmtCountdown(until, serverNow) : "";
    }
  }

  // "glitch admin overrides" toggle — reflects the proxy's per-slot
  // value and pushes edits via /admin/admin_glitched.
  function applyAdminGlitched(snap) {
    const arr = snap.admin_glitched;
    if (!Array.isArray(arr)) return;
    const on = !!arr[SLOT];
    if (adminGlitch.checked !== on) adminGlitch.checked = on;
  }
  adminGlitch.addEventListener("change", async () => {
    const on = adminGlitch.checked ? 1 : 0;
    try {
      const r = await fetch(`/admin/admin_glitched?slot=${SLOT}&on=${on}`,
                            { credentials: "same-origin" });
      if (!r.ok) alert(`glitch admin overrides failed: ${r.status}`);
    } catch (e) { alert("glitch admin overrides failed: " + e); }
  });

  const subs = subscribeProxyState((snap) => {
    applyGlitches(snap);
    applyAdminGlitched(snap);
    paintGlitches(snap, subs.serverNow());
  });
  // Tick the countdowns between server pushes.
  setInterval(() => {
    const snap = subs.last();
    if (snap) paintGlitches(snap, subs.serverNow());
  }, 250);
})();

// Live state stream — subscribe to the public /ws/p/N feed and just
// apply each captured message to the controller SVG. Lets the admin
// page show real client traffic when override is OFF, and the admin's
// own input echoed back when override is ON.
let lastSeenMs = 0;
function connectState() {
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  const sws = new WebSocket(`${proto}//${location.host}/ws/p/${SLOT_URL}`);
  sws.onclose = () => setTimeout(connectState, 1500);
  sws.onmessage = (e) => {
    let m;
    try { m = JSON.parse(e.data); } catch { return; }
    const slot = parseTopicSlot(m.topic);
    if (slot !== SLOT) return;
    applyMessage(slot, m.payload || {});
    lastSeenMs = performance.now();
  };
}
connectState();
setInterval(() => {
  const stale = lastSeenMs && performance.now() - lastSeenMs > 500;
  document.getElementById(`p${SLOT}`).classList.toggle("idle", stale);
}, 100);
