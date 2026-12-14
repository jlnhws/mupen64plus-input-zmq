"use strict";

const BUTTONS = ["a","b","z","start","l","r","cup","cdown","cleft","cright","dup","ddown","dleft","dright"];
const STICK_PX = 22;
const STICK_MAX = 80;

function controllerSVG(slot) {
  return `
  <svg class="pad" viewBox="0 0 587 587" xmlns="http://www.w3.org/2000/svg">
    <!-- Silhouette-coloured backplates so the cut-out gaps between the
         d-pad rects and the c-button circles read as "controller body",
         not the card background underneath. -->
    <rect class="silhouette-back" x="60"  y="130" width="107" height="107"/>
    <rect class="silhouette-back" x="431" y="114" width="108" height="110"/>
    <path class="body-silhouette" fill-rule="evenodd" d="${N64_BODY_PATH}"/>
    <!-- Lights are drawn on top of the silhouette so the d-pad rects below
         define the cross shape directly, rather than being clipped by the
         silhouette's existing (asymmetric) cross hole. -->
    <g class="lights">
      <!-- D-pad rendered as four <path>s so we can round only the outer
           corners of the cross. The inner corners (where the arms meet)
           stay sharp, so the four arms join seamlessly into a + with
           rounded tips. -->
      <path data-btn="dup"    class="btn dpad" d="M 100 134 H 127 A 3 3 0 0 1 130 137 V 167 H 97 V 137 A 3 3 0 0 1 100 134 Z"/>
      <path data-btn="ddown"  class="btn dpad" d="M 97 200 H 130 V 230 A 3 3 0 0 1 127 233 H 100 A 3 3 0 0 1 97 230 Z"/>
      <path data-btn="dleft"  class="btn dpad" d="M 67 167 H 97 V 200 H 67 A 3 3 0 0 1 64 197 V 170 A 3 3 0 0 1 67 167 Z"/>
      <path data-btn="dright" class="btn dpad" d="M 130 167 H 160 A 3 3 0 0 1 163 170 V 197 A 3 3 0 0 1 160 200 H 130 Z"/>
      <circle data-btn="start"  class="btn start" cx="293.516" cy="211.101" r="26"/>
      <circle data-btn="b"      class="btn b"     cx="402.372" cy="206.113" r="26"/>
      <circle data-btn="a"      class="btn a"     cx="440.303" cy="248.035" r="26"/>
      <circle data-btn="cup"    class="btn c"     cx="485.224" cy="134.748" r="20"/>
      <circle data-btn="cleft"  class="btn c"     cx="451.283" cy="168.683" r="20"/>
      <circle data-btn="cdown"  class="btn c"     cx="485.224" cy="202.618" r="20"/>
      <circle data-btn="cright" class="btn c"     cx="519.160" cy="168.683" r="20"/>
    </g>
    <g class="cores">
      <circle class="core" cx="485.224" cy="134.748" r="13.905"/>
      <circle class="core" cx="451.283" cy="168.683" r="13.911"/>
      <circle class="core" cx="519.160" cy="168.683" r="13.911"/>
      <circle class="core" cx="485.224" cy="202.618" r="13.905"/>
    </g>
    <g class="nintendo">
      <text x="293.516" y="86" text-anchor="middle"
            font-family="Verdana,Geneva,sans-serif"
            font-size="22" font-weight="700"
            fill="#1a1a1a">Nintendo</text>
    </g>
    <text class="lbl" x="440.303" y="248.035" dominant-baseline="central" font-size="24">A</text>
    <text class="lbl" x="402.372" y="206.113" dominant-baseline="central" font-size="20">B</text>
    <text class="lbl" x="293.516" y="211.101" dominant-baseline="central" font-size="13">START</text>
    <g transform="translate(293.516,325.226)">
      <circle r="56" fill="#2a2a2a"/>
      <circle r="30" fill="#525252"/>
      <circle data-stick class="stick-knob" r="24"/>
    </g>
    <text data-stick-readout class="stick-readout" x="293.516" y="412">0, 0</text>
    <rect data-btn="l" class="btn shoulder" x="80"  y="32" width="120" height="20" rx="6"/>
    <text class="btn-lbl" x="140" y="46" text-anchor="middle" font-size="12" font-weight="700">L</text>
    <rect data-btn="r" class="btn shoulder" x="387" y="32" width="120" height="20" rx="6"/>
    <text class="btn-lbl" x="447" y="46" text-anchor="middle" font-size="12" font-weight="700">R</text>
    <rect data-btn="z" class="btn z" x="263" y="445" width="60" height="20" rx="5"/>
    <text class="btn-lbl" x="293" y="460" text-anchor="middle" font-size="12" font-weight="700">Z</text>
  </svg>`;
}

