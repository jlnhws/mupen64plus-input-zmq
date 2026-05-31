// Same live-state rendering as the public overview, but each tile is
// a link to /admin/p/N instead of /p/N.
const lastSeen = [0, 0, 0, 0];

function buildGrid() {
  const grid = document.getElementById("grid");
  for (let i = 0; i < 4; i++) {
    const link = document.createElement("a");
    link.className = "card-link";
    link.href = `/admin/p/${i + 1}`;
    link.innerHTML = `
      <section class="card idle" id="p${i}">
        <header>
          <h2>PLAYER ${i + 1}</h2>
          <span class="hb" id="hb${i}">●</span>
          <span class="open-link">override →</span>
        </header>
        ${controllerSVG(i)}
        <div class="mini-status" id="mini-status-${i}"></div>
      </section>
    `;
    grid.appendChild(link);
  }
}

function heartbeatTick() {
  const now = performance.now();
  for (let i = 0; i < 4; i++) {
    if (lastSeen[i] === 0) continue;
    if (now - lastSeen[i] > 500) {
      const card = document.getElementById(`p${i}`);
      if (card) card.classList.add("idle");
    }
  }
}

function onMessage(slot, payload) {
  applyMessage(slot, payload);
  lastSeen[slot] = performance.now();
}

function connect() {
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  const ws = new WebSocket(`${proto}//${location.host}/`);
  ws.onopen  = () => document.body.classList.remove("disconnected");
  ws.onclose = () => {
    document.body.classList.add("disconnected");
    setTimeout(connect, 1500);
  };
  ws.onmessage = (e) => {
    let m;
    try { m = JSON.parse(e.data); } catch { return; }
    const slot = parseTopicSlot(m.topic);
    if (slot === null) return;
    onMessage(slot, m.payload || {});
  };
}

buildGrid();
setInterval(heartbeatTick, 100);
connect();

// --- Per-tile mini-status --------------------------------------------------
// Available glitch count for the slot, plus any currently-active
// glitches with countdowns. Same shape as the public overview tiles.

// GLITCH_LABELS + glitchLabel() are declared in SHARED_JS — don't
// redeclare them here.

const proxyState = subscribeProxyState((snap) =>
  paintMiniStatus(snap, proxyState ? proxyState.serverNow() : (snap.now_ms || 0)));
// Repaint at ~4 Hz so the countdown ticks between server pushes.
setInterval(() => {
  const snap = proxyState.last();
  if (snap) paintMiniStatus(snap, proxyState.serverNow());
}, 250);

function paintMiniStatus(snap, serverNow) {
  if (!snap || !snap.glitches) return;
  for (let i = 0; i < 4; i++) {
    const el = document.getElementById(`mini-status-${i}`);
    if (el) el.innerHTML = glitchStatusHtml(snap, serverNow, i);
  }
}

// --- Reset (wired to /admin/reset?count=N → proxy RESET N) ---------------
document.getElementById("reset-btn").addEventListener("click", async () => {
  // GET because the websockets server's process_request gates on
  // upgrade-eligible methods only. Reset is idempotent so the verb
  // doesn't matter.
  const raw = document.getElementById("reset-count").value;
  let count = parseInt(raw, 10);
  if (!Number.isFinite(count) || count < 0) count = 1;
  count = Math.min(count, 99);
  try {
    const r = await fetch(`/admin/reset?count=${count}`, { credentials: "same-origin" });
    if (!r.ok) alert(`reset failed: ${r.status}`);
  } catch (e) { alert("reset failed: " + e); }
});

