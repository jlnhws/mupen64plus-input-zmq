// Admin overview: live state for all four players plus keyboard
// override. Overrides are explicit per-player toggles (several can be
// on at once); focus only picks which held player the keyboard controls.
// Held-but-unfocused players get neutral input, so they stand still.
const lastSeen = [0, 0, 0, 0];

function buildGrid() {
  const grid = document.getElementById("grid");
  for (let i = 0; i < 4; i++) {
    const card = document.createElement("section");
    card.className = "card admin-tile idle";
    card.id = `p${i}`;
    card.dataset.player = String(i);
    card.innerHTML = `
      <header>
        <span class="hotkey" title="Press ${i + 1} to control this player">${i + 1}</span>
        <h2>PLAYER ${i + 1}</h2>
        ${portBadgeHtml(i, "/admin/ports")}
        <span class="hb" id="hb${i}">●</span>
        <span class="tile-state" id="tile-state-${i}"></span>
        <span class="tile-right">
          <span class="filter-toggle" title="Override this player">
            <input type="checkbox" id="override-${i}" aria-label="Override player ${i + 1}">
            <span class="filter-toggle-slider"></span>
          </span>
          <a class="open-link" href="/admin/p/${i + 1}" title="Glitch controls for player ${i + 1}">↗</a>
        </span>
      </header>
      ${controllerSVG(i)}
      <div class="mini-status" id="mini-status-${i}"></div>
    `;
    grid.appendChild(card);
  }
}
buildGrid();

// --- Override + focus -------------------------------------------------------

// When another tab takes a player over, its tile flips to
// "OVERRIDDEN ELSEWHERE" on the next state snapshot.
const keyboard = createKeyboard(() => link.anyFocused());
const link = createAdminLink(keyboard, { onChange: paintOverride });

function paintOverride() {
  const snap = proxyState.last();
  const elsewhere = (snap && snap.use_admin) || [];
  for (let i = 0; i < 4; i++) {
    const held = link.held(i);
    const focused = link.focus() === i;
    const other = !held && !!elsewhere[i];
    const card = document.getElementById(`p${i}`);
    card.classList.toggle("on", held);
    card.classList.toggle("focused", focused);
    card.classList.toggle("elsewhere", other);
    document.getElementById(`override-${i}`).checked = held;
    document.getElementById(`tile-state-${i}`).textContent =
      focused ? "KEYBOARD" : held ? "HELD" : other ? "OVERRIDDEN ELSEWHERE" : "";
  }
}

document.getElementById("grid").addEventListener("click", (e) => {
  if (e.target.closest("a, .filter-toggle")) return;
  const card = e.target.closest(".admin-tile");
  if (card) link.focusPlayer(parseInt(card.dataset.player, 10));
});
for (let i = 0; i < 4; i++) {
  document.getElementById(`override-${i}`).addEventListener("change", (e) =>
    link.setOverride(i, e.target.checked));
}

document.addEventListener("keydown", (e) => {
  if (isTypingTarget(e.target) || e.metaKey || e.ctrlKey || e.altKey) return;
  const m = /^Digit([1-4])$/.exec(e.code);
  if (m && !e.shiftKey) {
    e.preventDefault();
    link.focusPlayer(parseInt(m[1], 10) - 1);
  } else if (e.code === "Escape") {
    e.preventDefault();
    if (e.shiftKey) link.releaseAll();
    else if (link.focus() !== null) link.setOverride(link.focus(), false);
  }
});

// --- Live controller state ---------------------------------------------------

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
    applyMessage(slot, m.payload || {});
    lastSeen[slot] = performance.now();
  };
}
setInterval(heartbeatTick, 100);
connect();

// --- Per-tile glitch status ---------------------------------------------------
// GLITCH_LABELS + glitchLabel() are declared in SHARED_JS — don't
// redeclare them here.

const proxyState = subscribeProxyState((snap) => {
  paintMiniStatus(snap, proxyState ? proxyState.serverNow() : (snap.now_ms || 0));
  paintOverride();
});
// Repaint at ~4 Hz so the countdown ticks between server pushes.
setInterval(() => {
  const snap = proxyState.last();
  if (snap) paintMiniStatus(snap, proxyState.serverNow());
}, 250);
paintOverride();

function paintMiniStatus(snap, serverNow) {
  if (!snap || !snap.glitches) return;
  for (let i = 0; i < 4; i++) {
    const el = document.getElementById(`mini-status-${i}`);
    if (el) el.innerHTML = glitchStatusHtml(snap, serverNow, i);
  }
}

// --- Reset (wired to /admin/reset?count=N → proxy RESET N) ---------------
document.getElementById("reset-btn").addEventListener("click", async () => {
  // GET for consistency with the other admin actions; reset is
  // idempotent so the verb doesn't matter.
  const raw = document.getElementById("reset-count").value;
  let count = parseInt(raw, 10);
  if (!Number.isFinite(count) || count < 0) count = 1;
  count = Math.min(count, 99);
  try {
    const r = await fetch(`/admin/reset?count=${count}`, { credentials: "same-origin" });
    if (!r.ok) alert(`reset failed: ${r.status}`);
  } catch (e) { alert("reset failed: " + e); }
});
