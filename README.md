# mupen64plus-input-zmq

A Mupen64Plus input plugin driven by ZeroMQ messages. Anything that
can publish to a ZMQ socket can drive any of the four N64
controllers.

## Components

A Cargo workspace with three member crates:

- `plugin/` builds `mupen64plus-input-zmq.{dylib,so}`, the input
  plugin Mupen64Plus loads. It reads one ZMQ SUB socket per
  controller.
- `proxy/` builds `mupen64-input-zmq-proxy`. Four XSUB/XPUB pairs
  (one per controller), player-to-port routing, an admin-override
  path, the glitch system, and a capture port that re-publishes every
  forwarded message for observers.
- `visualizer/` builds `mupen64-input-zmq-visualizer`. HTTP +
  WebSocket server on port 8080 that subscribes to the proxy's
  capture and admin-state ports, draws four live N64 controllers in
  a browser, and exposes an admin UI for keyboard override, glitch
  control and plugging players into ports.

## Wire format

Every message is a 2-frame ZMQ multipart: `[seq u32 LE, payload]`.
The seq is a free-running counter the publisher increments per
message. The proxy strips it before forwarding to the plugin. The
payload can be one of three shapes. Raw is preferred; the JSON forms
are there for hand-rolled or debugging clients.

### Raw packed `BUTTONS` u32 (4 bytes, LE)

```
bit  0  dright       bit  8  cright
bit  1  dleft        bit  9  cleft
bit  2  ddown        bit 10  cdown
bit  3  dup          bit 11  cup
bit  4  start        bit 12  r
bit  5  z            bit 13  l
bit  6  b            bits 14-15 reserved (0)
bit  7  a
bits 16-23  X axis (signed i8, full range -128..127, N64 caps near ±80)
bits 24-31  Y axis (signed i8)
```

Worked example. Hold A + Z with the stick at x=-80, y=0, seq=1:

```
buttons = (1 << 7) | (1 << 5)        = 0x000000A0
x_bits  = (-80 as u8 as u32) << 16   = 0x00B00000
packed  = buttons | x_bits           = 0x00B000A0

wire bytes (little-endian):
  frame 0  [01 00 00 00]            (seq=1)
  frame 1  [A0 00 B0 00]            (packed)
```

### Compact JSON

```json
[["a","z"], [-80, 0]]
```

`[[pressed-button-names], [x, y]]`. The names match the bit-layout
labels above: `a`, `b`, `z`, `start`, `l`, `r`, `cup`/`cdown`/`cleft`/
`cright`, `dup`/`ddown`/`dleft`/`dright`.

### Verbose JSON

```json
{"buttons":{"a":true,"z":true},"stick":{"x":-80,"y":0}}
```

Missing keys default to `false` / `0`.

The proxy parses any of these once on ingress and forwards a single
4-byte raw frame to the plugin, on the emulator port the player is
plugged into (see Port routing). The capture port (the one set by
`--capture`) re-emits 3-frame messages
`[topic = "ctrl.N", seq u32 LE, payload u32 LE]`, where N is the
player, not the port.

## Client examples

A minimal publisher that holds A + Z and steers full-left at 60 Hz.
The proxy's front sockets are XSUB, so clients connect a PUB to
them.

### Python

```python
import struct, time, zmq

ctx = zmq.Context.instance()
pub = ctx.socket(zmq.PUB)
pub.connect("tcp://127.0.0.1:5550")   # slot 0 = P1, 5551 = P2, etc.
time.sleep(0.3)                       # slow-joiner: wait for the subscription

A, Z = 1 << 7, 1 << 5
seq = 0
while True:
    seq = (seq + 1) & 0xFFFFFFFF
    packed = A | Z | ((-80 & 0xFF) << 16)
    pub.send_multipart([struct.pack("<I", seq), struct.pack("<I", packed)])
    time.sleep(1 / 60)
```

### Rust

```rust
use std::{thread, time::Duration};

fn main() {
    let ctx = zmq::Context::new();
    let pub_ = ctx.socket(zmq::PUB).unwrap();
    pub_.connect("tcp://127.0.0.1:5550").unwrap();
    thread::sleep(Duration::from_millis(300));   // slow joiner

    const A: u32 = 1 << 7;
    const Z: u32 = 1 << 5;
    let mut seq: u32 = 0;
    loop {
        seq = seq.wrapping_add(1);
        let packed = A | Z | ((-80i32 as u8 as u32) << 16);
        pub_.send(&seq.to_le_bytes()[..], zmq::SNDMORE).unwrap();
        pub_.send(&packed.to_le_bytes()[..], 0).unwrap();
        thread::sleep(Duration::from_millis(16));
    }
}
```

