//! `doctor`: check that this machine is ready to run cross-control, and say
//! how to fix what is not. Meant for first-time setup and bring-up on real
//! hardware, where device permissions and layout/trust mismatches are the
//! usual problems.

use std::net::UdpSocket;
use std::path::Path;

use cross_control_daemon::config::{Config, InputBackend};
use cross_control_daemon::setup;
use cross_control_daemon::status::{status_file_path, RefusedPeer, StatusSnapshot, UntrustedPeer};
use cross_control_types::PROTOCOL_VERSION;
use serde::Serialize;
use serde_json::json;

use crate::exit;
use crate::Ctx;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Serialize)]
pub struct Check {
    pub name: &'static str,
    pub status: Status,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

impl Check {
    fn ok(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            status: Status::Ok,
            detail: detail.into(),
            fix: None,
        }
    }
    fn warn(name: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            name,
            status: Status::Warn,
            detail: detail.into(),
            fix: Some(fix.into()),
        }
    }
    fn fail(name: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            name,
            status: Status::Fail,
            detail: detail.into(),
            fix: Some(fix.into()),
        }
    }
}

/// Run every check. Exit code 1 if any check failed (warnings pass).
pub fn run(ctx: &Ctx) -> u8 {
    let mut checks = Vec::new();

    let config = match ctx.config() {
        Ok(config) => {
            checks.push(config_check(ctx, &config));
            Some(config)
        }
        Err(e) => {
            checks.push(Check::fail(
                "config",
                format!("{e:#}"),
                "fix the file, then re-check with `cross-control config check`",
            ));
            None
        }
    };

    if let Some(config) = &config {
        checks.push(identity_check(config));
        checks.extend(trust_checks(config));
        checks.extend(input_checks(config.input.backend));
        checks.push(port_check(config));
    }
    checks.push(clipboard_check());
    checks.push(session_check());
    let snapshot = running_snapshot();
    checks.push(protocol_check(
        snapshot.as_ref().map(|s| s.refused.as_slice()),
    ));
    checks.extend(
        snapshot
            .as_ref()
            .and_then(|s| untrusted_check(&s.untrusted)),
    );

    let portal = input_capture_portal();
    if let Some(availability) = portal {
        checks.push(portal_check(availability));
    }

    let failed = checks.iter().any(|c| c.status == Status::Fail);
    if ctx.json {
        Ctx::print_json(&json!({
            "ok": !failed,
            "input_capture_portal": portal.map(PortalAvailability::as_str),
            "checks": checks,
        }));
    } else {
        for check in &checks {
            let mark = match check.status {
                Status::Ok => "ok  ",
                Status::Warn => "warn",
                Status::Fail => "FAIL",
            };
            println!("[{mark}] {:<10} {}", check.name, check.detail);
            if let Some(fix) = &check.fix {
                for line in fix.lines() {
                    println!("{:18}{line}", "");
                }
            }
        }
        println!();
        if failed {
            println!("Some checks failed; fix those before starting the daemon.");
        } else {
            println!("Ready.");
        }
    }
    if failed {
        exit::ERROR
    } else {
        exit::OK
    }
}

fn config_check(ctx: &Ctx, config: &Config) -> Check {
    let path = ctx.config_file();
    if !path.exists() {
        return Check::warn(
            "config",
            format!("no config file at {} (using defaults)", path.display()),
            format!(
                "create it with your [identity] name and [[screens]] layout; see {}",
                example_config(&path)
            ),
        );
    }
    if config.screens.is_empty() {
        return Check::warn(
            "config",
            format!(
                "{}: no [[screens]] — the cursor has nowhere to go",
                path.display()
            ),
            "add a [[screens]] entry for each neighbouring machine",
        );
    }
    Check::ok(
        "config",
        format!(
            "{} — \"{}\", {} neighbour(s)",
            path.display(),
            config.identity.name,
            config.screens.len()
        ),
    )
}

