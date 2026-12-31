# Setup Guide

Start with the [5-minute first run](#5-minute-first-run): two Linux machines,
from nothing to moving the cursor between them. The rest of this page covers
each step in more depth, other layouts, and troubleshooting. For Windows and
macOS see [windows.md](windows.md) and [macos.md](macos.md).

## Requirements

- **Linux** x86_64 or aarch64 (Ubuntu 22.04+, Fedora 38+, Arch, or similar), X11 or any Wayland compositor
- User in the `input` group (for keyboard/mouse access)
- `/dev/uinput` accessible (for virtual input devices)
- Both machines on the same network, with **UDP 24800** open (and UDP 5353 for mDNS discovery)
- Rust 1.89+ only if building from source

## 5-minute first run

The example uses a **workstation** (192.168.1.10) with a **laptop**
(192.168.1.20) to its right. Do steps 1 to 4 on both machines, swapping names
and positions on the laptop.

### 1. Install (1 minute)

```bash
curl -fsSL https://cross-control.adjoint.uk/install.sh | bash
```

Or use a [package](#packages). If the installer or `doctor` tells you to join
the `input` group, do so and **log out and back in** before going on:

```bash
sudo usermod -aG input "$USER"
```

### 2. Check the machine (30 seconds)

```console
$ cross-control doctor
[warn] config     no config file at /home/you/.config/cross-control/config.toml (using defaults)
                  create it with your [identity] name and [[screens]] layout; see examples/config.toml
[ok  ] identity   SHA256:09:af:25:60:…:68:de
[warn] trust      no trusted machines: every peer will be refused
                  `cross-control pair <address>` or `cross-control trust add <name> <fingerprint>`
[ok  ] devices    1 keyboard(s), 1 mouse/mice (12/12 devices readable): …
[ok  ] uinput     /dev/uinput writable
[ok  ] port       UDP 0.0.0.0:24800 is free
[ok  ] clipboard  available
[ok  ] session    wayland
[ok  ] portal     InputCapture portal not available (information only)
```

The `config` and `trust` warnings are expected until steps 3 and 5 (output above is abridged). Fix any `[FAIL]` line with the
command printed under it; [Linux permissions](#linux-permissions-setup) has the
details. `doctor` exits 1 while anything fails.

### 3. Configure (1 minute)

Create `~/.config/cross-control/config.toml`. On the workstation:

```toml
[identity]
name = "workstation"

[daemon]
screen_width = 2560      # this machine's resolution: Linux can't detect it
screen_height = 1440

[[screens]]
name = "laptop"          # the other machine's identity.name
position = "Right"       # the edge of THIS screen that leads to it
address = "192.168.1.20" # optional with mDNS; must be an IP address
```

On the laptop: `name = "laptop"`, the laptop's resolution, and a `[[screens]]`
entry with `name = "workstation"`, `position = "Left"` and
`address = "192.168.1.10"`. Then check the file:

```console
$ cross-control config check
/home/you/.config/cross-control/config.toml: OK
```

With more than one monitor, describe them with `[[monitors]]` instead of
`screen_width`/`screen_height` (see [`examples/config.toml`](../examples/config.toml)).

### 4. Start (10 seconds)

```bash
cross-control service install --enable   # start now and at every login
```

or, to run it in the foreground for now, `cross-control start`. The daemons
see each other but **refuse to connect**: nothing is trusted yet, and the log
says so.

### 5. Pair (1 minute, once)

On the laptop, show its fingerprint:

```console
$ cross-control identity
Name:        laptop
Fingerprint: SHA256:4f:1c:…:9a:03
```

On the workstation, pair with the laptop by IP address:

```console
$ cross-control pair 192.168.1.20 --name laptop
Connecting to 192.168.1.20:24800 …

Machine "laptop" at 192.168.1.20:24800
  Fingerprint: SHA256:4f:1c:…:9a:03

Check that this matches `cross-control identity` on "laptop".
Trust this machine? [y/N] y
Trusted "laptop" (saved to /home/you/.config/cross-control/known_peers).

On "laptop", trust this machine back:

  cross-control trust add "workstation" SHA256:09:af:…:68:de
```

Only answer `y` if the fingerprints match. Then run the printed `trust add`
command on the laptop. The workstation redials configured peers with backoff,
so they connect within a minute; `cross-control stop` and start again on both
to connect at once.

### 6. Use it (the rest of the 5 minutes)

Move the cursor off the right edge of the workstation's screen: it appears on
the laptop, and the workstation's keyboard types there. Move it off the
laptop's left edge to come back. Copy text on one machine, cross, and paste on
the other.

**Ctrl+Shift+Escape** gives input back to the local machine at any time.

```console
$ cross-control status
Status:  running
PID:     41822
Config:  /home/you/.config/cross-control/config.toml
Name:    workstation
Cert:    SHA256:09:af:…:68:de
Focus:   local
Peers:   1 connected

  NAME                 STATE      LATENCY    ADDRESS
  laptop               Idle       1 ms       192.168.1.20:24800
```

If the cursor doesn't cross, or crosses at the wrong place, see
[Troubleshooting](#troubleshooting).

## Installation

### Install script

```bash
curl -fsSL https://cross-control.adjoint.uk/install.sh | bash
```

The script downloads the newest release, verifies it against the release's
`SHA256SUMS`, installs it to `~/.local/bin`, runs `cross-control doctor` and
offers to set up the systemd user service. On Windows use `install.ps1`
instead (see [Windows](windows.md#setup)).

### Prebuilt binaries

Download the archive for your platform and `SHA256SUMS` from
[GitHub Releases](https://github.com/Adjoint-uk/cross-control/releases):

```bash
v=0.4.0; t=x86_64-unknown-linux-gnu   # or aarch64-unknown-linux-gnu
curl -fsSLO https://github.com/Adjoint-uk/cross-control/releases/download/v$v/cross-control-$v-$t.tar.gz
curl -fsSLO https://github.com/Adjoint-uk/cross-control/releases/download/v$v/SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS
tar xzf cross-control-$v-$t.tar.gz
install -m 0755 cross-control-$v-$t/cross-control ~/.local/bin/
```

### Packages

Homebrew (`brew tap Adjoint-uk/cross-control https://github.com/Adjoint-uk/cross-control && brew install cross-control`), or the `.deb` / `.rpm` from the [latest release](https://github.com/Adjoint-uk/cross-control/releases/latest). The Linux packages install the udev rule and load `uinput` at boot; you only need to join the `input` group.

### Build from source

```bash
git clone https://github.com/Adjoint-uk/cross-control.git
cd cross-control
cargo install --path crates/cross-control-cli
```

## Linux Permissions Setup

cross-control needs access to input devices and the ability to create virtual devices.

### Add user to input group

```bash
sudo usermod -aG input $USER
# Log out and back in for the change to take effect
```

Verify with: `groups | grep input`

### Enable uinput

```bash
sudo modprobe uinput

# Make it persistent across reboots
echo uinput | sudo tee /etc/modules-load.d/uinput.conf

# Set permissions
echo 'KERNEL=="uinput", MODE="0660", GROUP="input"' | sudo tee /etc/udev/rules.d/99-uinput.rules
sudo udevadm control --reload-rules && sudo udevadm trigger
```

### Firewall

cross-control uses **UDP 24800** for the QUIC transport and **UDP 5353** for mDNS discovery. Open both on every machine:

```bash
# UFW (Ubuntu)
sudo ufw allow 24800/udp
sudo ufw allow 5353/udp

# firewalld (Fedora)
sudo firewall-cmd --add-port=24800/udp --permanent
sudo firewall-cmd --add-port=5353/udp --permanent
sudo firewall-cmd --reload

# iptables
sudo iptables -A INPUT -p udp --dport 24800 -j ACCEPT
sudo iptables -A INPUT -p udp --dport 5353 -j ACCEPT
```

On networks where mDNS is blocked (some enterprise WiFi, captive portals) set `[daemon] discovery = false` in `config.toml` and fall back to static `[[screens]]` entries with `address = "..."`.

## Other ways to set up trust and addresses

### Discovery only (no addresses)

With mDNS working, leave `address` out of `[[screens]]`: each daemon advertises
itself (with its fingerprint) on UDP 5353 and dials the peers it finds.
`position` is still needed, so the daemon knows which edge leads where. You
still pair once (step 5 above), using the peer's IP address for `pair`.

On networks that block multicast (some enterprise Wi-Fi, guest networks), set
`[daemon] discovery = false` and give every `[[screens]]` entry an `address`.

### Pinned fingerprints instead of `pair`

To configure both sides without running `pair` (for example from config
management), run `cross-control identity` on each machine and pin the other's
fingerprint in `config.toml`:

```toml
# workstation
[identity]
name = "workstation"

[daemon]
port = 24800
screen_width = 1920
screen_height = 1080

[[screens]]
name = "laptop"
address = "192.168.1.20:24800"
position = "Right"
fingerprint = "SHA256:4f:1c:…"   # the laptop's `cross-control identity`
```

The laptop's file mirrors it, with `position = "Left"` and the workstation's
fingerprint. `cross-control trust add <name> <fingerprint>` does the same
without editing the config. [automation.md](automation.md) covers fleets.

On a network you fully control you can instead set
`[security] trust_on_first_use = true`, which accepts and remembers the first
certificate each name presents. See [ADR 0002](adr/0002-tofu-pairing.md) for
what that does and does not protect against.

## Three-Machine Setup

For three or more machines, use `screen_adjacency` to define the full layout:

```toml
# On the workstation (center machine)
[identity]
name = "workstation"

[[screens]]
name = "laptop"
address = "192.168.1.20:24800"
position = "Right"
fingerprint = "SHA256:..."

[[screens]]
name = "desktop"
address = "192.168.1.30:24800"
position = "Left"
fingerprint = "SHA256:..."

# Leaving the laptop by its right edge lands on the desktop
# (the reverse link is added automatically)
[[screen_adjacency]]
screen = "laptop"
neighbor = "desktop"
position = "Right"
```

## Start at login

```bash
cross-control service install --enable   # writes a systemd user unit and starts it
systemctl --user status cross-control
journalctl --user -u cross-control -f    # follow logs
cross-control service uninstall          # stop it and remove the unit
```

`cross-control service unit` prints the unit without installing it. To start
the daemon before you log in, enable lingering:
`sudo loginctl enable-linger "$USER"`.

## Troubleshooting

### "no keyboard or mouse devices found"

Your user cannot read `/dev/input/event*` devices.

**Fix**: Add your user to the `input` group:
```bash
sudo usermod -aG input $USER
# Log out and back in
```

### "permission denied reading /dev/input/"

Same as above — the `input` group is required.

### "failed to create virtual device"

Cannot write to `/dev/uinput`.

**Fix**: Load the uinput module and set permissions:
```bash
sudo modprobe uinput
echo 'KERNEL=="uinput", MODE="0660", GROUP="input"' | sudo tee /etc/udev/rules.d/99-uinput.rules
sudo udevadm control --reload-rules && sudo udevadm trigger
```

### "peer not trusted" / peers never connect

Nothing is trusted by default. Check `cross-control trust` on **both**
machines: each must list the other under the name in its `identity.name`. Run
`cross-control pair <ip> --name <name>` on one and the printed `trust add` on
the other. If a machine was reinstalled, its fingerprint changed:
`cross-control trust remove <name>` and pair again.

`cross-control status` on the refusing machine lists who was refused under
`Not trusted:`, with the `trust add` command for each. The name shown is only
what that machine calls itself, so compare the fingerprint with
`cross-control identity` on the machine before running it. A daemon that is
already running picks up new trust on the next connection attempt; attempts
are up to a minute apart, and restarting either daemon tries at once.

### Peers refused: protocol version mismatch

Two machines on different cross-control releases can be refused on purpose:
before 1.0 the protocol version must match exactly, because every minor bump
has changed the wire format. What you see:

- The refusing machine closes the connection with the reason
  `protocol version mismatch; peer speaks <version>`, and both sides log an
  error naming both versions.
- `cross-control pair <ip>` fails with `cannot pair with the machine at <addr>`
  and the versions underneath.
- `cross-control status` adds a `Refused:` section listing each peer that
  speaks another protocol version.
- `cross-control doctor` fails its `protocol` check, with the fix "install the
  same cross-control release on every machine".

To confirm, run `cross-control --version` on each machine and compare, then run
`cross-control doctor` on the machine that did the refusing (it reads the
running daemon's status, so the daemon must be up).

The fix is to install the same release on every machine, then restart the
daemon on each. See [Version Negotiation](protocol.md#version-negotiation) for
the rule and why.

### Connection refused or timeout

- Check that the daemon is running on both machines: `cross-control status`
- Check firewall allows UDP port 24800
- `address` must be an IP address (with or without `:port`); host names such as `laptop.local` are not resolved
- For IPv6, set `[daemon] bind = "::"` on both machines. Write a port as `[fd00::2]:24800`
- Verify the IP addresses in config are correct and reachable: `ping 192.168.1.20`
- Check that both machines are on the same network

### Cursor doesn't switch

- Ensure screen positions match: if machine A has machine B on the "Right", machine B should have machine A on the "Left"
- Check that `screen_width` and `screen_height` in config match your actual display resolution
- Move the cursor firmly to the screen edge
- On Wayland the daemon can't read the pointer, so it follows raw mouse motion, before pointer acceleration, and crossings can happen early or late ([#3](https://github.com/Adjoint-uk/cross-control/issues/3)). A flat pointer-acceleration profile should reduce the drift. On X11 it reads the real pointer, but only if the daemon has `DISPLAY`: a service started before your session exports it falls back to the Wayland behaviour, so restart it after login (`systemctl --user restart cross-control`).
- If the pointer lands somewhere odd after a crossing, check that `[[monitors]]` or `screen_width`/`screen_height` match your real layout; the log warns when the pointer is outside the configured desktop.

### Clipboard doesn't sync

- `cross-control doctor` reports whether the clipboard is reachable. The daemon must run inside your graphical session (`DISPLAY` or `WAYLAND_DISPLAY` set); a lingering service started before login has no clipboard.
- On Wayland the clipboard uses the data-control protocol when the compositor offers it (wlroots-based compositors, KDE), and otherwise XWayland. A compositor with neither does not sync the clipboard.
- Content larger than `[clipboard] max_size` (about 1 MiB by default) is not sent.

### High latency

- cross-control uses QUIC (UDP) for low latency. If you're on WiFi, try a wired connection
- Check network latency: `ping -c 10 <other-machine>` should be < 5ms on LAN

### Daemon crashes on start

Check logs with:
```bash
RUST_LOG=debug cross-control start
```

Or set `log_level = "debug"` under `[daemon]` in `config.toml`; `RUST_LOG` overrides it when set.

Or if using systemd:
```bash
journalctl --user -u cross-control --no-pager -n 50
```
