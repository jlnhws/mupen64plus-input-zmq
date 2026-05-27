const lastSeen = [0, 0, 0, 0];

function buildGrid() {
  const grid = document.getElementById("grid");
  for (let i = 0; i < 4; i++) {
    const link = document.createElement("a");
    link.className = "card-link";
    link.href = `/p/${i + 1}`;   // URL is 1-based, slot is 0-based
    link.innerHTML = `
      <section class="card idle" id="p${i}">
        <header>
          <h2>PLAYER ${i + 1}</h2>
          <span class="hb" id="hb${i}">●</span>
          <span class="open-link">↗</span>
        </header>
        ${controllerSVG(i)}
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
  ws.onopen = () => document.body.classList.remove("disconnected");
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
const params = new URLSearchParams(location.search);
if (params.get("preview") === "1") {
  [
    { seq: 1, buttons: { a: true, start: true, dright: true },          stick: { x: 80,  y: 0 }   },
    { seq: 2, buttons: { b: true, z: true },                            stick: { x: -60, y: 60 }  },
    { seq: 3, buttons: { cup: true, cleft: true, l: true },             stick: { x: 0,   y: -80 } },
    { seq: 4, buttons: { dright: true, r: true, cright: true, ddown: true }, stick: { x: 40, y: 40 } },
  ].forEach((p, i) => onMessage(i, p));
} else {
  setInterval(heartbeatTick, 100);
  connect();
}
