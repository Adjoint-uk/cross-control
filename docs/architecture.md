# Architecture

## Overview

cross-control is a virtual KVM that shares keyboard and mouse input across machines connected on the same network. It uses QUIC for transport, bincode v2 for serialisation, and platform-specific backends for input capture/emulation.

## Workspace Structure

```
cross-control/
  crates/
    cross-control-types/       # Shared types (leaf crate, no platform code)
    cross-control-protocol/    # QUIC transport, wire format, messages
    cross-control-input/       # Platform-abstracted capture + emulation
    cross-control-clipboard/   # Clipboard sync
    cross-control-discovery/   # mDNS/DNS-SD zero-config
    cross-control-daemon/      # Core state machine, event routing, IPC
    cross-control-cli/         # User-facing binary
    cross-control-certgen/     # TLS certificate generation
    cross-control-tui-test/    # TUI harness for watching a session by eye (not shipped)
```

## Dependency Graph

```
types <- protocol <- daemon <- cli
types <- input    <- daemon
types <- clipboard <- daemon
types <- discovery <- daemon
         certgen  <- cli
```

## Data Flow

1. Physical input is captured by the `InputCapture` backend (see [Platform backends](#platform-backends))
2. The daemon tracks where the cursor is (see [Cursor tracking](#cursor-tracking)). When it reaches an edge that has a neighbour configured, the daemon sends an `Enter` control message
3. The remote daemon acknowledges with `EnterAck`
4. Input events are serialised with bincode v2 and sent over a QUIC unidirectional stream
5. The remote `InputEmulation` backend creates virtual devices and injects events
6. When the cursor returns, a `Leave` message closes the input stream

## Protocol

See `docs/protocol.md` for the full protocol specification.

## Platform Backends

| Platform | Capture | Emulation | Clipboard |
|----------|---------|-----------|-----------|
| Linux (X11 and Wayland) | evdev device grab | uinput virtual devices | arboard (Wayland data-control, falling back to X11/XWayland) |
| Windows (preview) | low-level keyboard and mouse hooks (`WH_KEYBOARD_LL`, `WH_MOUSE_LL`) | `SendInput` | arboard |
| macOS (preview) | Quartz event tap | `CGEventPost` | arboard |
| Any (`backend = "none"`) | none: headless, for CI and smoke tests | none | as above, or off |

The Linux backend works below the display server, so it is the same under X11
and every Wayland compositor; there are no compositor-specific (wlroots,
libei, portal) backends. That is a deliberate choice, recorded in
[ADR 0003](adr/0003-linux-input-evdev-uinput.md). A `mock` backend exists for
tests.

## Cursor tracking

Edge crossing needs to know where the cursor is.

- **Windows and macOS** report the real cursor position (`MouseMoveAbsolute`),
  so crossings happen exactly at the edge.
- **Linux** keeps a virtual cursor and keeps it in step with the real pointer
  where it can (`InputEmulation::pointer_position` / `warp_pointer`):
  - **X11:** the daemon reads the real pointer (`QueryPointer`) on every move,
    so acceleration is accounted for, and warps it (`WarpPointer`) on entry,
    return and hotkey release.
  - **Wayland, or no X server:** the pointer can't be read, so edge detection
    sums raw evdev deltas, which are before acceleration and can drift. The
    pointer is still warped on each crossing through a uinput absolute device.
  - A real pointer outside the configured desktop means the layout doesn't
    match the display; it is ignored (with a warning) in favour of deltas.
  Screen size comes from `daemon.screen_width`/`screen_height` or `[[monitors]]`.

## Trust and connection lifecycle

Every connection is mutual TLS 1.3 over QUIC ([ADR 0001](adr/0001-quic-transport.md)).
A peer is accepted only if its certificate fingerprint is trusted for the name
it announces, through `pair`, `trust add`, `known_peers` or a pinned
`fingerprint` ([ADR 0002](adr/0002-tofu-pairing.md)).

QUIC keep-alives (1 s) and a short idle timeout (4 s), plus a deadline on
`Pong` replies, mean a peer that sleeps, crashes or drops off the network is
noticed within a few seconds. The session is dropped and any grabbed input is
given back to the local machine at once.

A redialer retries peers with backoff (up to once a minute) until a session
exists, and again whenever it drops. It covers peers with a configured
`address` and peers found by mDNS, until discovery reports them gone. There is
no 0-RTT resume: each reconnect is a full handshake.

## Local control

The CLI talks to a running daemon over a local control socket (`status`,
`stop`). Every command takes `--json`; see [automation](automation.md).
