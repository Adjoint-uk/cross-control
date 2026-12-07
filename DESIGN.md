# cross-control Design & Direction

The road from `0.1.0-alpha.1` to `1.0.0` — *why* the project exists, *what
"done" means* at each milestone, and the architectural decisions behind it.

> **The live task list is [GitHub Issues](https://github.com/Adjoint-uk/cross-control/issues), grouped by [milestone](https://github.com/Adjoint-uk/cross-control/milestones).** This document is the narrative, not a checklist — it does not track status, so it can't go stale. Issues are the checkboxes; this is the story. The competitive reasoning lives in [`docs/research-kvm-landscape.md`](docs/research-kvm-landscape.md); the decisions in [`docs/adr/`](docs/adr/).

## Where we already are (audit, 2026-12-07, at 0.4.0)

Four releases are out (`0.1.0-alpha.1`, `0.2.0`, `0.3.0`, `0.4.0`). Linux is the main platform; Windows and macOS are previews tested end to end on CI runners, not yet on physical machines.

- **218 tests passing** on Linux (`cargo test --workspace`), 2 ignored (need a display or multicast). Clippy clean under `-D warnings`, `cargo fmt` clean. CI builds and tests Linux, Windows and macOS, checks MSRV 1.89 and `cargo-deny`, and fuzzes the wire decoder weekly.
- **`cross-control-types`** (~1.2k LOC) — events, devices, display layouts, protocol messages (version 0.3).
- **`cross-control-protocol`** (~1.6k LOC) — QUIC (quinn) with mutual TLS 1.3, fingerprint verification, length-prefixed bincode v2 framing, control and input streams.
- **`cross-control-input`** (~4.6k LOC) — Linux (evdev/uinput), Windows (low-level hooks/`SendInput`), macOS (Quartz event tap/`CGEventPost`), headless `none`, and `mock`.
- **`cross-control-daemon`** (~7.2k LOC) — handshake, edge crossing with multi-monitor and multi-hop adjacency, `EnterReject` tie-breaks, hotkey release, device mirroring, clipboard hand-off, trust store, redialer with backoff, local control socket.
- **`cross-control-discovery`** (~0.8k LOC) — mDNS (fingerprint in TXT records), static peers, and an aggregator that dedupes by machine id.
- **`cross-control-clipboard`** (~0.5k LOC) — text, HTML and PNG over `arboard` (Wayland data-control, falling back to X11), polled, with a per-hand-off size cap.
- **`cross-control-cli`** (~3k LOC) — `start`, `stop`, `status`, `doctor`, `identity`, `config check`, `pair`, `trust`, `service`, `generate-cert`; `--json` and stable exit codes throughout.
- **`cross-control-certgen`** (125 LOC) — self-signed certificates and SHA-256 fingerprints.
- **`cross-control-tui-test`** (~0.9k LOC) — TUI harness for watching a session by eye.
- **Distribution** — install scripts, signed release archives for five targets, Homebrew and Scoop (tap and bucket in this repository), and `.deb` and `.rpm` for x86_64 and ARM64. Ansible role and PowerShell module for fleets.

**Shipped in 0.4.0:** dead peers detected within seconds with input given back at once, and mDNS peers redialled ([#10](https://github.com/Adjoint-uk/cross-control/issues/10)); native Wayland clipboard; Linux cursor sync on X11, with a pointer warp on Wayland; and the package managers above.

**Known gaps** going into 0.5.0-beta: no physical two-machine sign-off yet ([#1](https://github.com/Adjoint-uk/cross-control/issues/1), [#3](https://github.com/Adjoint-uk/cross-control/issues/3)) and no demo recording ([#4](https://github.com/Adjoint-uk/cross-control/issues/4)); Linux edge detection on Wayland still uses raw deltas, so crossings can be a little early or late (see [ADR 0003](docs/adr/0003-linux-input-evdev-uinput.md)); GNOME and KDE clipboard untested. Peers on different 0.x protocol versions are refused at the handshake from 0.5.0 ([ADR 0004](docs/adr/0004-protocol-freeze.md)).

---

## The milestones — what "done" means at each

### Phase 1 — "It actually works on two real machines" → `v0.2.0-alpha`

Two Linux laptops on the same LAN find each other automatically, pair on first contact, and the cursor crosses between them. Recorded as asciinema, linked from the README. *Shipped in code by 0.2.0;* the real-hardware bring-up and demo recording are still open and are part of 0.5.0-beta.

### Phase 2 — "It's pleasant" → `0.4.0` / `0.5.0-beta`

A developer can install it, follow `docs/setup-guide.md`, and use it as a daily driver between two Linux machines without paper cuts. Clipboard, multi-monitor, TOML layouts, a systemd user service and a `status` with peers and latency shipped in 0.2.0. 0.4.0 was the reliability release: dead peers detected in seconds with input given back at once, mDNS peers redialled, native Wayland clipboard, and accurate Linux edge crossing on X11. 0.5.0-beta adds the physical two-machine sign-off, clear refusal of mismatched protocol versions, and an AUR package. 0-RTT resume is deferred until measurements show the full handshake is too slow.

### Phase 3 — "It's portable" → `v0.9.0`

Linux ↔ Windows works end-to-end. *Shipped as previews:* Windows (hooks/`SendInput`, 0.2.0) and macOS (event tap/`CGEventPost`, 0.3.0), all three in CI, `cargo deny`, and release archives with signed provenance. *Shipped in 0.4.0:* Homebrew, Scoop, `.deb` and `.rpm`. *Next:* AUR (0.5.0), Flatpak, code signing for Windows and macOS, and validation on physical machines.

### Phase 4 — "It's v1.0" → `1.0.0`

The wire protocol is frozen with version negotiation, the security model is documented, and the project can make a SemVer commitment. Fuzzing on the protocol decoder, a verified 3-machine star topology, a project website, and an announcement plan.

**ADRs:** [0001](docs/adr/0001-quic-transport.md) QUIC-only transport (accepted) · [0002](docs/adr/0002-tofu-pairing.md) TOFU cert pinning, no CA (accepted) · [0003](docs/adr/0003-linux-input-evdev-uinput.md) Linux input through evdev/uinput, not the display server (accepted) · [0004](docs/adr/0004-protocol-freeze.md) protocol freeze and version negotiation (proposed).

---

## Beyond v1.0 — speculative

Recorded so they don't get lost. Each becomes an ADR before any code lands.

- **Clinical positioning** — radiotherapy workstation use case (see research doc § *Hardware KVM-over-IP*). Permissive license + Rust + always-on TLS is the angle. Requires hardening, audit, possibly a paid support tier.
- **wlroots-enhanced backend** — integrate wlroots input-method protocols where available for richer per-compositor support.
- **File drag-and-drop** between machines, building on the clipboard infrastructure.
- **Touch and tablet event** forwarding (Wacom, etc.).
- **Mesh topology** — beyond star, peer-to-peer routing for large desk setups.