/// Where to find an example configuration: the copy the install scripts put
/// next to `config`, or the one on GitHub.
fn example_config(config: &Path) -> String {
    let example = config.with_file_name("config.example.toml");
    if example.exists() {
        example.display().to_string()
    } else {
        "https://github.com/Adjoint-uk/cross-control/blob/main/examples/config.toml".to_string()
    }
}

fn identity_check(config: &Config) -> Check {
    let cert = setup::identity_cert_path(config, &setup::config_dir());
    match std::fs::read_to_string(&cert)
        .ok()
        .and_then(|pem| cross_control_certgen::fingerprint_from_pem(&pem).ok())
    {
        Some(fp) => Check::ok("identity", fp),
        None if config.identity.cert.is_some() => Check::fail(
            "identity",
            format!(
                "configured certificate {} is missing or invalid",
                cert.display()
            ),
            "check identity.cert / identity.key in the config",
        ),
        None => Check::warn(
            "identity",
            "not created yet",
            "run `cross-control identity` (also created on first start)",
        ),
    }
}

fn trust_checks(config: &Config) -> Vec<Check> {
    let store = super::trust_store(config);
    let entries = match store.entries() {
        Ok(entries) => entries,
        Err(e) => {
            return vec![Check::fail(
                "trust",
                format!("{e}"),
                format!("check {}", store.known_peers_path().display()),
            )]
        }
    };
    let mut checks = Vec::new();
    if config.security.trust_on_first_use {
        checks.push(Check::warn(
            "trust",
            "trust_on_first_use is on: unknown machines are trusted automatically",
            "turn it off once machines are paired",
        ));
    } else if entries.is_empty() {
        checks.push(Check::warn(
            "trust",
            "no trusted machines: every peer will be refused",
            "`cross-control pair <address>` or `cross-control trust add <name> <fingerprint>`",
        ));
    } else {
        checks.push(Check::ok(
            "trust",
            format!("{} trusted machine(s)", entries.len()),
        ));
    }
    if !config.security.trust_on_first_use {
        for screen in &config.screens {
            if !entries.iter().any(|e| e.name == screen.name) {
                checks.push(Check::warn(
                    "trust",
                    format!(
                        "neighbour \"{}\" is in the layout but not trusted",
                        screen.name
                    ),
                    format!(
                        "on \"{}\" run `cross-control identity`, then here: \
                         `cross-control trust add \"{}\" <fingerprint>`",
                        screen.name, screen.name
                    ),
                ));
            }
        }
    }
    checks
}

fn input_checks(backend: InputBackend) -> Vec<Check> {
    if backend == InputBackend::None {
        return vec![Check::warn(
            "input",
            "backend is \"none\": keyboard and mouse are neither shared nor received",
            "set [input] backend = \"auto\" on machines with a keyboard and mouse",
        )];
    }
    native_input_checks()
}

