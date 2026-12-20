# Two-machine hardware test

Everything between the two physical ends is tested automatically (see the
`loopback` example and the integration tests). What CI cannot exercise is
real keyboards and mice, a real desktop session and a real network. This is
the checklist for that. Sections 0 to 4 are for two Linux machines; sections
5 and 6 repeat the setup for a Linux machine paired with Windows, and with
macOS. Each pair takes about 30 minutes. The Windows and macOS backends are
still previews ([windows.md](windows.md), [macos.md](macos.md)), so the
results are what this test is for.

## 0. Prepare both machines

```bash
cargo install --path crates/cross-control-cli     # or copy a release binary
cross-control doctor
```

`doctor` checks input-device permissions, `/dev/uinput`, detected keyboards
and mice, config, identity, trust, the UDP port and clipboard access, and
prints the exact fix for anything that fails. Re-run it until it says
**Ready** (warnings about config and trust are expected at this point).

Typical first-time fixes: add yourself to the `input` group (then log out and
back in) and load `uinput` with the udev rule `doctor` prints.

## 1. Configure and pair

Here `left` is at 192.0.2.10 and `right` at 192.0.2.20; use your real names
and addresses.

On **left**, `~/.config/cross-control/config.toml`:

```toml
[identity]
name = "left"

[[screens]]
name = "right"
position = "Right"
address = "192.0.2.20:24800"
```

On **right**, the mirror image (`name = "right"`, a `left` screen at
`position = "Left"`, `address = "192.0.2.10:24800"`).

Then exchange fingerprints:

```bash
# on each machine
cross-control identity                      # note the fingerprint
# on left
cross-control trust add right SHA256:…      # right's fingerprint
# on right
cross-control trust add left SHA256:…       # left's fingerprint
```

(`cross-control pair` does the same interactively once one side runs.)

`cross-control doctor` on both should now report every check `ok` except
possibly `session`/`clipboard` details.

## 2. Start with debug logging

In a terminal on each machine, inside the graphical session:

```bash
RUST_LOG=cross_control=debug,cross_control_daemon=debug cross-control start 2>&1 | tee ~/cc-$(hostname).log
```

On either machine, `cross-control status` should show the other as
connected within a few seconds.

## 3. Checklist

Mark each one; note anything odd (lag, stuck keys, wrong position).

**Crossing**
- [ ] Move the cursor off left's right edge: it appears on right, near the same height.
- [ ] Move it back off right's left edge: it returns to left.
- [ ] Cross at the top, middle and bottom of the edge: the height carries over.
- [ ] Holding a key or mouse button at the edge does **not** cross; releasing it lets you cross.

