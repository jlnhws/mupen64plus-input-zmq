const SLOT = (() => {
  // URL is /p/1../p/4 (1-based); internal slot is 0..3.
  const m = /\/p\/([1-4])$/.exec(location.pathname);
  return m ? parseInt(m[1], 10) - 1 : 0;
})();

const LOG_MAX = 1000;
const AXES = ["x", "y"];

const stats = {
  received: 0,
  dropped: 0,
  outOfOrder: 0,
  transitions: 0,
  lastSeq: null,
  startTs: null,
  lastEventTs: null,
  windowTimestamps: [],
};
let prevPayload = null;
let mode = "all"; // "all" | "changes" | "raw"
let filterEnabled = false; // chips ignored unless enabled
let autoscroll = true;     // pin log to bottom on new entries
let paused = false;        // when true, appendLog is a no-op
let rawFmt = "hex";        // "hex" | "bin" — payload formatting in RAW mode

// Two independent ring buffers: the firehose (every message) and the
// changes-only buffer. Each entry: { m, isChange, tsMs, prev, domNode }.
// `prev` is the payload immediately before this message (captured at
// receive time) so shouldLog can re-evaluate the chip-based filter on
// rerender without walking history sequentially. `domNode` is the
// currently-mounted DOM element for this entry or null.
const historyAll = [];
const historyChanges = [];

function getActiveBuffer() {
  return mode === "changes" ? historyChanges : historyAll;
}

function pushToBuffer(buf, entry) {
  buf.push(entry);
  if (buf.length > LOG_MAX) {
    const ev = buf.shift();
    // Only sync DOM eviction if this buffer is the one currently displayed.
    if (buf === getActiveBuffer() && ev.domNode && ev.domNode.parentNode) {
      ev.domNode.remove();
      ev.domNode = null;
    }
  }
}
const trackedButtons = new Set(BUTTONS); // chips on by default
const trackedAxes = new Set(AXES);

function buildPlayerView() {
  document.title = `P${SLOT + 1} — mupen64plus-input-zmq`;
  const card = document.getElementById("player-card");
  card.id = `p${SLOT}`;
  card.innerHTML = `
    <header>
      <h2>PLAYER ${SLOT + 1}</h2>
      ${portBadgeHtml(SLOT)}
      <span class="hb" id="hb-card">●</span>
    </header>
    ${controllerSVG(SLOT)}
    <div class="mini-status" id="status-pills"></div>
  `;
}

function bumpStats(payload) {
  const now = performance.now();
  if (stats.startTs === null) stats.startTs = now;
  stats.received++;
  stats.lastEventTs = now;
  stats.windowTimestamps.push(now);
  while (stats.windowTimestamps.length > 0 && now - stats.windowTimestamps[0] > 1000) {
    stats.windowTimestamps.shift();
  }
  const seq = payload.seq;
  if (typeof seq === "number") {
    if (stats.lastSeq !== null) {
      if (seq > stats.lastSeq + 1) {
        stats.dropped += seq - stats.lastSeq - 1;
        stats.lastSeq = seq;
      } else if (seq <= stats.lastSeq) {
        // A large backward jump means the producer almost certainly restarted
        // and its seq counter reset. Adopt the new seq as the new baseline
        // instead of counting every subsequent message as out-of-order.
        if (stats.lastSeq - seq > 1000) {
          stats.lastSeq = seq;
        } else {
          stats.outOfOrder++;
        }
      } else {
        stats.lastSeq = seq;
      }
    } else {
      stats.lastSeq = seq;
    }
  }
  // transition = ANY field differs from previous payload
  let isChange = false;
  if (prevPayload !== null) {
    const cur = payload.buttons || {};
    const prev = prevPayload.buttons || {};
    for (const name of BUTTONS) {
      if (!!cur[name] !== !!prev[name]) { isChange = true; break; }
    }
    if (!isChange) {
      const cs = payload.stick || { x: 0, y: 0 };
      const ps = prevPayload.stick || { x: 0, y: 0 };
      if ((cs.x ?? 0) !== (ps.x ?? 0) || (cs.y ?? 0) !== (ps.y ?? 0)) isChange = true;
    }
    if (isChange) stats.transitions++;
  }
  return isChange;
}