function applyMessage(slot, payload) {
  const card = document.getElementById(`p${slot}`);
  if (!card) return;
  const buttons = payload.buttons || {};
  for (const name of BUTTONS) {
    const el = card.querySelector(`[data-btn="${name}"]`);
    if (!el) continue;
    el.classList.toggle("pressed", !!buttons[name]);
  }
  const stick = payload.stick || { x: 0, y: 0 };
  const knob = card.querySelector("[data-stick]");
  const readout = card.querySelector("[data-stick-readout]");
  const sx = Number(stick.x) || 0;
  const sy = Number(stick.y) || 0;
  const moved = sx !== 0 || sy !== 0;
  if (knob) {
    const dx = sx / STICK_MAX * STICK_PX;
    const dy = -(sy / STICK_MAX * STICK_PX);
    knob.setAttribute("transform", `translate(${dx.toFixed(2)} ${dy.toFixed(2)})`);
    knob.classList.toggle("active", moved);
  }
  if (readout) {
    readout.textContent = `${sx >= 0 ? "+" : ""}${sx}, ${sy >= 0 ? "+" : ""}${sy}`;
    readout.classList.toggle("active", moved);
  }
  card.classList.remove("idle");
}

function parseTopicSlot(topic) {
  const m = /^ctrl\.(\d)$/.exec(topic || "");
  if (!m) return null;
  const s = parseInt(m[1], 10);
  return (s >= 0 && s <= 3) ? s : null;
}

// Shared proxy-state subscriber. Every page that wants to render
// per-slot status info (glitch pool, active glitch countdowns) calls
// subscribeProxyState(callback) — the callback fires once with the
// current snapshot on connect, then again on every transition pushed
// by the proxy. A best-effort skew compensation maps the proxy's
// monotonic clock onto the browser's so countdowns stay accurate
// across machines.
function subscribeProxyState(onSnap) {
  let serverEpochMs = 0;   // proxy now_ms at last snapshot
  let localEpochMs  = 0;   // performance.now() when that snapshot arrived
  let lastSnap      = null;

  function connect() {
    const proto = location.protocol === "https:" ? "wss:" : "ws:";
    const ws = new WebSocket(`${proto}//${location.host}/ws/state`);
    ws.onmessage = (e) => {
      let snap;
      try { snap = JSON.parse(e.data); } catch { return; }
      serverEpochMs = snap.now_ms || 0;
      localEpochMs  = performance.now();
      lastSnap      = snap;
      paintPortBadges(snap);
      onSnap(snap);
    };
    ws.onclose = () => setTimeout(connect, 1500);
  }
  connect();

  // serverNow() returns the proxy's current monotonic clock, projected
  // from the most recent snapshot via the browser's wall-clock delta.
  return {
    serverNow: () => serverEpochMs + (performance.now() - localEpochMs),
    last:      () => lastSnap,
  };
}

// --- Port routing -----------------------------------------------------------
// snap.route[player] = emulator port (0-based) or null when unplugged.
// Any element with data-port-badge="<player>" shows "PORT N" /
// "UNPLUGGED" and flashes when it changes. subscribeProxyState paints
// these on every snapshot, so pages only need to place the element.