The 300 ms sleep is the simplest fix for the slow-joiner problem.
For one-shot publishers, a more robust version waits for
`ZMQ_EVENT_HANDSHAKE_SUCCEEDED` on a socket monitor before sending.

## Glitch system

Each slot has a small pool of *glitches* (default 1). Players spend
one by chording a 4-button combo on their own controller. A
triggered glitch lasts 15 seconds on its victims, and the proxy
drops the triggering frame so chording doesn't also steer your car.

| combo                       | effect on every other slot |
|---                          |---|
| D-pad U + D + L + R         | inverts the stick X axis |
| C-up + C-left + C-right     | swaps A and B |
| L + R triggers              | drops ~98% of frames (controls feel laggy) |
| D-pad U + C-down            | only the triggerer's paired neighbor is afflicted (see below); that slot's inputs are replaced by the triggerer's |

"Every other slot" means every other *plugged-in* player. Unplugged
players can't trigger glitches and can't be hit by them; a combo
with nobody to hit does nothing and doesn't spend a glitch.

The mirror neighbor follows the emulator ports in play, so it pairs
whoever actually faces each other in the game. Sort the occupied
ports, then:

| ports in play | pairing |
|---|---|
| 4 | 1st↔2nd, 3rd↔4th (ports 1↔2 and 3↔4) |
| 3 | a ring: each port's neighbor is the next one (1→2→3→1) |
| 2 | the two pair with each other, whichever ports they are |
| 1 | no neighbor |

Admins can trigger, clear, or adjust glitch counts from the `/admin`
web UI without spending from the pool. An admin-issued trigger only
affects the slot the admin chose; the "every other slot" behaviour
is specific to player-chord triggers. Admin triggers on an unplugged
player are refused.

## Port routing

A *player* is the front socket a team publishes to; a *port* is the
emulator's controller port. By default player N is on port N, but an
admin can plug any player into any port (or unplug them) live, from
`/admin/ports`, without the team changing anything on their side.

- Two players can't share a port. Plugging into a taken port unplugs
  whoever was there.
- An unplugged player's input reaches no port, but still shows up on
  the visualizer with an UNPLUGGED badge.
- When a port changes hands, it gets one neutral frame so nothing
  stays held from the player who left.
- Glitch pools, glitches and admin overrides belong to the player and
  follow them to whichever port they're on.
- Routing survives `RESET`. Set a starting layout with
  `--route 2,0,-,1` (player N → port, `-` = unplugged).

On `/admin/ports`, drag a plug into a port, or drag it off the
console to unplug it. Without a mouse: Tab to a plug, then `1`–`4` to
plug it in or Backspace to unplug. Or click a plug, then click a port.

Plug in every port you might route to (`plugged_0..3=1`), or a player
can end up on a port the game doesn't see.

## Build

You need a Rust toolchain that supports edition 2024 (1.85+) and
libzmq at build time. The `zmq` crate links it statically, so
nothing else is needed at runtime.

```sh
# macOS
brew install zeromq

# Debian/Ubuntu
sudo apt install libzmq3-dev pkg-config
```

```sh
cargo build --release   # target/release/{libmupen64plus_input_zmq.dylib, mupen64-input-zmq-proxy, mupen64-input-zmq-visualizer}
cargo build             # debug
cargo clean
```

`plugin/build.rs` stamps the dylib's macOS install name to the bare
filename `mupen64plus-input-zmq.dylib` at link time, which is what
Mupen64Plus's plugin loader looks for.

## Run

```sh
# 1. proxy
./target/release/mupen64-input-zmq-proxy \
    --front-base tcp://0.0.0.0:5550 \
    --capture    ipc:///tmp/mupen64-input-capture.sock

# 2. visualizer (HTTP+WS on :8080)
./target/release/mupen64-input-zmq-visualizer

# 3a. emulator + plugin, 1 player
mupen64plus --set Input-ZMQ[mode]=connect \
            --input ./target/release/libmupen64plus_input_zmq.dylib \
            rom.z64

# 3b. emulator + plugin, 4 players (also what you want for port routing)
mupen64plus --set Input-ZMQ[mode]=connect \
            --set Input-ZMQ[plugged_0]=1 \
            --set Input-ZMQ[plugged_1]=1 \
            --set Input-ZMQ[plugged_2]=1 \
            --set Input-ZMQ[plugged_3]=1 \
            --input ./target/release/libmupen64plus_input_zmq.dylib \
            rom.z64
```