function shouldLog(m, isChange, prev) {
  // RAW mode: every frame, including unparsable ones; filter doesn't apply.
  if (mode === "raw") return true;
  // Pretty modes need a parsed payload.
  const payload = m.payload;
  if (!payload) return false;
  // Filter OFF: ALL logs everything, CHANGES logs every transition.
  if (!filterEnabled) {
    if (mode === "all") return true;
    return isChange;
  }
  // Filter ON: only fields the user opted into matter.
  const cur = payload.buttons || {};
  const cs = payload.stick || { x: 0, y: 0 };
  if (mode === "all") {
    for (const name of BUTTONS) {
      if (trackedButtons.has(name) && cur[name]) return true;
    }
    if (trackedAxes.has("x") && (cs.x ?? 0) !== 0) return true;
    if (trackedAxes.has("y") && (cs.y ?? 0) !== 0) return true;
    return false;
  }
  // CHANGES + filter on: only tracked transitions count. First event after
  // page-load or reset becomes the baseline silently.
  if (prev === null) return false;
  const pbtns = prev.buttons || {};
  for (const name of BUTTONS) {
    if (!trackedButtons.has(name)) continue;
    if (!!cur[name] !== !!pbtns[name]) return true;
  }
  const ps = prev.stick || { x: 0, y: 0 };
  if (trackedAxes.has("x") && (cs.x ?? 0) !== (ps.x ?? 0)) return true;
  if (trackedAxes.has("y") && (cs.y ?? 0) !== (ps.y ?? 0)) return true;
  return false;
}

function fmtTime(d) {
  return d.toTimeString().slice(0, 8) + "." +
         d.getMilliseconds().toString().padStart(3, "0");
}

function fmtAxis(v) {
  v = v | 0;
  return (v >= 0 ? "+" : "") + v;
}

// In RAW mode the payload column shows either the hex-string `raw`
// field verbatim, or the same bytes regrouped as 8-bit binary. JSON
// payloads (kind="json") and parse failures (kind="unparsed") ignore
// the HEX/BIN switch and show the text payload as-is.
function formatRawPayload(m) {
  const raw = m.raw ?? "";
  if (m.kind !== "raw") return raw;
  // raw bytes arrive as a compact lowercase hex string like "90008069".
  if (rawFmt === "hex") {
    // space every two chars for readability: "90 00 80 69"
    return raw.match(/.{1,2}/g)?.join(" ") ?? raw;
  }
  // BIN: each byte → 8 bits, space-separated bytes.
  const bytes = raw.match(/.{1,2}/g) ?? [];
  return bytes
    .map(h => parseInt(h, 16).toString(2).padStart(8, "0"))
    .join(" ");
}

