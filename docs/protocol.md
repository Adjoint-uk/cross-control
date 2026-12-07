# Protocol Specification

## Transport

cross-control uses QUIC (RFC 9000) via the quinn library. All connections use TLS 1.3 with self-signed certificates. Certificate trust is established via SHA-256 fingerprint pinning (trust-on-first-use).

Default port: **24800** (UDP). ALPN: `cross-control/0.1`.

## Wire Format

Each message is framed as:

```
[4 bytes: payload length (big-endian u32)][payload: bincode v2 encoded]
```

Maximum message size: 1 MiB (1,048,576 bytes).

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
7. **Clipboard sync**: `Offer`/`Request`/`Data`, wrapped in `ControlMessage::Clipboard` on the control stream, on each machine switch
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
- `Ping { seq }` / `Pong { seq }` - Keepalive
- `Clipboard(ClipboardMessage)` - Clipboard traffic (below)
- `Bye` - Graceful disconnect

### Input Messages

- `InputMessage { device_id, timestamp_us, events: Vec<InputEvent> }` - Batched input events

### Clipboard Messages

- `Offer { formats, size_hint }` - Clipboard content available
- `Request { format }` - Request content in specific format
- `Data(ClipboardContent)` - Clipboard payload

## Version Negotiation

The `Hello`/`Welcome` exchange includes a `ProtocolVersion { major, minor }`.

Before 1.0 the major version is 0, and every minor bump (0.2, 0.3) has changed the wire format, so 0.x peers must match **exactly**, major and minor. A responder that receives a `Hello` with another version does not answer: it closes the connection with the reason `protocol version mismatch; peer speaks <its version>`, so the dialing side can report both versions. A dialer that receives a `Welcome` with another version closes the same way. Both sides log the refusal, and `cross-control status` and `doctor` list the refused peer. (Up to 0.4.0 only the major version was compared, so mismatched peers connected and then failed to decode each other's messages.) **Upgrade every machine together.** [ADR 0004](adr/0004-protocol-freeze.md) records how this becomes real negotiation at 1.0, where the major version alone decides.

Current version: **0.3** (0.2 added `DisplayLayout`; 0.3 added `exit_edges`, edge-relative positions and `EnterReject`).