Clients publish events via a PUB socket to `tcp://host:5550..5553`,
one port per slot.

`--front-base` derives contiguous ports (`:PORT + slot`), so knowing
P1 also tells a client where P2..P4 live. To make each slot's port
unguessable, replace `--front-base` with four `--front N=EP` flags —
one per slot, mutually exclusive with `--front-base`:

```sh
./target/release/mupen64-input-zmq-proxy \
    --front 0=tcp://0.0.0.0:6461 \
    --front 1=tcp://0.0.0.0:41982 \
    --front 2=tcp://0.0.0.0:9017 \
    --front 3=tcp://0.0.0.0:55403 \
    --capture ipc:///tmp/mupen64-input-capture.sock
```

## Bind vs connect mode

The plugin's per-controller SUB sockets can either bind the configured
endpoints themselves, or connect to endpoints bound by someone else.
Both are valid ZMQ topologies; the choice depends on what you want
in front of the plugin.

In **bind mode**, the plugin owns the endpoints. Clients PUB-connect
to it directly. This is the simplest setup, useful for hacking on
one controller from one script. There is no fan-out, no admin
override, no capture port.

In **connect mode**, the plugin connects out to endpoints bound by
the proxy. The proxy is then the visible address for clients and
provides everything the bind-mode setup doesn't: fan-out (multiple
publishers per slot), an admin-override path, the glitch system,
and the capture port that the visualizer subscribes to. This is the
mode you want for anything beyond a single-script experiment.

Set the mode in `mupen64plus.cfg` (see Configuration) or on the
command line with `--set Input-ZMQ[mode]=connect`.

## Configuration

On first run the plugin writes defaults to `mupen64plus.cfg`:

- macOS: `~/Library/Application Support/Mupen64Plus/mupen64plus.cfg`
- Linux: `~/.config/mupen64plus/mupen64plus.cfg`

```ini
[Input-ZMQ]
mode                   = "connect"   # or "bind"
endpoint_0..3          = "ipc:///tmp/mupen64-input-N.sock"
plugged_0..3           = 1
disconnect_timeout_ms  = 250
axis_max               = 80
```

CLI override: `mupen64plus --set Input-ZMQ[mode]=connect ...`.

## Visualizer

| path            | what |
|---              |---|
| `/`             | 2x2 overview of all four controllers |
| `/p/1..4`       | per-player page with event log and stats |
| `/admin`        | basic-auth overview: live state, keyboard override for any player, glitch reset |
| `/admin/p/1..4` | per-player admin: keyboard override toggle, glitch +/-, click-to-trigger glitches |
| `/admin/ports`  | drag players' cables into an N64 to choose who's on which emulator port |

Env vars:

```
MUPEN64_INPUT_ZMQ_HOST           default: 0.0.0.0
MUPEN64_INPUT_ZMQ_PORT           default: 8080
MUPEN64_INPUT_ZMQ_CAPTURE        ipc://... or tcp://...
MUPEN64_INPUT_ZMQ_ADMIN_CTRL     ipc://... or tcp://...
MUPEN64_INPUT_ZMQ_ADMIN_STATE    ipc://... or tcp://...
MUPEN64_INPUT_ZMQ_ADMIN_IN_BASE  ipc://... (one socket per slot, `-N.sock` appended)
MUPEN64_INPUT_ZMQ_ADMIN_USER     default: admin
MUPEN64_INPUT_ZMQ_ADMIN_PASS     default: admin
```

On `/admin`, overrides are per-player toggles and several can be on at
once. Your keyboard controls one of them, the focused player (bright
outline, KEYBOARD label); the others you hold get neutral input, so
they stand still. Closing the tab releases everyone. If another admin
tab grabs a player you hold, it takes over and your tile switches to
OVERRIDDEN ELSEWHERE. Restarting the visualizer releases any override
left over from before.

| key          | does |
|---           |---|
| `1`–`4`      | focus that player (turns its override on) |
| click a tile | same as `1`–`4` |
| Esc          | release the focused player |
| Shift+Esc    | release every player you hold |

Admin keymap for the focused player:

| key           | N64 |
|---            |---|
| WASD          | analog stick |
| Shift + WASD  | D-pad |
| IJKL          | C-buttons |
| N             | A |
| H             | B |
| Z             | Z trigger |
| `[` / `]`     | L / R triggers |
| Enter         | Start |

## Test

```sh
cargo test
```

## License

GPL-2.0-or-later.
