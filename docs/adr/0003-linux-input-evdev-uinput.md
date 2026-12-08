# ADR 0003 — Linux input through evdev and uinput, not the display server

**Status:** Accepted
**Date:** 2026-12-04 (records a decision in effect since 0.1.0)

## Context

A software KVM has to do two things on each Linux machine: capture the physical keyboard and mouse while the cursor is on another machine, and inject input when another machine is in control.

On X11 this was easy: XTest injects events and `XGrabPointer`/`XGrabKeyboard` capture them. On Wayland neither exists. A Wayland client cannot read global input or synthesise it, by design. The routes that exist are:

- **Compositor-specific protocols.** wlroots compositors (Sway, Hyprland, river) offer `wlr-virtual-pointer` and `virtual-keyboard` for injection; capture needs a layer-shell surface or pointer constraints. GNOME and KDE do not implement these.
- **libei with the RemoteDesktop and InputCapture portals.** The emerging cross-desktop answer, used by Deskflow and Input Leap. Support depends on the desktop and its version (GNOME first; others later), and every session needs the user to approve a portal dialog.
- **The kernel: evdev and uinput.** Read `/dev/input/event*` directly (with an exclusive grab while forwarding) and create virtual devices through `/dev/uinput`. This sits below the display server, so the compositor sees ordinary hardware.

The landscape research ([docs/research-kvm-landscape.md](../research-kvm-landscape.md)) found Wayland support to be the most common failure of existing KVMs. RKVM, which uses evdev/uinput, is the one that works the same everywhere.

## Decision

**The Linux backend captures with evdev and injects with uinput, and does not depend on X11, XTest or any Wayland protocol.** It is one backend for X11 and every Wayland compositor.

Concretely:

1. Capture opens every keyboard and mouse under `/dev/input`, and grabs them exclusively (`EVIOCGRAB`) while another machine is in control, so local applications do not also receive the input.
2. Emulation creates virtual keyboard and mouse devices with uinput, mirroring the controlling machine's devices (`DeviceAnnounce`).
3. The user must be in the `input` group and `/dev/uinput` must be writable by it. `cross-control doctor` checks both; the `.deb` and `.rpm` packages install the udev rule and load `uinput` at boot.
4. There is no XTest backend, and no wlroots or libei backend. `[input] backend` accepts `auto`, `evdev`, `windows`, `macos` and `none`.

## Consequences

### Positive

- **Works under any compositor**, including GNOME and KDE on Wayland, with no portal prompt and no compositor version requirements.
- **One code path** to test on Linux, instead of one per desktop.
- **Input does not need a graphical session**, so the daemon can run from a lingering user service before anyone logs in.

### Negative

- **No cursor position.** The kernel reports relative motion before the compositor applies pointer acceleration, and nothing below the compositor knows where the pointer is on screen. A virtual cursor summed from raw deltas drifts from the real one ([#3](https://github.com/Adjoint-uk/cross-control/issues/3)). Since 0.4.0 the daemon takes the real position from X11 (`QueryPointer`) when it can, and moves the pointer on each crossing (X11 `WarpPointer`, or a uinput absolute device on Wayland). That reintroduces a little display-server dependence, for the cursor only. On Wayland the position still can't be read, so detection there uses deltas.
- **Screen size is configuration.** Without the display server the daemon cannot read the resolution, so `screen_width`/`screen_height` or `[[monitors]]` must be set by hand.
- **Broad permissions.** Membership of `input` lets any process of that user read every keystroke, including passwords typed elsewhere. This is the same exposure RKVM and many input remappers ask for, but it is more than a portal grants, and it should be stated plainly in the security model.
- **Clipboard is not covered.** Clipboard access is a display-server feature, so it is handled separately (currently `arboard`).

## Alternatives considered

### XTest and X grabs

Mature and simple, but X11 only. On Wayland it only reaches XWayland windows. Rejected because most current desktops default to Wayland.

### wlroots protocols

Good on Sway and Hyprland, absent on GNOME and KDE. Rejected as the primary backend; could be added later as an optional backend for exact cursor position on wlroots.

### libei and portals

The likely long-term standard, and the only route that avoids the `input` group. Rejected for now because support varies by desktop and version and every session needs a user prompt, which conflicts with unattended start at login. Worth revisiting once the InputCapture portal is available on the major desktops.

## Revisit triggers

1. The InputCapture and RemoteDesktop portals ship in GNOME, KDE and wlroots-based desktops' stable releases, with a way to remember consent.
2. A security review judges `input` group membership unacceptable for a target deployment (for example the clinical use case).
3. Cursor drift cannot be fixed acceptably without a compositor-level position source.

## Status of the revisit triggers (2026-12-08)

Trigger 1 is partly met. InputCapture ships in GNOME 46+ and KDE Plasma 6.1+, but not in xdg-desktop-portal-wlr, and Hyprland's implementation is not yet released. For 0.5.0-beta this ADR stands unchanged. An optional InputCapture edge-detection source for GNOME and KDE is planned for 0.6.0 ([#46](https://github.com/Adjoint-uk/cross-control/issues/46)). Capture and injection would stay on evdev/uinput, and it would fall back to delta tracking where the portal is missing or consent is not given. That work amends this ADR.

