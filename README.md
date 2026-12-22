# cross-control

> **Status: `0.5.0`.** The core KVM works end to end on Linux, with Windows and macOS as previews. Downloads for Linux, Windows and macOS are on the [releases page](https://github.com/Adjoint-uk/cross-control/releases). It is pre-1.0, so the wire protocol can still change between minor versions: upgrade every machine together.

**Share your keyboard and mouse across machines.** A modern, Rust-based virtual KVM that lets you seamlessly move your cursor between computers on the same network.

[![CI](https://github.com/Adjoint-uk/cross-control/actions/workflows/ci.yml/badge.svg)](https://github.com/Adjoint-uk/cross-control/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE-MIT)
[![Website](https://img.shields.io/badge/web-cross--control.adjoint.uk-3BE0CE.svg)](https://cross-control.adjoint.uk)

**Website:** [cross-control.adjoint.uk](https://cross-control.adjoint.uk) · the landing page source lives in [`site/`](site/).

## Why cross-control?

Barrier is unmaintained, Input Leap moves slowly, and Deskflow and Synergy speak the
optional-TLS Synergy v1 protocol. The Rust alternatives are either Linux-only (RKVM) or
GPL-licensed with their own protocols (LAN Mouse). cross-control's angle is always-on,
mutually authenticated encryption over QUIC, zero-config discovery, and a permissive license.

| | Barrier | Input Leap | Deskflow / Synergy | RKVM | LAN Mouse | **cross-control** |
|---|---|---|---|---|---|---|
| **Active** | No (last release 2021) | Slow | Yes | Yes | Yes | **Yes** |
| **Wayland input** | No | libei (GNOME) | libei / portal | Yes (evdev) | Yes | **Yes (evdev/uinput, any compositor)** |
| **Windows** | Yes | Yes | Yes | No | Yes | **Preview** |
| **macOS** | Yes | Yes | Yes | No | Yes | **Preview** |
| **Protocol** | Synergy v1 | Synergy v1 | Synergy v1 | Custom | Custom | **Custom over QUIC** |
| **Encryption** | Optional TLS | Optional TLS | TLS | TLS | DTLS | **TLS 1.3, always, mutual** |
| **License** | GPL-2.0 | GPL-2.0 | GPL-2.0 / proprietary | GPL-3.0 | GPL-3.0 | **MIT/Apache-2.0** |

Other projects' columns come from their own READMEs and
[docs/research-kvm-landscape.md](docs/research-kvm-landscape.md); corrections are welcome.

## Features

- **QUIC transport** - TLS 1.3 is built into the transport, and input events travel on their own stream, separate from control messages.
- **Works on Wayland and X11** - on Linux, input is captured with evdev and injected with uinput, below the display server, so it works the same under any Wayland compositor or X11. It needs the `input` group and `/dev/uinput` rather than compositor support.
- **Zero-config discovery** - machines find each other automatically via mDNS/DNS-SD, or you list addresses in the config.
- **Clipboard sharing** - text, HTML and images, offered to the other machine each time the cursor crosses; what you copy there comes back with the cursor. See [platform notes](#platform-notes) for Wayland.
- **Edge switching** - move the cursor off a screen edge to control the machine on that side; multi-monitor desktops and chains of machines (`screen_adjacency`) are supported.
- **Mutual authentication** - every peer proves it holds the key for a trusted certificate fingerprint; SSH-style pairing, no central authority, no way to turn verification off.
- **Fast recovery** - a peer that sleeps or drops off the network is noticed within a few seconds and input comes back to the local machine; configured and mDNS-discovered peers are redialled automatically, backing off to once a minute.
- **Release hotkey** - **Ctrl+Shift+Escape** always gives input back to the local machine.
- **Scriptable** - every command takes `--json` and has documented exit codes; `doctor` checks a machine's setup.
- **Permissive license** - MIT OR Apache-2.0. Use it anywhere.

### Platform notes

- **Linux:** on X11 the daemon reads the real pointer, so crossings happen exactly at the edge. On Wayland it can't read the pointer, so it tracks raw mouse motion (before acceleration) and can cross a little early or late; it does move the pointer to the right place on each crossing. A service that starts before `DISPLAY` is set behaves like Wayland. Not yet checked on physical hardware ([#3](https://github.com/Adjoint-uk/cross-control/issues/3)). Set `screen_width`/`screen_height` (or `[[monitors]]`) to your real resolution.
- **Wayland clipboard:** uses the Wayland data-control protocol where the compositor offers it (wlroots-based compositors, KDE), and falls back to X11 through XWayland where it doesn't. Tested on Sway; not yet on GNOME or KDE hardware.
- **Windows and macOS:** previews, tested end to end on CI runners but not yet on physical machines.

## Requirements

- **Linux** (x86_64 or aarch64), X11 or any Wayland compositor
- **Windows** 10/11 — preview: tested end to end on CI's Windows desktop, not yet validated on physical machines (see [docs/windows.md](docs/windows.md))
- **macOS** 11+ — preview: native backend built and tested on CI's macOS runners; needs the Input Monitoring and Accessibility permissions; downloads for Apple silicon and Intel (see [docs/macos.md](docs/macos.md))
- **Rust 1.89+** (if building from source)
- Linux: user in the `input` group to access keyboard/mouse devices
- Linux: `/dev/uinput` accessible for virtual device emulation

## Installation

### Install script (recommended)

Linux and macOS:

```bash
curl -fsSL https://cross-control.adjoint.uk/install.sh | bash
```

Windows (PowerShell):

```powershell
irm https://cross-control.adjoint.uk/install.ps1 | iex
```

Both download the newest release and verify its checksum. They install it
for the current user without needing admin rights, then run
`cross-control doctor` to show anything left to set up. On Windows, the
[CrossControl PowerShell module](deploy/powershell/README.md) is installed
too. Set `CROSS_CONTROL_VERSION` to install a specific version.

### Package managers

Homebrew (macOS and Linux):

```bash
brew tap Adjoint-uk/cross-control https://github.com/Adjoint-uk/cross-control
brew install cross-control
```

Scoop (Windows):

```powershell
scoop bucket add cross-control https://github.com/Adjoint-uk/cross-control
scoop install cross-control
```

Debian / Ubuntu and Fedora / RHEL: download the `.deb` or `.rpm` from the
[latest release](https://github.com/Adjoint-uk/cross-control/releases/latest)
and install it:

```bash
sudo apt install ./cross-control_*_amd64.deb      # or: sudo dnf install ./cross-control-*.rpm
sudo usermod -aG input "$USER"                    # then log out and back in
```

The packages also install the udev rule and boot-time `uinput` loading that
the [permissions setup](#linux-permissions-setup) below does by hand. Only
joining the `input` group is left to you.

### Prebuilt binaries

[GitHub Releases](https://github.com/Adjoint-uk/cross-control/releases) has
archives for Linux (x86_64, aarch64), Windows (x86_64) and macOS (Apple
silicon, Intel), with `SHA256SUMS` and signed build provenance; see
[releasing](docs/releasing.md#what-a-release-contains) for how to verify
them.

### Build from source

```bash
git clone https://github.com/Adjoint-uk/cross-control.git
cd cross-control
cargo install --path crates/cross-control-cli
```

### Linux permissions setup

```bash
# Add your user to the input group (required for keyboard/mouse access)
sudo usermod -aG input $USER

# Ensure uinput is accessible
sudo modprobe uinput
echo 'KERNEL=="uinput", MODE="0660", GROUP="input"' | sudo tee /etc/udev/rules.d/99-uinput.rules
sudo udevadm control --reload-rules && sudo udevadm trigger

# Log out and back in for group changes to take effect
```

## Quick Start

Two Linux machines on the same network: a **workstation** on the left and a
**laptop** on its right. The [5-minute walkthrough](docs/setup-guide.md#5-minute-first-run)
has the same steps with expected output and fixes for common problems.

1. **Install** on both machines (see [Installation](#installation)) and run
   `cross-control doctor`. It checks input-device permissions, uinput, config,
   trust and the network port, and prints the fix for anything missing.

2. **Configure** each machine. On the workstation:

   ```toml
   # ~/.config/cross-control/config.toml
   [identity]
   name = "workstation"

   [daemon]
   screen_width = 2560     # this machine's resolution
   screen_height = 1440

   [[screens]]
   name = "laptop"
   position = "Right"
   address = "192.168.1.20"   # optional: mDNS finds it otherwise
   ```

   On the laptop, the same with `name = "laptop"`, its own resolution, and a
   `[[screens]]` entry for `workstation` at `position = "Left"`. Check each
   file with `cross-control config check`.

3. **Start** the daemon on both: `cross-control start`.

4. **Pair** once. Nothing is trusted by default. On the laptop, run
   `cross-control identity` to show its fingerprint. On the workstation:

   ```bash
   cross-control pair 192.168.1.20 --name laptop
   ```

   Confirm the fingerprint matches what the laptop showed. `pair` trusts the
   laptop and prints a `cross-control trust add "workstation" SHA256:…`
   command: run that on the laptop so it trusts the workstation back. They
   connect within a minute (or restart both daemons to connect at once).

5. **Use it.** Move the cursor off the right edge of the workstation's screen
   and it appears on the laptop; move it off the laptop's left edge to come
   back. **Ctrl+Shift+Escape** releases input to the local machine at any
   time. `cross-control status` shows connected peers and latency.

### Run as a service

To start the daemon at login:

```bash
cross-control service install --enable    # systemd user unit, logon task or launchd agent
journalctl --user -u cross-control -f      # follow logs
```

The install script offers to do this for you, and `cross-control service unit`
prints the unit without installing it ([`systemd/cross-control.service`](systemd/)
is the same unit, for copying by hand). Two prerequisites, since input
capture/emulation needs device access: your user must be in the `input` group,
and `/dev/uinput` must be group-readable/writable (see **Linux permissions
setup** above). To have the service start before you log in, enable lingering:
`sudo loginctl enable-linger $USER`. `service install` writes the path of the
binary you ran it with into `ExecStart`.

## Try it on one machine

No second computer? The `loopback` example runs two daemons in one process and
drives a full session — handshake, cursor crossing, input forwarding — end to
end on `127.0.0.1`:

```bash
cargo run -p cross-control-daemon --example loopback
```

On a Linux desktop with `/dev/uinput` access, add `--features linux -- --real`
to have the receiving daemon inject into a real virtual device so you can watch
the cursor move. This covers everything except the physical input ends
(real evdev capture and a live compositor).

## Architecture

```
Physical Input                                              Virtual Input
  (keyboard/mouse)                                           (on remote machine)
       |                                                          ^
       v                                                          |
  +-----------+    +------------+    +-------+    +------------+  +-----------+
  | Input     | -> | Protocol   | -> | QUIC  | -> | Protocol   |->| Input     |
  | Capture   |    | Serialize  |    | Wire  |    | Deserialize|  | Emulation |
  +-----------+    +------------+    +-------+    +------------+  +-----------+
  (evdev / LL hooks  (bincode v2)   (quinn)       (bincode v2)   (uinput / SendInput
   / event tap)                                                     / CGEventPost)
       |                                                          |
  +-----------+                                            +-----------+
  | Clipboard | <------------- Clipboard Sync ------------>| Clipboard |
  +-----------+                                            +-----------+
       |                                                          |
  +-----------+                                            +-----------+
  | Discovery | <------------- mDNS/DNS-SD --------------->| Discovery |
  +-----------+                                            +-----------+
```

The project is a Cargo workspace of eight crates, plus a TUI test harness (`cross-control-tui-test`). See [docs/architecture.md](docs/architecture.md).

| Crate | Purpose |
|-------|---------|
| `cross-control-types` | Shared types: events, devices, screens, identifiers |
| `cross-control-protocol` | QUIC transport (quinn), wire format (bincode v2) |
| `cross-control-input` | Input capture and emulation: Linux (evdev/uinput), Windows (hooks/SendInput), macOS (event tap/CGEventPost), headless, mock |
| `cross-control-clipboard` | Clipboard synchronisation |
| `cross-control-discovery` | mDNS/DNS-SD zero-config discovery |
| `cross-control-daemon` | Core state machine, edge crossing, event routing, trust store, local control socket |
| `cross-control-cli` | User-facing binary |
| `cross-control-certgen` | TLS certificate generation |

## Configuration

Configuration lives at `~/.config/cross-control/config.toml`:

```toml
[daemon]
port = 24800
discovery = true

[identity]
name = "my-workstation"

[[screens]]
name = "laptop"
address = "192.168.1.42:24800"
position = "Right"
fingerprint = "SHA256:..."

# For 3+ machines, define adjacency
[[screen_adjacency]]
screen = "laptop"
neighbor = "tablet"
position = "Right"
```

See `examples/config.toml` for all configuration options.

### Automated deployment

Every command takes `--json` and returns meaningful exit codes, and trust can
be distributed without interactive pairing (`cross-control identity`,
`trust add`, `config check`, `service install`). An
Ansible role lives in [deploy/ansible](deploy/ansible); see
[docs/automation.md](docs/automation.md).

## Development Status

cross-control is pre-1.0. Releases so far, and what comes next (the live task
list is [GitHub Issues](https://github.com/Adjoint-uk/cross-control/issues);
[DESIGN.md](DESIGN.md) has the narrative):

- [x] **0.1 / 0.2.0-alpha**: Linux-to-Linux end to end: evdev capture, QUIC transport, multi-hop switching, mDNS discovery, certificate pinning
- [x] **0.2.0**: first downloads (signed provenance), Windows preview, mutual TLS with explicit trust, clipboard (text, HTML, images), multi-monitor, reconnect with backoff, `doctor`, start at login, scripting (`--json`, exit codes), wire-decoder fuzzing
- [x] **0.3.0**: macOS preview with downloads for Apple silicon and Intel, start at login through launchd
- [x] **0.4.0**: reliability: input released within seconds when a peer drops, Linux edge crossing that follows the real pointer, clipboard on pure Wayland, Homebrew/Scoop/.deb/.rpm packages
- [x] **0.5.0**: clipboard that comes back with the cursor, clear refusal of untrusted and mismatched machines, stricter config checks, Arch Linux package
- [ ] **Next**: physical two-machine sign-off on Linux, Windows and macOS
- [ ] **1.0.0**: protocol freeze and version negotiation ([ADR 0004](docs/adr/0004-protocol-freeze.md)), documented security model, validated on real hardware

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for development guidelines.

## Security

See [SECURITY.md](SECURITY.md) for the security policy and reporting vulnerabilities, and
[docs/security-model.md](docs/security-model.md) for the security model: what is protected,
what is not, and the known gaps.

## License

Licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

---

Built by [Adjoint Ltd](https://adjoint.uk)