function makeEntryNode(m, isChange, tsMs) {
  const div = document.createElement("div");
  const ts = fmtTime(new Date(tsMs));

  if (mode === "raw") {
    const unparsed = m.payload == null;
    div.className = "log-entry raw" + (unparsed ? " unparsed" : "");
    const seq = (m.seq ?? (m.payload && m.payload.seq)) ?? null;
    const timeSpan = document.createElement("span");
    timeSpan.className = "log-time"; timeSpan.textContent = ts;
    const seqSpan = document.createElement("span");
    seqSpan.className = "log-seq";
    seqSpan.textContent = (seq == null) ? "—" : seq.toLocaleString();
    const bodySpan = document.createElement("span");
    bodySpan.className = "log-payload";
    bodySpan.textContent = formatRawPayload(m);
    div.appendChild(timeSpan);
    div.appendChild(seqSpan);
    div.appendChild(bodySpan);
  } else {
    const payload = m.payload || {};
    div.className = "log-entry" + (isChange ? " transition" : "");

    const buttons = payload.buttons || {};
    const pressed = BUTTONS.filter(n => buttons[n]);
    const pressedStr = pressed.length ? pressed.join(" ") : "—";

    const stick = payload.stick || { x: 0, y: 0 };
    const sx = stick.x | 0, sy = stick.y | 0;

    const seq = payload.seq;
    const seqStr = (typeof seq === "number") ? seq.toLocaleString() : "—";

    const timeSpan = document.createElement("span");
    timeSpan.className = "log-time"; timeSpan.textContent = ts;
    const seqSpan = document.createElement("span");
    seqSpan.className = "log-seq"; seqSpan.textContent = seqStr;
    const btnsSpan = document.createElement("span");
    btnsSpan.className = "log-buttons"; btnsSpan.textContent = pressedStr;
    const sxSpan = document.createElement("span");
    sxSpan.className = "log-stick" + (sx !== 0 ? " nonzero" : ""); sxSpan.textContent = fmtAxis(sx);
    const sySpan = document.createElement("span");
    sySpan.className = "log-stick" + (sy !== 0 ? " nonzero" : ""); sySpan.textContent = fmtAxis(sy);

    div.appendChild(timeSpan);
    div.appendChild(seqSpan);
    div.appendChild(btnsSpan);
    div.appendChild(sxSpan);
    div.appendChild(sySpan);
  }
  return div;
}

function maybeAutoscroll() {
  if (autoscroll && !paused) {
    const log = document.getElementById("log");
    requestAnimationFrame(() => { log.scrollTop = log.scrollHeight; });
  }
}

function appendLog(m, isChange, prev) {
  if (paused) return;
  const entry = { m, isChange, tsMs: Date.now(), prev, domNode: null };
  pushToBuffer(historyAll, entry);
  if (isChange) pushToBuffer(historyChanges, entry);

  // Incremental render: only if this entry just landed in the active buffer
  // and the current filter says it's visible.
  const active = getActiveBuffer();
  if (active[active.length - 1] === entry && shouldLog(m, isChange, prev)) {
    const log = document.getElementById("log");
    const node = makeEntryNode(m, isChange, entry.tsMs);
    log.appendChild(node);
    entry.domNode = node;
  }
  maybeAutoscroll();
}

function rerenderLog() {
  const log = document.getElementById("log");
  log.innerHTML = "";
  // Detach all domNodes — entries shared between buffers only carry one.
  for (const e of historyAll) e.domNode = null;
  for (const entry of getActiveBuffer()) {
    if (shouldLog(entry.m, entry.isChange, entry.prev)) {
      const node = makeEntryNode(entry.m, entry.isChange, entry.tsMs);
      log.appendChild(node);
      entry.domNode = node;
    }
  }
  maybeAutoscroll();
}

function refreshStats() {
  document.getElementById("stat-received").textContent = stats.received.toLocaleString();
  const total = stats.received + stats.dropped;
  const pct = total === 0 ? 0 : (stats.dropped / total) * 100;
  document.getElementById("stat-dropped").textContent =
    `${stats.dropped.toLocaleString()} (${pct.toFixed(3)}%)`;
  // Prune here too so the rate decays on its own during silence,
  // not just when the next event arrives.
  const now = performance.now();
  while (stats.windowTimestamps.length > 0 && now - stats.windowTimestamps[0] > 1000) {
    stats.windowTimestamps.shift();
  }
  document.getElementById("stat-rate").textContent =
    `${stats.windowTimestamps.length} eps`;
  document.getElementById("stat-ooo").textContent = stats.outOfOrder.toLocaleString();
  document.getElementById("stat-transitions").textContent = stats.transitions.toLocaleString();
  document.getElementById("stat-seq").textContent =
    stats.lastSeq === null ? "—" : stats.lastSeq.toLocaleString();
  document.getElementById("stat-uptime").textContent =
    stats.startTs === null ? "—" : formatDuration(performance.now() - stats.startTs);
  document.getElementById("stat-last").textContent =
    stats.lastEventTs === null ? "—"
    : `${Math.round(performance.now() - stats.lastEventTs)} ms ago`;
}