#[cfg(all(feature = "linux", target_os = "linux"))]
fn native_input_checks() -> Vec<Check> {
    use cross_control_input::linux::capture::EvdevCapture;
    use cross_control_types::DeviceCapability;

    let mut checks = Vec::new();
    let group_fix = "sudo usermod -aG input $USER   (then log out and back in)";

    // Readable event devices.
    let events: Vec<_> = std::fs::read_dir("/dev/input")
        .map(|dir| {
            dir.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with("event"))
                })
                .collect()
        })
        .unwrap_or_default();
    let readable = events
        .iter()
        .filter(|p| std::fs::File::open(p).is_ok())
        .count();
    if events.is_empty() {
        checks.push(Check::fail(
            "devices",
            "no /dev/input/event* devices",
            "this machine has no input devices visible (container or VM without passthrough?)",
        ));
    } else if readable == 0 {
        checks.push(Check::fail(
            "devices",
            format!("{} input devices, none readable by this user", events.len()),
            group_fix,
        ));
    } else {
        let found = EvdevCapture::enumerate_devices();
        let keyboards = found
            .iter()
            .filter(|(_, d)| d.capabilities.contains(&DeviceCapability::Keyboard))
            .count();
        let mice = found
            .iter()
            .filter(|(_, d)| d.capabilities.contains(&DeviceCapability::RelativeMouse))
            .count();
        let names: Vec<_> = found.iter().map(|(_, d)| d.name.clone()).collect();
        let detail = format!(
            "{keyboards} keyboard(s), {mice} mouse/mice ({readable}/{} devices readable): {}",
            events.len(),
            names.join(", ")
        );
        if keyboards == 0 || mice == 0 {
            checks.push(Check::warn(
                "devices",
                detail,
                if readable < events.len() {
                    group_fix
                } else {
                    "connect a keyboard and mouse"
                },
            ));
        } else {
            checks.push(Check::ok("devices", detail));
        }
    }

    // uinput, for receiving input from peers.
    let uinput = std::path::Path::new("/dev/uinput");
    let uinput_fix = "sudo modprobe uinput\n\
         echo 'KERNEL==\"uinput\", MODE=\"0660\", GROUP=\"input\"' | sudo tee /etc/udev/rules.d/99-uinput.rules\n\
         sudo udevadm control --reload-rules && sudo udevadm trigger";
    if !uinput.exists() {
        checks.push(Check::fail("uinput", "/dev/uinput not found", uinput_fix));
    } else if std::fs::OpenOptions::new()
        .write(true)
        .open(uinput)
        .is_err()
    {
        checks.push(Check::fail(
            "uinput",
            "/dev/uinput is not writable by this user",
            uinput_fix,
        ));
    } else {
        checks.push(Check::ok("uinput", "/dev/uinput writable"));
    }
    checks
}

#[cfg(all(feature = "windows", windows))]
fn native_input_checks() -> Vec<Check> {
    vec![
        Check::ok(
            "input",
            "Windows low-level hooks and SendInput (no device permissions needed)",
        ),
        Check::warn(
            "input",
            "input cannot reach elevated (administrator) windows, UAC prompts or the lock screen",
            "run the programs you control without elevation; this is a Windows limit for user processes",
        ),
    ]
}

#[cfg(all(feature = "macos", target_os = "macos"))]
fn native_input_checks() -> Vec<Check> {
    let have = cross_control_input::macos::permissions();
    let settings = "System Settings → Privacy & Security";
    let exe = std::env::current_exe()
        .map_or_else(|_| "cross-control".to_string(), |p| p.display().to_string());
    let mut checks = Vec::new();
    checks.push(if have.listen {
        Check::ok("input", "Input Monitoring granted (capture)")
    } else {
        Check::fail(
            "input",
            "no Input Monitoring permission: keyboard and mouse cannot be captured",
            format!("{settings} → Input Monitoring: add and enable {exe}\n(the first `cross-control start` also shows the prompt)"),
        )
    });
    checks.push(if have.post {
        Check::ok("input", "Accessibility granted (control and grab)")
    } else {
        Check::fail(
            "input",
            "no Accessibility permission: input cannot be injected or grabbed",
            format!("{settings} → Accessibility: add and enable {exe}"),
        )
    });
    checks.push(Check::warn(
        "input",
        "input cannot reach the login window or secure text fields (password prompts)",
        "this is a macOS protection that applies to every event tap",
    ));
    checks
}

#[cfg(not(any(
    all(feature = "linux", target_os = "linux"),
    all(feature = "windows", windows),
    all(feature = "macos", target_os = "macos")
)))]
fn native_input_checks() -> Vec<Check> {
    vec![Check::fail(
        "input",
        "no native input backend for this platform yet",
        "set [input] backend = \"none\" to run headless",
    )]
}

fn port_check(config: &Config) -> Check {
    let Some(addr) = config.daemon.bind_addr() else {
        return Check::fail(
            "port",
            format!(
                "daemon.bind \"{}\" is not an IP address",
                config.daemon.bind
            ),
            "set [daemon] bind to an address such as 0.0.0.0",
        );
    };
    match UdpSocket::bind(addr) {
        Ok(_) => Check::ok("port", format!("UDP {addr} is free")),
        Err(_) if daemon_running() => Check::ok(
            "port",
            format!("UDP {addr} is in use by the running daemon"),
        ),
        Err(e) => Check::fail(
            "port",
            format!("cannot bind UDP {addr}: {e}"),
            "another program uses the port; set [daemon] port to another value",
        ),
    }
}