function portOf(snap, player) {
  const r = snap && Array.isArray(snap.route) ? snap.route[player] : player;
  return (typeof r === "number") ? r : null;
}
function portLabel(snap, player) {
  const port = portOf(snap, player);
  return port === null ? "UNPLUGGED" : `PORT ${port + 1}`;
}
function portBadgeHtml(player, href) {
  const tag = href ? "a" : "span";
  const attr = href ? ` href="${href}" title="Change port assignments"` : "";
  return `<${tag} class="port-badge" data-port-badge="${player}"${attr}></${tag}>`;
}
const _lastPortLabel = {};
function paintPortBadges(snap) {
  for (const el of document.querySelectorAll("[data-port-badge]")) {
    const p = parseInt(el.dataset.portBadge, 10);
    const label = portLabel(snap, p);
    if (el.textContent === label) continue;
    const changed = _lastPortLabel[p] !== undefined && _lastPortLabel[p] !== label;
    el.textContent = label;
    el.classList.toggle("unplugged", portOf(snap, p) === null);
    if (changed) {
      el.classList.remove("flash");
      void el.offsetWidth;   // restart the animation
      el.classList.add("flash");
    }
  }
  for (let p = 0; p < 4; p++) _lastPortLabel[p] = portLabel(snap, p);
}

// Pretty seconds-with-1-decimal countdown for a deadline.
function fmtCountdown(deadlineMs, serverNow) {
  const remaining = Math.max(0, deadlineMs - serverNow);
  return (remaining / 1000).toFixed(1) + " s";
}

const GLITCH_LABELS = {
  invert_x:        "invert X",
  swap_ab:         "swap A/B",
  packet_loss:     "packet loss",
  mirror_neighbor: "mirror neighbor",
};
const glitchLabel = (n) => GLITCH_LABELS[n] || n;

// Two-column grid: "glitches available: N" on row 1, "affected by:
// <list>" on row 2. Labels and values line up across both rows.
// Shared by the overview tiles and the per-player status strip so
// the look is identical on every page that surfaces glitch state.
function glitchStatusHtml(snap, serverNow, slot) {
  if (!snap || !snap.active_glitches) return "—";
  const n = (snap.glitches || [])[slot] ?? 0;
  const actives = Object.entries(snap.active_glitches)
    .filter(([, c]) => ((c.active_until_ms || [])[slot] || 0) > serverNow)
    .map(([name, c]) => {
      const until = (c.active_until_ms || [])[slot] || 0;
      return `${glitchLabel(name)} ${fmtCountdown(until, serverNow)}`;
    });
  const affectedCls = actives.length ? "affected" : "affected none";
  const affectedTxt = actives.length ? actives.join(" · ") : "none";
  return (
    `<div class="glitch-status">` +
      `<span class="lbl">glitches available:</span>` +
      `<span class="val ${n === 0 ? "empty" : ""}">${n}</span>` +
      `<span class="lbl">affected by:</span>` +
      `<span class="val ${affectedCls}">${affectedTxt}</span>` +
    `</div>`
  );
}

function renderStatusStrip(containerId, snap, serverNow, slot) {
  const el = document.getElementById(containerId);
  if (!el) return;
  el.innerHTML = glitchStatusHtml(snap, serverNow, slot);
}

// Convenience: subscribe to /ws/state and render a strip for `slot`
// at ~4 Hz so the countdown ticks even between server pushes.
function mountStatusStrip(containerId, slot) {
  const subs = subscribeProxyState((snap) =>
    renderStatusStrip(containerId, snap, subs.serverNow(), slot));
  setInterval(() => {
    const snap = subs.last();
    if (snap) renderStatusStrip(containerId, snap, subs.serverNow(), slot);
  }, 250);
  return subs;
}

// Theme toggle: pairs with the inline head script that picks the initial
// value. Click flips and persists; system-pref changes still propagate
// (the head script wires that up) until the user overrides.
(function () {
  function icon() {
    return document.documentElement.dataset.theme === "light" ? "☀" : "☾";
  }
  function syncBtn() {
    var btn = document.getElementById("theme-toggle");
    if (btn) btn.textContent = icon();
  }
  document.addEventListener("DOMContentLoaded", function () {
    syncBtn();
    var btn = document.getElementById("theme-toggle");
    if (!btn) return;
    btn.addEventListener("click", function () {
      var next = document.documentElement.dataset.theme === "light" ? "dark" : "light";
      try { localStorage.setItem("theme", next); } catch (e) {}
      document.documentElement.dataset.theme = next;
      syncBtn();
      if (typeof window.onThemeChange === "function") window.onThemeChange();
    });
  });
})();