function formatDuration(ms) {
  const s = Math.floor(ms / 1000);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  const sec = s % 60;
  if (m < 60) return `${m}m ${sec}s`;
  const h = Math.floor(m / 60);
  const min = m % 60;
  return `${h}h ${min}m ${sec}s`;
}

function resetStats() {
  stats.received = 0;
  stats.dropped = 0;
  stats.outOfOrder = 0;
  stats.transitions = 0;
  stats.lastSeq = null;
  stats.startTs = null;
  stats.lastEventTs = null;
  stats.windowTimestamps = [];
  prevPayload = null;
  historyAll.length = 0;
  historyChanges.length = 0;
  document.getElementById("log").innerHTML = "";
}

function setMode(newMode) {
  mode = newMode;
  document.querySelectorAll("#mode-switch .opt").forEach(el => {
    const on = el.dataset.mode === mode;
    el.classList.toggle("active", on);
    el.setAttribute("aria-checked", on ? "true" : "false");
  });
  // Filter doesn't apply in RAW mode — dim the FILTER button and close it.
  const filterBtn = document.getElementById("filter-btn");
  const inRaw = mode === "raw";
  filterBtn.classList.toggle("disabled", inRaw);
  if (inRaw) {
    document.getElementById("filter-popover").classList.remove("open");
    filterBtn.classList.remove("open");
  }
  document.querySelector(".log-panel").classList.toggle("mode-raw", inRaw);
  rerenderLog();
}

function setFilterEnabled(on) {
  filterEnabled = !!on;
  const cb = document.getElementById("filter-enable");
  if (cb.checked !== filterEnabled) cb.checked = filterEnabled;
  document.getElementById("filter-btn").classList.toggle("active", filterEnabled);
  document.getElementById("filter-popover").classList.toggle("filter-off", !filterEnabled);
  rerenderLog();
}

function applyChipState(buttonsOn, axesOn) {
  trackedButtons.clear();
  trackedAxes.clear();
  document.querySelectorAll('#filter-popover .chip[data-btn]').forEach(c => {
    c.classList.toggle("on", !!buttonsOn);
    if (buttonsOn) trackedButtons.add(c.dataset.btn);
  });
  document.querySelectorAll('#filter-popover .chip[data-axis]').forEach(c => {
    c.classList.toggle("on", !!axesOn);
    if (axesOn) trackedAxes.add(c.dataset.axis);
  });
}

function heartbeatTick() {
  if (stats.lastEventTs === null) return;
  const stale = performance.now() - stats.lastEventTs > 500;
  document.getElementById(`p${SLOT}`).classList.toggle("idle", stale);
}

// --- Stick trace charts -----------------------------------------------------
// Strip-chart-recorder style: stick value on the X axis, time on the Y axis
// (newest at the bottom, scrolling upward over a fixed window).
const STICK_WINDOW_MS = 15000;
const stickSamples = [];   // ring buffer: { tsMs, x, y }

let chartColors = {
  bg: "#181818", grid: "#262626", axis: "#555",
  x:  "#5fc4e0", y: "#f5d23b",
};
function refreshChartColors() {
  const css = getComputedStyle(document.documentElement);
  const get = (k) => css.getPropertyValue(k).trim();
  const map = {
    bg:   "--surface",
    grid: "--surface-line",
    axis: "--text-dim",
    x:    "--chart-x",
    y:    "--chart-y",
  };
  for (const k in map) {
    const v = get(map[k]);
    if (v) chartColors[k] = v;
  }
}
refreshChartColors();
window.onThemeChange = refreshChartColors;

function recordStickSample(payload) {
  if (!payload || !payload.stick) return;
  const tsMs = Date.now();
  const sx = payload.stick.x | 0, sy = payload.stick.y | 0;
  stickSamples.push({ tsMs, x: sx, y: sy });
  const cutoff = tsMs - STICK_WINDOW_MS - 500;
  while (stickSamples.length && stickSamples[0].tsMs < cutoff) {
    stickSamples.shift();
  }
}