fn daemon_running() -> bool {
    std::fs::read_to_string(setup::pid_file_path())
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .is_some_and(crate::process::is_alive)
}

fn clipboard_check() -> Check {
    match cross_control_clipboard::ArboardClipboard::new() {
        Ok(_) => Check::ok("clipboard", "available"),
        Err(e) => Check::warn(
            "clipboard",
            format!("unavailable ({e}): clipboard will not sync"),
            "run inside a graphical session (DISPLAY / WAYLAND_DISPLAY set)",
        ),
    }
}

/// Whether the desktop offers the `InputCapture` portal. Information only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
enum PortalAvailability {
    Available,
    NotAvailable,
    Unknown,
}

impl PortalAvailability {
    fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::NotAvailable => "not_available",
            Self::Unknown => "unknown",
        }
    }
}

/// Classify the output of `gdbus introspect` on the desktop portal object.
/// Output with no `interface` lines at all is not introspection data, so it
/// is "unknown" rather than "not available".
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_portal_introspection(output: &str) -> PortalAvailability {
    let mut saw_interface = false;
    for line in output.lines() {
        if let Some(name) = line.trim().strip_prefix("interface ") {
            saw_interface = true;
            let name = name.trim_end_matches('{').trim();
            if name == "org.freedesktop.portal.InputCapture" {
                return PortalAvailability::Available;
            }
        }
    }
    if saw_interface {
        PortalAvailability::NotAvailable
    } else {
        PortalAvailability::Unknown
    }
}

/// `None` when not applicable (not Linux/Wayland). Missing `gdbus`, no session
/// bus or a hung call all give `Unknown`, never an error.
#[cfg(target_os = "linux")]
fn input_capture_portal() -> Option<PortalAvailability> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    if std::env::var("XDG_SESSION_TYPE").ok()?.as_str() != "wayland" {
        return None;
    }
    let Ok(mut child) = Command::new("gdbus")
        .args([
            "introspect",
            "--session",
            "--dest",
            "org.freedesktop.portal.Desktop",
            "--object-path",
            "/org/freedesktop/portal/desktop",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Some(PortalAvailability::Unknown);
    };
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) | Err(_) => return Some(PortalAvailability::Unknown),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Some(PortalAvailability::Unknown);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        use std::io::Read;
        let _ = stdout.read_to_string(&mut out);
    }
    Some(parse_portal_introspection(&out))
}

#[cfg(not(target_os = "linux"))]
fn input_capture_portal() -> Option<PortalAvailability> {
    None
}

fn portal_check(availability: PortalAvailability) -> Check {
    let detail = match availability {
        PortalAvailability::Available => "InputCapture portal available (information only)",
        PortalAvailability::NotAvailable => "InputCapture portal not available (information only)",
        PortalAvailability::Unknown => "InputCapture portal: can't tell (information only)",
    };
    Check::ok("portal", detail)
}

fn session_check() -> Check {
    let kind = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    match kind.as_str() {
        "wayland" | "x11" => Check::ok("session", kind),
        "" => Check::ok("session", "unknown (XDG_SESSION_TYPE unset)"),
        other => Check::ok("session", other.to_string()),
    }
}

/// The running daemon's status snapshot, if it is running and has written
/// one.
fn running_snapshot() -> Option<StatusSnapshot> {
    super::daemon::running_pid()?;
    let json = std::fs::read_to_string(status_file_path()).ok()?;
    StatusSnapshot::from_json(&json).ok()
}

/// Warn about machines the running daemon refused for lack of trust. Only a
/// warning: refusing a stranger is what it should do.
fn untrusted_check(untrusted: &[UntrustedPeer]) -> Option<Check> {
    if untrusted.is_empty() {
        return None;
    }
    let list = untrusted
        .iter()
        .map(|u| format!("\"{}\" at {}", u.name, u.address))
        .collect::<Vec<_>>()
        .join(", ");
    Some(Check::warn(
        "trust",
        format!("the daemon refused machines it does not trust: {list}"),
        "if one is yours, `cross-control status` prints the command that trusts it",
    ))
}

