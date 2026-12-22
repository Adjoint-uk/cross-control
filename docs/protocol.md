# Protocol Specification

## Transport

cross-control uses QUIC (RFC 9000) via the quinn library. All connections use TLS 1.3 with self-signed certificates. Certificate trust is established via SHA-256 fingerprint pinning (trust-on-first-use).

Default port: **24800** (UDP). ALPN: `cross-control/0.1`.

## Wire Format

Each message is framed as:

```
[4 bytes: payload length (big-endian u32)][payload: bincode v2 encoded]
```

Maximum message size: 1 MiB (1,048,576 bytes), `MAX_MESSAGE_SIZE` in `crates/cross-control-protocol/src/wire.rs`. A frame whose length prefix is larger is rejected before it is read, and the decoder refuses any string or list that claims more than this budget.

### Message envelope

`crates/cross-control-types/src/message.rs` defines a top-level `Message` enum with three variants: `Control(ControlMessage)`, `Input(InputMessage)` and `Clipboard(ClipboardMessage)`. The daemon does **not** wrap frames in it. Each stream carries one type directly, with no envelope tag:

- the control stream carries `ControlMessage` frames only, and clipboard traffic travels as `ControlMessage::Clipboard(ClipboardMessage)`;
- the input stream carries `InputMessage` frames only.

A second implementation should follow the per-stream types above, not the `Message` envelope (it is used only by the wire-format tests today).

## QUIC Streams

| Stream | Direction | Purpose |
|--------|-----------|---------|
| Control (stream 0) | Bidirectional | Handshake, device registration, screen geometry, Enter/Leave, keepalive, clipboard |
| Input | Unidirectional (controller -> controlled) | Real-time EventBatch messages |

## Connection Lifecycle

1. **Discovery**: Peer found via mDNS or static configuration
2. **Connect**: QUIC connection with TLS 1.3
3. **Handshake**: `Hello` / `Welcome` exchange on stream 0
4. **Device registration**: `DeviceAnnounce` for each input device
5. **Active session**: Barrier crossings trigger `Enter`/`EnterAck`/`Leave`
6. **Input forwarding**: `EventBatch` messages on unidirectional streams
7. **Clipboard sync**: `Offer`/`Request`/`Data`, wrapped in `ControlMessage::Clipboard` on the control stream. The controller offers its clipboard after `EnterAck`; the controlled machine offers its own after `Leave`, if something was copied there meanwhile
8. **Disconnect**: `Bye` message for graceful shutdown

## Message Types

### Control Messages