function fitCanvas(cvs) {
  const dpr = window.devicePixelRatio || 1;
  const rect = cvs.getBoundingClientRect();
  const want_w = Math.max(1, Math.round(rect.width  * dpr));
  const want_h = Math.max(1, Math.round(rect.height * dpr));
  if (cvs.width !== want_w || cvs.height !== want_h) {
    cvs.width  = want_w;
    cvs.height = want_h;
  }
}

// X chart: value runs horizontally (−80 left, +80 right); time descends
// vertically (newest at bottom). Matches the left/right direction of the
// stick.
function drawXChart(cvs) {
  if (!cvs) return;
  fitCanvas(cvs);
  const ctx = cvs.getContext("2d");
  const dpr = window.devicePixelRatio || 1;
  const w = cvs.width, h = cvs.height;

  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.fillStyle = chartColors.bg; ctx.fillRect(0, 0, w, h);

  ctx.strokeStyle = chartColors.grid; ctx.lineWidth = 1 * dpr;
  ctx.beginPath();
  ctx.moveTo(w/2, 0); ctx.lineTo(w/2, h);
  for (const v of [-40, 40]) {
    const x = w/2 + (v / 80) * (w/2);
    ctx.moveTo(x, 0); ctx.lineTo(x, h);
  }
  for (let t = 5000; t < STICK_WINDOW_MS; t += 5000) {
    const y = h - (t / STICK_WINDOW_MS) * h;
    ctx.moveTo(0, y); ctx.lineTo(w, y);
  }
  ctx.stroke();

  // Axis labels (value range) along the top.
  ctx.fillStyle = chartColors.axis;
  ctx.font = `${9*dpr}px ui-monospace, monospace`;
  ctx.textBaseline = "top";
  ctx.textAlign = "left";   ctx.fillText("−80", 4*dpr, 3*dpr);
  ctx.textAlign = "center"; ctx.fillText("0",   w/2,   3*dpr);
  ctx.textAlign = "right";  ctx.fillText("+80", w-4*dpr, 3*dpr);

  if (stickSamples.length === 0) return;
  const now = Date.now();
  ctx.strokeStyle = chartColors.x;
  ctx.lineWidth = 1.5 * dpr;
  ctx.lineJoin = "round";
  ctx.beginPath();
  let started = false;
  for (const s of stickSamples) {
    const dt = now - s.tsMs;
    if (dt < 0 || dt > STICK_WINDOW_MS) continue;
    const y = h - (dt / STICK_WINDOW_MS) * h;
    const x = w/2 + (s.x / 80) * (w/2);
    if (!started) { ctx.moveTo(x, y); started = true; }
    else ctx.lineTo(x, y);
  }
  ctx.stroke();
}

// Y chart: standard orientation — time on horizontal axis (newest at the
// right), value on vertical axis (+80 top, −80 bottom). Matches the
// up/down direction of the stick.
function drawYChart(cvs) {
  if (!cvs) return;
  fitCanvas(cvs);
  const ctx = cvs.getContext("2d");
  const dpr = window.devicePixelRatio || 1;
  const w = cvs.width, h = cvs.height;

  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.fillStyle = chartColors.bg; ctx.fillRect(0, 0, w, h);

  ctx.strokeStyle = chartColors.grid; ctx.lineWidth = 1 * dpr;
  ctx.beginPath();
  ctx.moveTo(0, h/2); ctx.lineTo(w, h/2);
  for (const v of [-40, 40]) {
    const y = h/2 - (v / 80) * (h/2);
    ctx.moveTo(0, y); ctx.lineTo(w, y);
  }
  for (let t = 5000; t < STICK_WINDOW_MS; t += 5000) {
    const x = w - (t / STICK_WINDOW_MS) * w;
    ctx.moveTo(x, 0); ctx.lineTo(x, h);
  }
  ctx.stroke();

  // Axis labels (value range) along the left edge.
  ctx.fillStyle = chartColors.axis;
  ctx.font = `${9*dpr}px ui-monospace, monospace`;
  ctx.textAlign = "left";
  ctx.textBaseline = "top";    ctx.fillText("+80", 4*dpr, 3*dpr);
  ctx.textBaseline = "middle"; ctx.fillText("0",   4*dpr, h/2);
  ctx.textBaseline = "bottom"; ctx.fillText("−80", 4*dpr, h-3*dpr);

  if (stickSamples.length === 0) return;
  const now = Date.now();
  ctx.strokeStyle = chartColors.y;
  ctx.lineWidth = 1.5 * dpr;
  ctx.lineJoin = "round";
  ctx.beginPath();
  let started = false;
  for (const s of stickSamples) {
    const dt = now - s.tsMs;
    if (dt < 0 || dt > STICK_WINDOW_MS) continue;
    const x = w - (dt / STICK_WINDOW_MS) * w;
    const y = h/2 - (s.y / 80) * (h/2);
    if (!started) { ctx.moveTo(x, y); started = true; }
    else ctx.lineTo(x, y);
  }
  ctx.stroke();
}

