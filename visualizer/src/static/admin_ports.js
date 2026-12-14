// /admin/ports: plug players into emulator ports by dragging cable
// plugs into an N64. The proxy is the source of truth: a drop draws
// the plug in its new socket with a dashed cable (pending), sends the
// whole new routing to /admin/set_route, and the next state snapshot
// confirms it. If nothing confirms within PENDING_MS, it snaps back.
//
// route[player] = port (0-based) or null when unplugged.

const SVG_NS = "http://www.w3.org/2000/svg";
const PENDING_MS = 1500;
const DROP_RADIUS = 52;      // how close the plug tip must be to a socket
const CLICK_SLOP = 5;        // px of movement before a press becomes a drag

// Geometry, in viewBox units (900 x 600).
const SOCKET_X = [270, 390, 510, 630];
const SOCKET_Y = 305;
const ORIGIN_X = [150, 350, 550, 750];   // where each player's cable comes from
const ORIGIN_Y = 650;                    // just below the visible area
const REST_Y   = 455;                    // tip of an unplugged, hanging plug
const PLUG_CABLE_Y = 64;                 // cable attaches this far below the tip

const stage = document.getElementById("stage");
let confirmed = [0, 1, 2, 3];
let pending = null;          // { route, until }
let selected = null;         // player picked up via click / keyboard
let drag = null;             // { player, pointerId, dx, dy, x, y, startX, startY, moved }
const lastSeen = [0, 0, 0, 0];

function el(tag, attrs, parent) {
  const n = document.createElementNS(SVG_NS, tag);
  for (const [k, v] of Object.entries(attrs || {})) n.setAttribute(k, v);
  if (parent) parent.appendChild(n);
  return n;
}

function svgPoint(e) {
  const p = new DOMPoint(e.clientX, e.clientY).matrixTransform(stage.getScreenCTM().inverse());
  return { x: p.x, y: p.y };
}

// --- Static scene: console + sockets -----------------------------------------

function socketPath(cx, cy) {
  // N64-style controller socket: flat bottom, rounded shoulders.
  const w = 28, top = cy - 18, bot = cy + 18;
  return `M ${cx - w} ${bot} V ${cy - 4} Q ${cx - w} ${top} ${cx - w + 14} ${top} ` +
         `H ${cx + w - 14} Q ${cx + w} ${top} ${cx + w} ${cy - 4} V ${bot} Z`;
}

const sockets = [];
const cableLayer = el("g", {}, null);
const plugLayer  = el("g", {}, null);

(function buildConsole() {
  el("rect", { class: "c-body", x: 130, y: 70, width: 640, height: 300, rx: 40 }, stage);
  el("rect", { class: "c-top", x: 280, y: 40, width: 340, height: 130, rx: 28 }, stage);
  el("rect", { class: "c-slot", x: 350, y: 64, width: 200, height: 18, rx: 5 }, stage);
  el("rect", { class: "c-btn", x: 195, y: 120, width: 56, height: 22, rx: 7 }, stage);
  el("rect", { class: "c-btn", x: 649, y: 120, width: 56, height: 22, rx: 7 }, stage);
  el("text", { class: "c-text", x: 223, y: 165, "font-size": 10 }, stage).textContent = "POWER";
  el("text", { class: "c-text", x: 677, y: 165, "font-size": 10 }, stage).textContent = "RESET";
  el("rect", { class: "c-front", x: 150, y: 240, width: 600, height: 115, rx: 22 }, stage);

  for (let port = 0; port < 4; port++) {
    // Not in the Tab order: Tab should go straight to the plugs, and
    // 1–4 picks the port from the keyboard.
    const g = el("g", { class: "socket", "aria-label": `Port ${port + 1}`, "data-port": port }, stage);
    el("path", { class: "hole", d: socketPath(SOCKET_X[port], SOCKET_Y) }, g);
    el("text", { class: "c-text", x: SOCKET_X[port], y: 268 }, g).textContent = String(port + 1);
    sockets.push(g);
  }
  stage.appendChild(cableLayer);
  stage.appendChild(plugLayer);
})();

// --- Players: cable + plug each ---------------------------------------------

const players = [];
for (let p = 0; p < 4; p++) {
  const color = `var(--team-${p})`;
  const cableG = el("g", { style: `--team: ${color}` }, cableLayer);
  const shadow = el("path", { class: "cable-shadow" }, cableG);
  const cable  = el("path", { class: "cable" }, cableG);

  const plug = el("g", {
    class: "plug", tabindex: 0, role: "button", style: `--team: ${color}`,
    "aria-label": `Player ${p + 1} plug`, "data-player": p,
  }, plugLayer);
  el("rect", { class: "tip", x: -20, y: 0, width: 40, height: 18, rx: 4 }, plug);
  el("rect", { class: "body", x: -28, y: 14, width: 56, height: 50, rx: 10 }, plug);
  el("line", { class: "grip", x1: -14, x2: 14, y1: 54, y2: 54 }, plug);
  el("line", { class: "grip", x1: -14, x2: 14, y1: 59, y2: 59 }, plug);
  el("text", { class: "label", x: 0, y: 44 }, plug).textContent = `P${p + 1}`;
  el("circle", { class: "led", cx: 19, cy: 24, r: 3.5 }, plug);

  players.push({ cableG, shadow, cable, plug });
}

