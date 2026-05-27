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
    <g class="lights">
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