function tickCharts() {
  const pane = document.querySelector('[data-tab-pane="charts"]');
  if (pane && !pane.hidden) {
    drawXChart(document.getElementById("chart-x"));
    drawYChart(document.getElementById("chart-y"));
  }
  requestAnimationFrame(tickCharts);
}

document.querySelectorAll(".tab-bar .tab").forEach(btn => {
  btn.addEventListener("click", () => {
    const target = btn.dataset.tab;
    document.querySelectorAll(".tab-bar .tab").forEach(b => {
      const on = b === btn;
      b.classList.toggle("active", on);
      b.setAttribute("aria-selected", on ? "true" : "false");
    });
    document.querySelectorAll(".tab-pane").forEach(p => {
      p.hidden = p.dataset.tabPane !== target;
    });
  });
});

function connect() {
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  const ws = new WebSocket(`${proto}//${location.host}/ws/p/${SLOT + 1}`);
  ws.onopen = () => document.body.classList.remove("disconnected");
  ws.onclose = () => {
    document.body.classList.add("disconnected");
    setTimeout(connect, 1500);
  };
  ws.onmessage = (e) => {
    let m;
    try { m = JSON.parse(e.data); } catch { return; }
    const slot = parseTopicSlot(m.topic);
    if (slot !== SLOT) return; // server already filters; this is a sanity check
    const payload = m.payload;
    let isChange = false;
    if (payload) {
      applyMessage(slot, payload);
      isChange = bumpStats(payload);
      recordStickSample(payload);
    }
    appendLog(m, isChange, prevPayload);
    if (payload) prevPayload = payload;
  };
}

buildPlayerView();
applyAutoscroll();
mountStatusStrip("status-pills", SLOT);
document.getElementById("reset-btn").addEventListener("click", resetStats);

// Sync .log-panel height to .player-col so the two columns line up on the
// Y axis. CSS grid alone keeps letting the log's intrinsic content size
// drive the row height in some browser/version combos; pinning an explicit
// pixel height severs the feedback for good.
(function syncHeights() {
  const playerCol = document.querySelector(".player-col");
  const logPanel  = document.querySelector(".log-panel");
  const narrowMQ  = window.matchMedia("(max-width: 1100px)");
  function apply() {
    if (narrowMQ.matches) {
      // Stacked layout — don't force-match a sibling that's now above us.
      logPanel.style.height = `${Math.min(window.innerHeight * 0.7, 720)}px`;
    } else {
      logPanel.style.height = `${playerCol.getBoundingClientRect().height}px`;
    }
  }
  new ResizeObserver(apply).observe(playerCol);
  narrowMQ.addEventListener("change", apply);
  window.addEventListener("resize", apply);
  apply();
})();

document.getElementById("mode-switch").addEventListener("click", (e) => {
  const opt = e.target.closest(".opt");
  if (!opt) return;
  setMode(opt.dataset.mode);
});