// --- Route helpers ------------------------------------------------------------

function normRoute(r) {
  return [0, 1, 2, 3].map((p) => (Array.isArray(r) && typeof r[p] === "number") ? r[p] : null);
}
const sameRoute = (a, b) => a.every((v, i) => v === b[i]);
const effective = () => (pending ? pending.route : confirmed);

const LIFT = 22;   // a picked-up plug floats this far out of its socket / rest spot

function plugPos(route, p) {
  const port = route[p];
  return port === null
    ? { x: ORIGIN_X[p], y: REST_Y }
    : { x: SOCKET_X[port], y: SOCKET_Y - 12 };
}

function socketNear(x, y) {
  let best = null, bestD = DROP_RADIUS;
  for (let port = 0; port < 4; port++) {
    const d = Math.hypot(x - SOCKET_X[port], y - (SOCKET_Y - 12));
    if (d < bestD) { best = port; bestD = d; }
  }
  return best;
}

// --- Render ----------------------------------------------------------------------

function render() {
  const route = effective();
  const hoverPort = drag && drag.moved ? socketNear(drag.x, drag.y) : null;
  for (let p = 0; p < 4; p++) {
    const { cableG, shadow, cable, plug } = players[p];
    let pos = (drag && drag.player === p && drag.moved) ? { x: drag.x, y: drag.y } : plugPos(route, p);
    if (selected === p && !(drag && drag.moved)) pos = { x: pos.x, y: pos.y + LIFT };
    plug.setAttribute("transform", `translate(${pos.x.toFixed(1)} ${pos.y.toFixed(1)})`);

    const ax = pos.x, ay = pos.y + PLUG_CABLE_Y;
    const ox = ORIGIN_X[p], oy = ORIGIN_Y;
    const d = `M ${ax} ${ay} C ${ax} ${ay + 90}, ${ox} ${oy - 150}, ${ox} ${oy}`;
    shadow.setAttribute("d", d);
    cable.setAttribute("d", d);

    const isPending = !!pending && pending.route[p] !== confirmed[p];
    cableG.classList.toggle("pending", isPending);
    plug.classList.toggle("unplugged", route[p] === null);
    plug.classList.toggle("selected", selected === p);
    plug.classList.toggle("dragging", !!drag && drag.player === p);
  }
  sockets.forEach((s, port) => s.classList.toggle("hover", port === hoverPort));
  document.body.classList.toggle("has-selection", selected !== null);
  const hint = document.getElementById("pickup-hint");
  hint.hidden = selected === null;
  if (selected !== null) {
    hint.innerHTML = `<b>P${selected + 1}</b> picked up — press <b>1</b>–<b>4</b> or click a port, ` +
                     `<b>Backspace</b> to unplug, <b>Esc</b> to put it back`;
  }
  paintList(route);
}

function paintList(route) {
  const list = document.getElementById("route-list");
  if (!list.children.length) {
    list.innerHTML = [0, 1, 2, 3].map((p) => `
      <li style="--team: var(--team-${p})">
        <span class="swatch"></span>
        <span class="live-dot" id="live-${p}" title="input seen in the last half second">●</span>
        <span>PLAYER ${p + 1}</span>
        <span class="arrow">→</span>
        ${portBadgeHtml(p)}
      </li>`).join("");
    const snap = proxyState && proxyState.last();
    if (snap) paintPortBadges(snap);
  }
}

// --- Changing the route --------------------------------------------------------

async function submit(route) {
  if (sameRoute(route, effective())) { render(); return; }
  pending = { route, until: performance.now() + PENDING_MS };
  render();
  const q = route.map((x) => (x === null ? "-" : String(x))).join(",");
  try {
    const r = await fetch(`/admin/set_route?route=${encodeURIComponent(q)}`, { credentials: "same-origin" });
    if (!r.ok) throw new Error(`HTTP ${r.status}`);
  } catch (e) {
    pending = null;
    render();
    alert("set_route failed: " + e.message);
  }
}

// Plugging into a taken port unplugs whoever was there; the moved
// player's old port is left empty.
function plugInto(player, port) {
  const next = effective().slice();
  for (let q = 0; q < 4; q++) if (next[q] === port) next[q] = null;
  next[player] = port;
  submit(next);
}

function unplug(player) {
  const next = effective().slice();
  next[player] = null;
  submit(next);
}

setInterval(() => {
  if (pending && performance.now() > pending.until) { pending = null; render(); }
}, 200);