- `Hello { version, machine_id, name, layout }` - Initial handshake
- `Welcome { version, machine_id, name, layout }` - Handshake response
- `DeviceAnnounce(DeviceInfo)` - New input device available
- `DeviceGone { device_id }` - Device removed
- `ScreenUpdate(DisplayLayout)` - Display layout changed (monitor added/removed)
- `Enter { edge, position, exit_edges }` - Cursor crossing to remote; `position` is pixels from the edge's start, `exit_edges` the sender's edges that lead back
- `EnterAck` - Remote ready to receive input
- `EnterReject` - Remote refuses the hand-off (it is already controlling or controlled, or lost a simultaneous hand-off tie-break)
- `Leave { edge, position }` - Cursor returning to local
- `Ping { seq }` / `Pong { seq }` - Application-level liveness probe and latency measurement (see [Liveness and timeouts](#liveness-and-timeouts))
- `Clipboard(ClipboardMessage)` - Clipboard traffic (below)
- `Bye` - Graceful disconnect

### Input Messages

- `InputMessage { device_id, timestamp_us, events: Vec<InputEvent> }` - Batched input events

### Clipboard Messages

- `Offer { formats, size_hint }` - Clipboard content available; `size_hint` is a hint only, and 0 means unknown
- `Request { format }` - Request content in specific format
- `Data(ClipboardContent)` - Clipboard payload: a `ClipboardFormat` plus the raw bytes

Clipboard formats (`ClipboardFormat` in `crates/cross-control-types/src/clipboard.rs`):

| Format | Content |
|--------|---------|
| `PlainText` | UTF-8 text |
| `Html` | HTML content |
| `Png` | PNG image data |

A receiver may send several `Request`s for one `Offer`. It asks for `PlainText` and then `Html` when both are offered, and puts both on its clipboard, so the text can be pasted into applications that don't take HTML. `Png` is requested only when there is no `PlainText`: an image offered with text is a picture of it.

Clipboard content is sent in a single message, so one payload must fit in one frame. The cap is `MAX_CLIPBOARD_SIZE` in `crates/cross-control-daemon/src/config.rs`: the frame limit minus 4096 bytes for the message envelope, so 1,048,576 - 4,096 = 1,044,480 bytes. The configured `clipboard.max_size` is clamped to it (`effective_max_size`). A sender does not send content larger than its limit, and a receiver discards `Data` larger than its limit.

## Liveness and timeouts

Liveness is checked at two layers. The constants are named so you can grep them.

| Constant | Value | File | Meaning |
|----------|-------|------|---------|
| `KEEP_ALIVE_INTERVAL` | 1 s | `crates/cross-control-protocol/src/transport.rs` | A quiet QUIC connection sends a keep-alive (QUIC PING frame) this often |
| `IDLE_TIMEOUT` | 4 s | `crates/cross-control-protocol/src/transport.rs` | A connection that receives nothing from the peer for this long is closed. QUIC uses the smaller of the two sides' values |
| `STATUS_INTERVAL` | 2 s | `crates/cross-control-daemon/src/daemon.rs` | The daemon sends a `Ping` to each peer this often (the peer answers `Pong` with the same `seq`) |
| `PEER_SILENCE_TIMEOUT` | 6 s | `crates/cross-control-daemon/src/daemon.rs` | A peer with no message received for this long is dropped, even if its QUIC connection is still up |
| `ENTER_TIMEOUT` | 3 s | `crates/cross-control-daemon/src/daemon.rs` | After sending `Enter`, how long to wait for `EnterAck` before abandoning the hand-off |

A peer that vanishes from the network is normally caught first by `IDLE_TIMEOUT`; `PEER_SILENCE_TIMEOUT` catches a peer whose transport is alive but whose daemon has stopped answering.

## Session states

Each peer session is in one `SessionState` (`crates/cross-control-daemon/src/state.rs`):

- `Connected` - connected, handshake not started
- `HelloSent` - `Hello` sent, waiting for `Welcome`
- `Idle` - handshake complete, no input being forwarded
- `PendingEnter` - `Enter` sent, waiting for `EnterAck` or `EnterReject`
- `Controlling` - this machine is sending input to the peer
- `Controlled` - this machine is receiving input from the peer
- `Disconnecting` - closing gracefully

Transitions:

- **Handshake:** the dialer goes `Connected` -> `HelloSent` (sends `Hello`) -> `Idle` (receives a matching `Welcome`). The responder goes `Connected` -> `Idle` when it sends `Welcome`.
- **Starting a hand-off:** only from `Idle` (`SessionState::can_enter_controlling`). The sender opens the input stream, sends `Enter` and moves to `PendingEnter`.
  - `EnterAck` -> `Controlling`. An `EnterAck` that arrives when no `Enter` is pending is answered with `Leave`.
  - `EnterReject`, or no answer within `ENTER_TIMEOUT` -> back to `Idle`. A late `EnterAck` after a timeout is treated as unsolicited.
- **Accepting a hand-off:** only from `Idle` (`SessionState::can_enter_controlled`). The receiver sends `EnterAck` and moves to `Controlled`. In any other state it answers `EnterReject`. The daemon applies the same rule across all peers: a machine that is already controlling, controlled or waiting on an `Enter` with any peer rejects a new one.
  - If both machines send `Enter` at once, the machine with the lower `MachineId` keeps its hand-off and rejects the other's; the other cancels its own and accepts.
- **Ending a hand-off:** `Leave` (sent or received) moves `Controlling` or `Controlled` back to `Idle`. If sending input fails while controlling, the daemon gives control back and the session resets to `Idle`.
- **Closing:** `Bye` (sent or received), or a dropped connection, ends the session; a graceful local disconnect passes through `Disconnecting`.

## Discovery advertisement

When `daemon.discovery` is on (the default can be turned off for networks that block multicast), each machine advertises itself as a DNS-SD service (`crates/cross-control-discovery/src/mdns.rs`):

- Service type: `_cross-control._udp.local.` (UDP, because QUIC is the only transport)
- Port: the machine's QUIC listen port
- Host name: the machine name, sanitised, under `.local.`

TXT records:

| Key | Value |
|-----|-------|
| `id` | `MachineId` as a UUID string |
| `fp` | TLS certificate SHA-256 fingerprint, lowercase hex |
| `name` | Human-readable machine name |
| `proto` | Protocol version |

`id` and `fp` are hints the daemon can use before it opens a QUIC connection. TXT records are not authenticated, so discovery only finds addresses: the TLS certificate presented on connect is checked against the fingerprint trusted for that name, and the `Hello`/`Welcome` exchange still checks the protocol version ([Version Negotiation](#version-negotiation)). Treat `proto` as informational, not as a replacement for that check.

## Version Negotiation

The `Hello`/`Welcome` exchange includes a `ProtocolVersion { major, minor }`.

Before 1.0 the major version is 0, and every minor bump (0.2, 0.3) has changed the wire format, so 0.x peers must match **exactly**, major and minor. A responder that receives a `Hello` with another version does not answer: it closes the connection with the reason `protocol version mismatch; peer speaks <its version>`, so the dialing side can report both versions. A dialer that receives a `Welcome` with another version closes the same way. Both sides log the refusal, and `cross-control status` and `doctor` list the refused peer. (Up to 0.4.0 only the major version was compared, so mismatched peers connected and then failed to decode each other's messages.) **Upgrade every machine together.** [ADR 0004](adr/0004-protocol-freeze.md) records how this becomes real negotiation at 1.0, where the major version alone decides.

Current version: **0.3** (0.2 added `DisplayLayout`; 0.3 added `exit_edges`, edge-relative positions and `EnterReject`).