document.getElementById("raw-fmt").addEventListener("click", (e) => {
  const opt = e.target.closest(".opt");
  if (!opt) return;
  rawFmt = opt.dataset.fmt;
  document.querySelectorAll("#raw-fmt .opt").forEach(el => {
    const on = el.dataset.fmt === rawFmt;
    el.classList.toggle("active", on);
    el.setAttribute("aria-checked", on ? "true" : "false");
  });
  if (mode === "raw") rerenderLog();
});

function applyAutoscroll() {
  // Pausing also unlocks scrolling so the user can browse history while frozen.
  const log = document.getElementById("log");
  const locked = autoscroll && !paused;
  log.classList.toggle("scroll-locked", locked);
  document.getElementById("autoscroll-btn").classList.toggle("active", autoscroll);
  if (locked) log.scrollTop = log.scrollHeight;
}

document.getElementById("autoscroll-btn").addEventListener("click", () => {
  autoscroll = !autoscroll;
  // Pressing FOLLOW (even while paused) should jump to the latest entry.
  if (autoscroll) {
    const log = document.getElementById("log");
    log.scrollTop = log.scrollHeight;
  }
  applyAutoscroll();
});

document.getElementById("pause-btn").addEventListener("click", (e) => {
  paused = !paused;
  const btn = e.currentTarget;
  btn.classList.toggle("active", paused);
  btn.textContent = paused ? "▶ RESUME" : "⏸ PAUSE";
  applyAutoscroll();
});

document.getElementById("filter-btn").addEventListener("click", (e) => {
  const btn = e.currentTarget;
  if (btn.classList.contains("disabled")) return;
  const pop = document.getElementById("filter-popover");
  const open = pop.classList.toggle("open");
  btn.classList.toggle("open", open);
});

document.getElementById("filter-enable").addEventListener("change", (e) => {
  setFilterEnabled(e.target.checked);
});

// Click outside the popover closes it.
document.addEventListener("click", (e) => {
  const pop = document.getElementById("filter-popover");
  if (!pop.classList.contains("open")) return;
  const btn = document.getElementById("filter-btn");
  if (pop.contains(e.target) || btn.contains(e.target)) return;
  pop.classList.remove("open");
  btn.classList.remove("open");
});

// Chip toggles: each chip flips its own class and updates trackedX sets.
document.querySelectorAll("#filter-popover .chip").forEach(chip => {
  chip.addEventListener("click", () => {
    const on = chip.classList.toggle("on");
    if (chip.dataset.btn) {
      if (on) trackedButtons.add(chip.dataset.btn);
      else trackedButtons.delete(chip.dataset.btn);
    } else if (chip.dataset.axis) {
      if (on) trackedAxes.add(chip.dataset.axis);
      else trackedAxes.delete(chip.dataset.axis);
    }
    if (filterEnabled) rerenderLog();
  });
});

// Presets:
document.querySelectorAll("#filter-popover .preset").forEach(btn => {
  btn.addEventListener("click", () => {
    const p = btn.dataset.preset;
    if (p === "all")          applyChipState(true,  true);
    else if (p === "none")    applyChipState(false, false);
    else if (p === "buttons") applyChipState(true,  false);
    else if (p === "stick")   applyChipState(false, true);
    if (filterEnabled) rerenderLog();
  });
});

const params = new URLSearchParams(location.search);
if (params.get("preview") === "1") {
  const seqStart = 100;
  for (let i = 0; i < 20; i++) {
    const buttons = {};
    if (i % 3 === 0) buttons.a = true;
    if (i % 5 === 0) buttons.start = true;
    if (i % 4 === 0) buttons.z = true;
    const payload = {
      seq: seqStart + i + (i === 12 ? 5 : 0),
      buttons,
      stick: { x: ((i * 17) % 161) - 80, y: ((i * 23) % 161) - 80 },
    };
    applyMessage(SLOT, payload);
    const isChange = bumpStats(payload);
    appendLog({ topic: `ctrl.${SLOT}`, raw: JSON.stringify(payload), payload }, isChange, prevPayload);
    prevPayload = payload;
  }
  refreshStats();
} else {
  setInterval(heartbeatTick, 100);
  setInterval(refreshStats, 100);
  connect();
}

requestAnimationFrame(tickCharts);