// --- Pointer interaction ----------------------------------------------------------

stage.addEventListener("pointerdown", (e) => {
  const plug = e.target.closest(".plug");
  if (!plug) return;
  e.preventDefault();
  const p = parseInt(plug.dataset.player, 10);
  const pt = svgPoint(e);
  const pos = plugPos(effective(), p);
  drag = {
    player: p, pointerId: e.pointerId,
    dx: pt.x - pos.x, dy: pt.y - pos.y,
    x: pos.x, y: pos.y, startX: pt.x, startY: pt.y, moved: false,
  };
  stage.setPointerCapture(e.pointerId);
  // Raise the dragged cable + plug above the others.
  cableLayer.appendChild(players[p].cableG);
  plugLayer.appendChild(plug);
  plug.focus({ preventScroll: true });
  render();
});

stage.addEventListener("pointermove", (e) => {
  if (!drag || e.pointerId !== drag.pointerId) return;
  const pt = svgPoint(e);
  if (!drag.moved && Math.hypot(pt.x - drag.startX, pt.y - drag.startY) > CLICK_SLOP) {
    drag.moved = true;
    selected = null;
  }
  drag.x = pt.x - drag.dx;
  drag.y = pt.y - drag.dy;
  if (drag.moved) render();
});

function endDrag(e, cancelled) {
  if (!drag || e.pointerId !== drag.pointerId) return;
  const d = drag;
  drag = null;
  if (cancelled) { render(); return; }
  if (!d.moved) {
    // A click: pick the plug up (or put it down again).
    selected = selected === d.player ? null : d.player;
    render();
    return;
  }
  const port = socketNear(d.x, d.y);
  if (port !== null) plugInto(d.player, port);
  else if (effective()[d.player] !== null) unplug(d.player);
  else render();
}
stage.addEventListener("pointerup", (e) => endDrag(e, false));
stage.addEventListener("pointercancel", (e) => endDrag(e, true));

// Click-to-place: with a plug picked up, click a socket to plug it in,
// or anywhere else on the stage to put it down.
stage.addEventListener("click", (e) => {
  if (selected === null || e.target.closest(".plug")) return;
  const socket = e.target.closest(".socket");
  const p = selected;
  selected = null;
  if (socket) plugInto(p, parseInt(socket.dataset.port, 10));
  else render();
});

// --- Keyboard -------------------------------------------------------------------------

// The plug a key acts on: the picked-up one, else the focused one, so
// Tab → 1–4 / Backspace works without an Enter in between.
document.addEventListener("keydown", (e) => {
  if (e.metaKey || e.ctrlKey || e.altKey) return;
  const focused = e.target.closest && e.target.closest(".plug");
  const focusedP = focused ? parseInt(focused.dataset.player, 10) : null;

  if ((e.key === "Enter" || e.key === " ") && focusedP !== null) {
    e.preventDefault();
    selected = selected === focusedP ? null : focusedP;
    render();
    return;
  }
  if (e.key === "Escape" && selected !== null) {
    selected = null;
    render();
    return;
  }
  const target = selected !== null ? selected : focusedP;
  if (target === null) return;
  const m = /^(?:Digit|Numpad)([1-4])$/.exec(e.code);
  if (m) {
    e.preventDefault();
    selected = null;
    plugInto(target, parseInt(m[1], 10) - 1);
  } else if (e.key === "Backspace" || e.key === "Delete") {
    e.preventDefault();
    selected = null;
    unplug(target);
  }
});

// --- Header buttons ------------------------------------------------------------------

document.getElementById("reset-route").addEventListener("click", () => submit([0, 1, 2, 3]));
document.getElementById("unplug-all").addEventListener("click", () => submit([null, null, null, null]));

// --- Live data --------------------------------------------------------------------------

const proxyState = subscribeProxyState((snap) => {
  confirmed = normRoute(snap.route);
  if (pending && sameRoute(pending.route, confirmed)) pending = null;
  render();
});

// The LED on each plug lights while that player's input is arriving.
(function connectCapture() {
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  const ws = new WebSocket(`${proto}//${location.host}/`);
  ws.onopen  = () => document.body.classList.remove("disconnected");
  ws.onclose = () => {
    document.body.classList.add("disconnected");
    setTimeout(connectCapture, 1500);
  };
  ws.onmessage = (e) => {
    let m;
    try { m = JSON.parse(e.data); } catch { return; }
    const slot = parseTopicSlot(m.topic);
    if (slot !== null) lastSeen[slot] = performance.now();
  };
})();
setInterval(() => {
  const now = performance.now();
  for (let p = 0; p < 4; p++) {
    const live = lastSeen[p] > 0 && now - lastSeen[p] < 500;
    players[p].plug.classList.toggle("live", live);
    const dot = document.getElementById(`live-${p}`);
    if (dot) dot.classList.toggle("live", live);
  }
}, 200);

render();
