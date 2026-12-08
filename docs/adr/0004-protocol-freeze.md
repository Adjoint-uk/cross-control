# ADR 0004 — Protocol freeze and version negotiation for 1.0

**Status:** Proposed (to be accepted before `1.0.0`)
**Date:** 2026-12-04

## Context

cross-control machines must run compatible versions to talk to each other. Today that is managed by asking users to upgrade every machine together, which is acceptable before 1.0 but not after: a 1.0 SemVer promise has to include the wire protocol, or upgrading one laptop breaks the whole desk.

What exists today ([docs/protocol.md](../protocol.md)):

- `Hello` and `Welcome` carry a `ProtocolVersion { major, minor }`, currently **0.3**. The daemon refuses a peer only when the **major** version differs.
- The major version has always been 0, and every minor bump so far (0.2: multi-monitor `DisplayLayout`; 0.3: `exit_edges`, edge-relative positions, `EnterReject`) changed the encoding of existing messages. So two peers on 0.2 and 0.3 pass the version check and then fail, or misbehave, when decoding.
- The ALPN identifier is a fixed `cross-control/0.1`, so it plays no part in compatibility.
- Messages are bincode v2, framed with a 4-byte length prefix and capped at 1 MiB. bincode encodes enum variants by index, and a decoder fails on an index it does not know. New variants are appended last (as `EnterReject` was) so old indices stay valid, but an old peer still cannot skip a message it does not understand.
- bincode is unmaintained; it is kept as a recorded exception (see CHANGELOG 0.2.0, *dependency advisories*) because decoding is bounded and fuzzed.

## Decision

**At 1.0 the wire protocol is frozen as version 1.0, and later changes follow rules that keep 1.x peers interoperable.** Until then, the check is tightened so that mismatches fail clearly.

### Before 1.0

1. While `major` is 0, peers must match **major and minor** exactly. A mismatch is refused at the handshake with an error naming both versions and the peer, instead of failing later in decoding.
2. Users are told in the README and release notes that every machine must be upgraded together.

### The 1.0 freeze

3. **Choose the codec before freezing.** Either pin bincode 2 with golden encodings checked in, or move to a maintained format with a stable spec (for example postcard). The freeze locks whatever is chosen.
4. **Golden test vectors.** Every message type has a checked-in encoding; a test fails if the encoding changes. The existing fuzz targets keep running against the frozen decoder.
5. **ALPN carries the major version** (`cross-control/1`), so a future 2.x is rejected by TLS before any application data.

### Rules for 1.x

6. **Minor versions only add.** A new message is a new enum variant appended last; a new field goes in a new message or a new variant, never into an existing one.
7. **Unknown messages are skipped, not fatal.** The length prefix already delimits each message, so a decoder that sees an unknown variant index discards that frame and continues. This needs a small change to the decoder (decode the variant index first) and is part of the freeze.
8. **Negotiate down.** `Hello` sends the sender's version; `Welcome` replies with its own. Each side uses only features of `min(local, remote)`. A feature that needs both sides (as `EnterReject` does) is enabled only when the negotiated minor version has it.
9. **Major bumps are rare and loud.** A 2.0 is a breaking change, announced with a release that can speak both versions for at least one minor series.

## Consequences

### Positive

- Machines on 1.x versions keep working together, so users can upgrade one machine at a time.
- Version problems surface at the handshake, with a clear message, rather than as decoding errors.
- The codec question is settled once, rather than lingering as a dependency exception.

### Negative

- Every protocol change after 1.0 needs more care: no changing existing messages, and feature gating by negotiated version.
- Skipping unknown messages means an old peer silently ignores new features. Features that matter for correctness must be gated by version, not left to be ignored.
- A codec change before 1.0 is one more breaking release.

## Alternatives considered

- **Keep major-only checking and rely on users upgrading together.** Simple, but it cannot support a 1.0 promise, and it already allows confusing failures between 0.x minors.
- **Self-describing encoding (protobuf, CBOR) with optional fields.** Makes additive change easier, at the cost of a larger codec and schema tooling. Worth weighing in step 3; the rules above work with either choice.
- **Negotiate a feature list instead of a version.** More flexible, but more state to test. A single minor version is enough for the expected rate of change.

## Follow-up work

- Exact-match check while `major == 0` (small change in `session.rs` `verify_version`). *Done for 0.5.0: refused peers are told our version in the close reason and listed by `status` and `doctor`.*
- Codec decision, golden vectors, skippable unknown variants, ALPN change: one issue each, under the `v1.0.0` milestone.
