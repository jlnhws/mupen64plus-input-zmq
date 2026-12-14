// Shared by /admin and /admin/p/N: the override keymap, a keyboard
// tracker, and the /ws/admin client.

// Single source of truth for the keymap, so the keydown filter and the
// state builder can't drift.
//   physical key code  →  N64 button name (WASD / Shift are special)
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
const ADMIN_TICK_HZ = 120;

function isOurCode(code) {
  return Object.prototype.hasOwnProperty.call(BTN_MAP, code)
    || STICK_CODES.has(code) || SHIFT_CODES.has(code);
}

// Don't steal keys while the admin is typing into a form field (e.g.
// the glitch-count box).
function isTypingTarget(el) {
  if (!el) return false;
  const tag = el.tagName;
  if (tag === "TEXTAREA" || tag === "SELECT") return true;
  if (tag === "INPUT") return !["checkbox", "radio", "button"].includes(el.type);
  return !!el.isContentEditable;
}

// Tracks held keys. `isActive()` says whether we're controlling a player
// right now; only then do our keys get preventDefault'd.
function createKeyboard(isActive) {
  const held = new Set();
  let shift = false;

  document.addEventListener("keydown", (e) => {
    if (SHIFT_CODES.has(e.code)) shift = true;
    if (isTypingTarget(e.target) || !isOurCode(e.code)) return;
    if (isActive()) e.preventDefault();
    held.add(e.code);
  });
  document.addEventListener("keyup", (e) => {
    if (SHIFT_CODES.has(e.code)) shift = false;
    if (!isOurCode(e.code)) return;
    if (isActive()) e.preventDefault();
    held.delete(e.code);
  });
  window.addEventListener("blur", () => { held.clear(); shift = false; });

  return {
    state() {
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
    },
  };
}

// One WebSocket per tab for every override. Tracks which players this
// tab holds and which one has the keyboard, and ships the keyboard
// state at 120 Hz while something is focused.
//
//   onChange()   any held/focus change (repaint)
//   onConn(ok)   connection state
//   onLost(p)    another tab took player p over
function createAdminLink(keyboard, { onChange, onConn, onLost }) {
  const held = [false, false, false, false];
  let focus = null;
  let ws = null;

  function send(obj) {
    if (ws && ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify(obj));
  }

  function connect() {
    const proto = location.protocol === "https:" ? "wss:" : "ws:";
    ws = new WebSocket(`${proto}//${location.host}/ws/admin`);
    ws.onopen = () => onConn && onConn(true);
    ws.onclose = () => {
      // The server released everything we held when the socket closed.
      held.fill(false);
      focus = null;
      onConn && onConn(false);
      onChange && onChange();
      setTimeout(connect, 1500);
    };
    ws.onmessage = (e) => {
      let m;
      try { m = JSON.parse(e.data); } catch { return; }
      if (m.type === "lost" && m.player >= 0 && m.player < 4) {
        held[m.player] = false;
        if (focus === m.player) focus = null;
        onLost && onLost(m.player);
        onChange && onChange();
      }
    };
  }
  connect();

  setInterval(() => {
    if (focus === null || !held[focus]) return;
    const st = keyboard.state();
    send({ type: "input", buttons: st.buttons, stick: st.stick });
  }, Math.round(1000 / ADMIN_TICK_HZ));

  const link = {
    held: (p) => held[p],
    focus: () => focus,
    anyFocused: () => focus !== null && held[focus],
    setOverride(p, on) {
      held[p] = on;
      send({ type: "override", player: p, on });
      if (!on && focus === p) { focus = null; send({ type: "focus", player: null }); }
      onChange && onChange();
    },
    // Focus implies override: grabbing the keyboard for a player you
    // don't hold yet claims it.
    focusPlayer(p) {
      if (!held[p]) link.setOverride(p, true);
      focus = p;
      send({ type: "focus", player: p });
      onChange && onChange();
    },
    releaseAll() {
      for (let p = 0; p < 4; p++) if (held[p]) link.setOverride(p, false);
    },
  };
  return link;
}