**Input while controlling right (from left's keyboard and mouse)**
- [ ] Typing lands on right; nothing is typed on left (input is grabbed).
- [ ] Shift, Ctrl, Alt and Super combinations work (e.g. Ctrl+C / Ctrl+V, Alt+Tab).
- [ ] Left, right and middle click; drag-select text.
- [ ] Scroll wheel, vertical and horizontal.
- [ ] No key stays pressed after crossing back (e.g. hold Shift, cross back, release).

**Release hotkey**
- [ ] Ctrl+Shift+Esc while controlling right returns control to left immediately.

**Clipboard**
- [ ] Copy text on left, cross, paste on right.
- [ ] Copy text on right, cross back, paste on left.
- [ ] Copy an image (screenshot) and paste it on the other side.

**Resilience**
- [ ] Stop the daemon on right (Ctrl+C): left takes control back and keeps working locally.
- [ ] Start it again: they reconnect within about a minute without touching left.
- [ ] Unplug the network or switch Wi-Fi off and on: they reconnect.
- [ ] While controlling right, stop right's daemon: left's keyboard and mouse work locally again.

**Optional**
- [ ] Multiple monitors on one side (add `[[monitors]]`): crossing happens only at the outer edge.
- [ ] Both Wayland and X11 sessions.
- [ ] `cross-control service install --enable` and log out/in: it starts on its own.

## 4. Reporting results

For anything that fails, send:

- which checklist item, and what happened instead;
- `cross-control doctor --json` and `cross-control status --json` from both machines;
- the two log files from step 2 (`~/cc-<hostname>.log`).

With the log filter from step 2, logs contain machine names, addresses and
certificate fingerprints (which are public), but no keystrokes or clipboard
contents. Do not raise the input crate to `trace` for a report: at that
level it records every injected key.

## 5. Linux to Windows

Here `left` is the Linux machine and `right` is the Windows machine, at
192.0.2.20. Use the configuration from section 1, with the Windows machine as
`right`. The Windows file is the mirror image of section 1's: a `left` screen
at `position = "Left"`, `address = "192.0.2.10:24800"`.

**Install.** Linux: section 0, or `curl -fsSL https://cross-control.adjoint.uk/install.sh | bash`
(installs to `~/.local/bin`, which must be on `PATH`). Windows, in PowerShell
(no admin rights needed):

```powershell
irm https://cross-control.adjoint.uk/install.ps1 | iex
```

This downloads the newest release, checks it against `SHA256SUMS`, installs
`cross-control.exe` and `cross-controlw.exe` to
`%LOCALAPPDATA%\Programs\cross-control` and runs `cross-control doctor`. To pin
the version, run `& ([scriptblock]::Create((irm https://cross-control.adjoint.uk/install.ps1))) -Version 0.4.0`.
Scoop also works: `scoop bucket add cross-control https://github.com/Adjoint-uk/cross-control`,
then `scoop install cross-control`. Open a new terminal so `PATH` picks up the
binaries.

**Permissions.** Windows needs no device permissions or drivers. Allow
`cross-control.exe` through Windows Defender Firewall when prompted, for UDP
24800 (the transport) and UDP 5353 (mDNS discovery, see the
[setup guide](setup-guide.md#firewall)). Linux needs the input group and
`/dev/uinput`, as in section 0.

**Configure and pair.** Config on Windows is `%APPDATA%\cross-control\config.toml`.
Pair as in section 1: `cross-control identity` on both machines, then
`cross-control trust add left SHA256:…` on Windows and
`cross-control trust add right SHA256:…` on Linux.

**Start with debug logging** (PowerShell, inside the desktop session):

```powershell
$env:RUST_LOG = "cross_control=debug,cross_control_daemon=debug"
cross-control start 2>&1 | Tee-Object -FilePath "$HOME\cc-$env:COMPUTERNAME.log"
```

**Expected output.** On Windows, `cross-control doctor` should print, with
`identity` and `port` details that depend on your setup:

```
[ok  ] identity   SHA256:…
[ok  ] input      Windows low-level hooks and SendInput (no device permissions needed)
[warn] input      input cannot reach elevated (administrator) windows, UAC prompts or the lock screen
[ok  ] clipboard  available
...
Ready.
```

The `input` warning is expected (see Limits in [windows.md](windows.md)). Any
`FAIL` line means doctor exits 1 and the daemon should not be started until it
is fixed. After `cross-control start` on either side, `cross-control status`
should list the other machine as connected, with `Focus: local` when idle and
`Focus: controlling …` or `controlled by …` during a crossing. Before the
daemon runs, `status` prints `Status:  stopped` and exits 3.

**Checklist.** Run every item in section 3 with the Windows machine as
`right`, plus these Windows-specific items:

- [ ] Cursor parks in the middle of the Windows screen while controlled: moving it in every direction keeps registering (windows.md, "How it works").
- [ ] Ctrl+Shift+Esc from the Linux keyboard returns control. On Windows the same combination also opens Task Manager on a local keyboard; record whether Task Manager opens too (not documented, unverified).
- [ ] Open an elevated window on Windows (for example an administrator PowerShell). Typing from Linux into it does nothing. This is the documented limit, so record it as expected.
- [ ] Ctrl+Alt+Del and the UAC prompt cannot be reached from Linux. Record what happens with the local keys (expected: nothing is sent).
- [ ] Run `cross-control service install --enable`, then log out and back in: the daemon starts at logon and the status above shows it running.
- [ ] `cross-control stop` on Windows ends the daemon, releases input, and `cross-controlw.exe` exits with it.

## 6. Linux to macOS

Here `left` is the Linux machine and `right` is the Mac. The config is section 1's,
with the Mac as `right`, as in section 5. On macOS the config file is
`~/Library/Application Support/cross-control/config.toml`.

**Install.** On the Mac, either:

```bash
curl -fsSL https://cross-control.adjoint.uk/install.sh | bash
```

which puts `cross-control` in `~/.local/bin` (and checks it against `SHA256SUMS`),
or Homebrew: `brew tap Adjoint-uk/cross-control https://github.com/Adjoint-uk/cross-control && brew install cross-control`.
Apple silicon and Intel are both released. Release binaries are ad-hoc signed,
not notarised. Downloading with `curl` avoids the quarantine flag; a file
downloaded in a browser needs `xattr -d com.apple.quarantine cross-control`
first.

**Permissions.** In **System Settings → Privacy & Security**, add and enable
the `cross-control` binary in both **Input Monitoring** and **Accessibility**
(macos.md, "Permissions"). Use the path that `cross-control doctor` prints.
Then restart the daemon, and run doctor again. The first `cross-control start`
shows the system prompts.

**Pair.** As in section 1, with `cross-control identity` on both machines and
`trust add` on each side.

**Start with debug logging** in Terminal, inside the logged-in session:

```bash
RUST_LOG=cross_control=debug,cross_control_daemon=debug cross-control start 2>&1 | tee ~/cc-$(hostname -s).log
```

**Expected output.** On the Mac, `cross-control doctor` should print:

```
[ok  ] identity   SHA256:…
[ok  ] input      Input Monitoring granted (capture)
[ok  ] input      Accessibility granted (control and grab)
[warn] input      input cannot reach the login window or secure text fields (password prompts)
...
Ready.
```

Missing a permission prints `[FAIL] input` with the System Settings path and
the binary to add; doctor then exits 1. `cross-control status` looks the same as
in section 5.

**Checklist.** Run every item in section 3 with the Mac as `right`, plus these
macOS-specific items:

- [ ] The Mac cursor does not pin at the screen edge while controlled. Motion keeps arriving, so the cursor moves freely (macos.md, "How it works").
- [ ] Cross back from the Mac to Linux: the cursor returns at the edge height it left from (the Mac reports its real position, so this should be exact).
- [ ] Linux Ctrl is sent as Ctrl, and Linux Super as Cmd (`crates/cross-control-input/src/mac_map.rs`). So Super+C copies on the Mac, while Ctrl+C is Ctrl+C. Record which copy and paste combination works in a Mac app.
- [ ] Insert, Num Lock, and Print Screen / Scroll Lock / Pause map to Help, Clear, and F13 / F14 / F15 (macos.md). Record what each does on the Mac.
- [ ] Caps Lock: toggle it on Linux and record whether the Mac's Caps Lock follows. The docs say this is unreliable.
- [ ] Clipboard, text and image, in both directions (the checklist in section 3).
- [ ] A password prompt or the lock screen on the Mac cannot be reached from Linux. Expected, per macos.md "Limits"; record it.
- [ ] Run `cross-control service install --enable`, then log out and back in. Confirm the launchd agent starts the daemon (`~/Library/LaunchAgents/uk.adjoint.cross-control.plist`). The agent's log is `~/Library/Application Support/cross-control/cross-control.log`. Grant the two permissions to the binary the agent runs, which `cross-control service unit` shows.

## 7. Record results for #1

Paste the table into the sign-off issue ([#1](https://github.com/Adjoint-uk/cross-control/issues/1)),
one row per pair. Write `pass`, `fail` or `n/a` per checklist item in the
notes, and attach the logs and `--json` output from section 4 for any failure.

| Pair | Linux machine (distro, session) | Other machine (OS version, arch) | Install method | Checklist passed / run | Failed or unexpected items | Logs and `--json` attached |
|---|---|---|---|---|---|---|
| Linux to Linux (sections 1 to 4) | | | | / | | yes / no |
| Linux to Windows (section 5) | | | | / | | yes / no |
| Linux to macOS (section 6) | | | | / | | yes / no |
