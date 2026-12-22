# Security model

What cross-control protects, against whom, and where it stops. This page is a
map of the existing decisions and code, not a new decision: every claim names
the ADR or source file it comes from, and anything the code does not yet do is
listed under [Known gaps](#known-gaps). To report a vulnerability, see
[SECURITY.md](../SECURITY.md).

Sources: [ADR 0001](adr/0001-quic-transport.md) (transport),
[ADR 0002](adr/0002-tofu-pairing.md) (trust and pairing, including its
2026-11 amendment), [ADR 0003](adr/0003-linux-input-evdev-uinput.md) (Linux
input).

## Assets

| Asset | Where it lives | Why it matters |
|---|---|---|
| Keystrokes and pointer events | Captured on the controlled-from machine, sent over QUIC, injected on the other (ADR 0003) | Passwords are keystrokes. A peer that can inject input can act as the user. |
| Clipboard content (text, HTML, images) | Synced between trusted peers when `clipboard.enabled` (`crates/cross-control-daemon/src/config.rs`) | Often holds secrets and private data. |
| Machine identity | Self-signed certificate and private key, plus a machine-id, in the config directory (ADR 0002, "File and config locations"; `crates/cross-control-daemon/src/setup.rs`) | Whoever holds the key can be the machine to every peer that pinned it. |
| Trust store | `[[screens]] fingerprint` entries in `config.toml` and the `known_peers` file (ADR 0002 amendment; `crates/cross-control-daemon/src/trust.rs`) | Adding an entry authorises that peer to inject input. |

## Trust boundaries

1. **Network between machines.** Untrusted. All traffic is QUIC with TLS 1.3
   (ADR 0001); there is no plaintext path and no TCP fallback.
2. **Peer daemon.** Trusted only after mutual authentication and a trust-store
   match on `(name, certificate fingerprint)` (ADR 0002 amendment). A trusted
   peer is trusted fully: it can inject input and set the clipboard.
3. **Local machine.** Trusted. The model does not defend against a compromised
   host, or other processes of the same user (ADR 0002 table; ADR 0003).
4. **Local control channel.** A Unix socket or Windows named pipe used by the
   CLI. See [Local permissions](#local-permissions).
5. **mDNS on the LAN.** Untrusted. Adverts are hints and never establish
   trust (ADR 0002 amendment, point 5; `SECURITY.md`).

## Transport

- QUIC via `quinn`, TLS 1.3 via `rustls` with the `ring` provider
  (ADR 0001; `crates/cross-control-protocol/src/tls.rs`). ADR 0001 says no code
  path produces an unencrypted session.
- **Mutual TLS.** The server requires a client certificate
  (`client_auth_mandatory` returns `true`) and both sides verify the peer's
  handshake signature against the presented certificate, so a peer must hold
  the private key behind the certificate it shows (ADR 0002 amendment, point
  1; `tls.rs`). Replaying someone's public certificate does not pass.
- **Trust is decided above TLS.** The TLS layer accepts any self-signed
  certificate that proves key possession (`PeerCertVerifier::verify_client_cert`
  returns success for any certificate). The daemon then checks the fingerprint
  and the name from `Hello`/`Welcome` against its trust store, and the responder
  decides before sending anything back (ADR 0002 amendment, points 2-3;
  `tls.rs`, `crates/cross-control-daemon/src/trust.rs`).
- **Outbound pinning.** When the trust store has a fingerprint for the peer,
  the client refuses a certificate that hashes to anything else
  (`client_config_pinned`, `tls.rs`; ADR 0002 "Enforcement").
- **Identity binding.** A trusted name with a different fingerprint is
  refused, a trusted fingerprint cannot claim another name, and a second
  session claiming an existing peer's `MachineId` with a different certificate
  is dropped (ADR 0002 amendment, points 3 and 6).
- **Wire decoding is bounded.** Messages are capped at 1 MiB
  (`MAX_MESSAGE_SIZE`) and checked before allocation, and bincode decoding has
  a matching limit (`crates/cross-control-protocol/src/wire.rs`,
  `connection.rs`). A peer may announce at most 16 devices
  (`MAX_DEVICES_PER_PEER`, `daemon.rs`). The decoder has fuzz targets under
  `fuzz/`.
- **Handshake limits.** At most 16 inbound handshakes are in flight
  (`MAX_PENDING_HANDSHAKES`); more are turned away before any cryptographic
  work, and each handshake times out after 10 s (`HANDSHAKE_TIMEOUT`,
  `daemon.rs`).
- **Idle timeout.** A silent peer is dropped after 4 s (`IDLE_TIMEOUT`,
  `transport.rs`), which also releases captured input quickly.
- **No 0-RTT.** Resume with early data is not implemented, so there is no
  replayable early data (ADR 0001, "Implementation notes").
- **Memory safety.** The workspace sets `unsafe_code = "deny"` (`Cargo.toml`).

## Pairing and the TOFU model

Each daemon generates a self-signed certificate on first run. The certificate
fingerprint (SHA-256) is the identity; there is no CA (ADR 0002).

Ways a peer becomes trusted:

- **Pin in `config.toml`**: `[[screens]] fingerprint = "..."`, copied from the
  other machine out of band. No first-contact window.
- **`cross-control pair <address>`**: connects, shows the peer's fingerprint,
  asks for confirmation (needs a terminal, or `--yes`), and writes
  `known_peers` (`crates/cross-control-cli/src/cmd/pair.rs`). The connection
  that learns the fingerprint is unpinned, so **the user must compare the
  fingerprint out of band** before answering yes; otherwise this step is the
  TOFU window.
- **`cross-control trust add`**: records a fingerprint the user supplies.
- **`security.trust_on_first_use = true`**: records any unknown name on first
  contact. Off by default (`config.rs`; ADR 0002 amendment, point 4).

Trust is not symmetric: after `pair`, the other machine must also trust this
one (`pair` prints what to run there).

### What this does and does not protect

Combines the ADR 0002 table and its 2026-11 revisions.

| Threat | Protected? | Notes |
|---|---|---|
| Passive eavesdropping on input or clipboard | Yes | Always-on TLS 1.3 (ADR 0001) |
| Network downgrade to plaintext | Yes | No plaintext path exists (ADR 0001) |
| Unknown host connects and injects input | Yes | Refused unless its `(name, fingerprint)` is trusted (ADR 0002 amendment) |
| Attacker replays a trusted peer's certificate | Yes | Handshake signature must verify against it |
| Active MitM after first contact | Yes | Fingerprint mismatch refuses the connection |
| Forged mDNS advert | Yes (default) | mDNS never establishes trust; outbound pins come from the trust store |
| Active MitM on first contact, fingerprint verified out of band | Yes | `[[screens]] fingerprint` or checked `pair` prompt |
| Active MitM on first contact, `pair` confirmed without checking | **No** | The user accepted the attacker's fingerprint |
| Active MitM on first contact with `trust_on_first_use = true` | **No** | The documented TOFU window; off by default |
| Stolen config directory (certificate, key, machine-id) | **No** | Same as a stolen SSH key; treat the directory as a secret (ADR 0002) |
| Compromised host | **No** | Out of scope, as for every KVM (ADR 0002) |
| Revoking a leaked key centrally | **No** | No revocation list; each peer must drop the entry (ADR 0002) |

## Local permissions

- **Secret files.** `setup.rs` writes private files atomically with mode
  `0600` and creates private directories `0700` on Unix (only when it creates them: an existing directory keeps its mode); a private key found
  readable by others is tightened to `0600` with a warning (`write_private_file`,
  `create_private_dir`, `restrict_to_owner`). `known_peers` is written `0600`
  (ADR 0002 amendment; test in `trust.rs`).
- **Control socket (Unix).** The daemon binds a Unix socket in its runtime
  directory (created `0700` if missing; an existing directory keeps its mode)
  and sets the socket to `0600`, so only the owning user can
  control the daemon (`crates/cross-control-daemon/src/control.rs`). Requests
  are limited to 4096 bytes (`MAX_REQUEST`).
- **Control pipe (Windows).** The named pipe is created with
  `reject_remote_clients(true)` and `first_pipe_instance`, so it is local-only
  and a second daemon cannot take it over (`control.rs`). The code sets no
  explicit access list; access follows the default for named pipes
  (unverified: not audited here).
- **`input` group (Linux).** Capture reads `/dev/input/event*` and injection
  uses `/dev/uinput`; the user must be in the `input` group, and the packaged
  udev rule makes `/dev/uinput` `0660` group `input`
  (`packaging/linux/70-cross-control.rules`; ADR 0003). ADR 0003 states the
  cost plainly: **membership of `input` lets any process of that user read
  every keystroke on the machine, including passwords typed elsewhere**, and
  inject input too. It is more than a desktop portal grants. `cross-control
  doctor` checks the group and uinput access.
- **Exclusive grab.** While another machine is in control, local devices are
  grabbed (`EVIOCGRAB`) so local applications do not also receive the input
  (ADR 0003).
- **Escape hatch.** `Ctrl+Shift+Escape` releases input to the local machine
  (README); the release hotkey takes priority in `daemon.rs`.

## Clipboard

- Sync is optional (`clipboard.enabled`, default true) and goes only to
  trusted, connected peers (`config.rs`).
- Size cap: `clipboard.max_size`, clamped to `MAX_CLIPBOARD_SIZE` =
  `MAX_MESSAGE_SIZE - 4096` (about 1 MiB). It is enforced both when sending
  and when receiving; oversized content is dropped, not truncated
  (`config.rs`, `daemon.rs` `ClipboardMessage` handling). Clipboard messages
  share the control stream (ADR 0001, "Implementation notes").
- The controlling machine's clipboard is offered on every crossing. The other
  machine's clipboard is offered back only if it changed while it was
  controlled, so what it held before stays there (`return_clipboard` in
  `daemon.rs`).
- A trusted peer can set this machine's clipboard. Content is not
  inspected or sanitised.

## What an attacker on the LAN can and cannot do

**Cannot**, per the code and ADRs above:

- read input or clipboard traffic (TLS 1.3);
- connect and inject input without a trusted `(name, fingerprint)` and the
  matching private key;
- pass as a trusted peer by copying its public certificate or its mDNS advert;
- make the daemon allocate unbounded memory through a hostile length prefix or
  device announcements;
- reach the local control socket (it is owner-only, and not network-facing).

**Can**:

- see that a cross-control daemon exists: it listens on UDP (default bind
  `0.0.0.0`, port 24800, `config.rs`) and advertises name, machine id and
  fingerprint over mDNS (`crates/cross-control-discovery/src/mdns.rs`);
- send unauthenticated packets that start QUIC handshakes. These are bounded
  by the handshake slots and timeout above, but a flood of them can still
  occupy the slots and delay a legitimate peer's connection (inference from
  `MAX_PENDING_HANDSHAKES`; no test of this was run);
- block or drop UDP traffic, which stops the KVM working (denial of service);
- if the user pairs without checking the fingerprint, or enables
  `trust_on_first_use`, become a trusted peer by being first.

## Known gaps

Things the code or ADRs say are not done, or that this review could not
confirm.

1. **First contact is only as strong as the user's check.** `pair` shows the
   fingerprint but cannot verify it; there is no short authentication string
   or QR/pairing code; the user confirms the fingerprint ssh-style
   (`confirm` in `crates/cross-control-cli/src/cmd/pair.rs`).
2. **No revocation or rotation tooling.** Revocation is per machine
   (`trust remove`; pins in `config.toml` are edited by hand); certificate
   rotation is manual (ADR 0002).
3. **No encryption of the key at rest.** The key relies on file mode `0600`.
   Windows has no equivalent mode enforcement in `setup.rs` (the `0600`/`0700`
   calls are `#[cfg(unix)]`); it relies on the profile directory's default
   ACLs.
4. **Windows control pipe ACL not explicitly set** (see above).
5. **`input` group exposure on Linux** is accepted by ADR 0003; the libei
   InputCapture alternative is not implemented (revisit trigger in the ADR).
6. **No per-peer authorisation levels.** A trusted peer may inject input and
   set the clipboard; there is no read-only or input-only role, and no
   per-peer clipboard opt-out (`config.rs` has one global `clipboard.enabled`).
7. **No rate limiting by source address.** Only the global pending-handshake
   cap exists (`daemon.rs`); a LAN host can use up the slots.
8. **Clinical or regulated use is out of scope.** ADR 0002 says clinical
   deployments need a separate decision on certificate management.
9. **No external security audit.** The 2026-11 review that produced the ADR
    0002 amendment was internal.
10. **Pre-1.0 protocol.** ALPN is `cross-control/0.1` and the wire format can
    still change before the freeze in [ADR 0004](adr/0004-protocol-freeze.md).
11. **Doc drift to fix elsewhere.** ADR 0002's "File and config locations"
    table still says `known_peers` is "(future)"; its amendment says it is
    implemented. ADR 0001 point 5 says "ADR 0002 when written". These
    were left alone because ADRs are out of scope for this change.