fn protocol_check(refused: Option<&[RefusedPeer]>) -> Check {
    let ours = format!(
        "{PROTOCOL_VERSION} (cross-control {})",
        env!("CARGO_PKG_VERSION")
    );
    match refused {
        Some(refused) if !refused.is_empty() => {
            let list = refused
                .iter()
                .map(|r| {
                    let who = r.name.clone().unwrap_or_else(|| r.address.clone());
                    format!("{who} speaks {}", r.protocol)
                })
                .collect::<Vec<_>>()
                .join(", ");
            Check::fail(
                "protocol",
                format!("this machine speaks {ours}; refused: {list}"),
                "install the same cross-control release on every machine",
            )
        }
        _ => Check::ok("protocol", ours),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_check_fails_when_a_peer_was_refused() {
        assert_eq!(protocol_check(None).status, Status::Ok);
        assert_eq!(protocol_check(Some(&[])).status, Status::Ok);
        let refused = [RefusedPeer {
            name: Some("old".to_string()),
            address: "10.1.1.1:24800".to_string(),
            protocol: "0.2".to_string(),
            local_protocol: PROTOCOL_VERSION.to_string(),
        }];
        let check = protocol_check(Some(&refused));
        assert_eq!(check.status, Status::Fail);
        assert!(check.detail.contains("old speaks 0.2"), "{}", check.detail);
    }

    #[test]
    fn example_config_is_the_installed_copy_or_the_one_on_github() {
        let dir = std::env::temp_dir().join(format!("cc-doctor-example-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config.toml");
        assert!(example_config(&config).starts_with("https://github.com/"));
        let example = dir.join("config.example.toml");
        std::fs::write(&example, "").unwrap();
        assert_eq!(example_config(&config), example.display().to_string());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refused_strangers_are_a_warning() {
        assert!(untrusted_check(&[]).is_none());
        let stranger = UntrustedPeer {
            name: "laptop".to_string(),
            address: "10.1.1.1:24800".to_string(),
            fingerprint: "SHA256:aa".to_string(),
            reason: cross_control_daemon::status::UntrustedReason::Unknown,
        };
        let check = untrusted_check(&[stranger]).unwrap();
        assert_eq!(check.status, Status::Warn);
        assert!(check.detail.contains("\"laptop\" at 10.1.1.1:24800"));
    }

    #[test]
    fn portal_introspection_is_classified() {
        let present = "node /org/freedesktop/portal/desktop {\n  interface org.freedesktop.portal.Settings {\n  };\n  interface org.freedesktop.portal.InputCapture {\n  };\n};\n";
        let absent = "node /org/freedesktop/portal/desktop {\n  interface org.freedesktop.portal.Settings {\n  };\n};\n";
        assert_eq!(
            parse_portal_introspection(present),
            PortalAvailability::Available
        );
        assert_eq!(
            parse_portal_introspection(absent),
            PortalAvailability::NotAvailable
        );
        assert_eq!(
            parse_portal_introspection("Error: no such name\n\x00junk"),
            PortalAvailability::Unknown
        );
        assert_eq!(parse_portal_introspection(""), PortalAvailability::Unknown);
    }

    #[test]
    fn headless_backend_is_a_warning_not_a_failure() {
        let checks = input_checks(InputBackend::None);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, Status::Warn);
    }

    #[test]
    fn untrusted_neighbour_is_flagged() {
        let config: Config = toml::from_str(
            "[identity]\nname = \"a\"\n[security]\nknown_peers = \"/nonexistent/kp\"\n\
             [[screens]]\nname = \"b\"\nposition = \"Right\"\n",
        )
        .unwrap();
        let checks = trust_checks(&config);
        assert!(checks
            .iter()
            .any(|c| c.status == Status::Warn && c.detail.contains("\"b\"")));
    }
}
