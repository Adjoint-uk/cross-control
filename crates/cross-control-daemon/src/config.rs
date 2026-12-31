//! Daemon configuration loaded from TOML.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};

use cross_control_types::event::KeyCode;
use cross_control_types::screen::{DisplayLayout, Position, ScreenGeometry};
use serde::{Deserialize, Serialize};

/// Top-level configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub daemon: DaemonConfig,
    #[serde(default)]
    pub identity: IdentityConfig,
    #[serde(default)]
    pub input: InputConfig,
    #[serde(default)]
    pub clipboard: ClipboardConfig,
    #[serde(default)]
    pub screens: Vec<ScreenConfig>,
    #[serde(default)]
    pub screen_adjacency: Vec<ScreenAdjacency>,
    /// This machine's monitors. When empty, the daemon falls back to a
    /// single monitor sized by `daemon.screen_width`/`screen_height`.
    #[serde(default)]
    pub monitors: Vec<MonitorConfig>,
    /// Peer authentication settings.
    #[serde(default)]
    pub security: SecurityConfig,
}

impl Config {
    /// This machine's display layout. Uses the explicit `[[monitors]]` list
    /// when present, otherwise a single monitor sized by the legacy
    /// `daemon.screen_width`/`screen_height` fields.
    #[must_use]
    pub fn display_layout(&self) -> DisplayLayout {
        if self.monitors.is_empty() {
            DisplayLayout::single(self.daemon.screen_width, self.daemon.screen_height)
        } else {
            DisplayLayout::new(
                self.monitors
                    .iter()
                    .map(|m| ScreenGeometry {
                        width: m.width,
                        height: m.height,
                        x: m.x,
                        y: m.y,
                    })
                    .collect(),
            )
        }
    }

    /// Checks `[daemon]` settings that would otherwise fail only at startup.
    fn validate_daemon_settings(&self) -> Result<(), String> {
        let d = &self.daemon;
        if d.bind_addr().is_none() {
            return Err(format!(
                "daemon.bind \"{}\" is not an IP address; use an address such as 0.0.0.0 (hostnames are not supported)",
                d.bind
            ));
        }
        if !is_log_level(&d.log_level) {
            return Err(format!(
                "daemon.log_level \"{}\" is not a log level; use one of error, warn, info, debug, trace, off",
                d.log_level
            ));
        }
        if d.screen_width == 0 {
            return Err("daemon.screen_width is 0; it must be > 0".to_string());
        }
        if d.screen_height == 0 {
            return Err("daemon.screen_height is 0; it must be > 0".to_string());
        }
        Ok(())
    }

    /// Every `[[screens]]` address must be `ip:port` or a bare IP (the daemon
    /// uses `daemon.port`); anything else is silently ignored at runtime. An
    /// IPv6 address can't be reached from a socket bound to an IPv4 one.
    fn validate_screen_addresses(&self) -> Result<(), String> {
        for sc in &self.screens {
            let Some(addr) = &sc.address else { continue };
            let Some(parsed) = parse_address(addr, self.daemon.port) else {
                return Err(format!(
                    "screen \"{}\": address \"{addr}\" is not an IP address or ip:port (hostnames are not supported)",
                    sc.name
                ));
            };
            if parsed.is_ipv6() && self.daemon.bind_addr().is_some_and(|b| b.is_ipv4()) {
                return Err(format!(
                    "screen \"{}\": address \"{addr}\" is IPv6, but daemon.bind \"{}\" is IPv4, so it can't be \
                     reached; set bind = \"::\"",
                    sc.name, self.daemon.bind
                ));
            }
        }
        Ok(())
    }

    /// Adjacency edges must not be self-loops, and must not give one
    /// screen two different neighbors on the same edge. Every entry also
    /// sets the way back (A right of B puts B on A's left edge), and the
    /// daemon keeps one neighbor per edge, so the ways back count too.
    ///
    /// Names in `[[screen_adjacency]]` need NOT appear in `[[screens]]`:
    /// that block exists precisely to introduce screens more than one hop
    /// away, which are not this machine's direct neighbors.
    fn validate_adjacency_edges(&self) -> Result<(), String> {
        let me = self.identity.name.as_str();
        let mut neighbors: HashMap<_, &str> = HashMap::new();
        for sc in &self.screens {
            let edge = sc.position.local_edge();
            neighbors.insert((me, edge), sc.name.as_str());
            neighbors.insert((sc.name.as_str(), edge.opposite()), me);
        }
        for adj in &self.screen_adjacency {
            let (screen, neighbor) = (adj.screen.as_str(), adj.neighbor.as_str());
            if screen == neighbor {
                return Err(format!(
                    "[[screen_adjacency]] links screen \"{screen}\" to itself"
                ));
            }
            let edge = adj.position.local_edge();
            for (from, edge, to) in [
                (screen, edge, neighbor),
                (neighbor, edge.opposite(), screen),
            ] {
                if let Some(other) = neighbors.insert((from, edge), to) {
                    if other != to {
                        return Err(format!(
                            "[[screen_adjacency]] gives screen \"{from}\" two neighbors on its {edge:?} edge: \
                             \"{other}\" and \"{to}\" (each entry also sets the way back)"
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Validate the screen layout before the daemon builds its adjacency map.
    ///
    /// The daemon derives cursor routing from `[[screens]]` and
    /// `[[screen_adjacency]]`; a typo (a dangling neighbor name, two screens
    /// on the same edge) would otherwise silently misroute the cursor. This
    /// turns those into a clear startup error instead.
    pub fn validate(&self) -> Result<(), String> {
        let me = self.identity.name.as_str();

        if self.identity.cert.is_some() != self.identity.key.is_some() {
            return Err(
                "identity.cert and identity.key must be set together (or both left out)"
                    .to_string(),
            );
        }

        validate_release_hotkey(&self.input.release_hotkey)?;

        // Every declared monitor must have a non-zero size, or edge detection
        // against the combined desktop breaks.
        for (i, m) in self.monitors.iter().enumerate() {
            if m.width == 0 || m.height == 0 {
                return Err(format!(
                    "monitor #{i} has a zero dimension ({}x{}); width and height must be > 0",
                    m.width, m.height
                ));
            }
        }

        self.validate_daemon_settings()?;
        if me.trim().is_empty() {
            return Err("identity.name is empty; set a name that identifies this machine".into());
        }
        // Peers refuse a machine whose name breaks the rules for trusted
        // names, and a screen with such a name can never match a peer.
        crate::trust::validate_name(me).map_err(|e| format!("identity.name: {e}"))?;

        // Direct neighbors: names must be present, unique, and distinct from
        // this machine.
        let mut names = HashSet::new();
        for sc in &self.screens {
            if sc.name.trim().is_empty() {
                return Err("a [[screens]] entry has an empty name".to_string());
            }
            crate::trust::validate_name(&sc.name).map_err(|e| format!("[[screens]] name: {e}"))?;
            if sc.name == me {
                return Err(format!(
                    "screen \"{}\" shares this machine's identity.name; remote screens need distinct names",
                    sc.name
                ));
            }
            if !names.insert(sc.name.as_str()) {
                return Err(format!("duplicate screen name \"{}\"", sc.name));
            }
            if let Some(fp) = &sc.fingerprint {
                crate::trust::parse_fingerprint(fp)
                    .map_err(|e| format!("screen \"{}\": {e}", sc.name))?;
            }
        }

        self.validate_screen_addresses()?;

        // Each local edge can hold at most one direct neighbor.
        let mut local_edges: HashMap<_, &str> = HashMap::new();
        for sc in &self.screens {
            let edge = sc.position.local_edge();
            if let Some(other) = local_edges.insert(edge, sc.name.as_str()) {
                return Err(format!(
                    "screens \"{other}\" and \"{}\" are both on this machine's {edge:?} edge; \
                     each edge holds at most one neighbor",
                    sc.name
                ));
            }
        }

        self.validate_adjacency_edges()?;

        // Every screen named in the adjacency graph must connect back to this
        // machine through some chain of edges — otherwise the block is dead
        // (a typo, or an island the cursor can never reach). Inverse edges are
        // implicit, so reachability is undirected. Start from this machine and
        // its direct neighbors, then expand to a fixpoint.
        let mut reachable: HashSet<&str> = HashSet::new();
        reachable.insert(me);
        for sc in &self.screens {
            reachable.insert(sc.name.as_str());
        }
        loop {
            let mut changed = false;
            for adj in &self.screen_adjacency {
                let s = reachable.contains(adj.screen.as_str());
                let n = reachable.contains(adj.neighbor.as_str());
                if s ^ n {
                    reachable.insert(adj.screen.as_str());
                    reachable.insert(adj.neighbor.as_str());
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        for adj in &self.screen_adjacency {
            for name in [&adj.screen, &adj.neighbor] {
                if !reachable.contains(name.as_str()) {
                    return Err(format!(
                        "[[screen_adjacency]] screen \"{name}\" is not connected to this \
                         machine \"{me}\" through any chain of screens"
                    ));
                }
            }
        }

        Ok(())
    }
}

/// An IP address, IPv6 with or without brackets.
fn parse_ip(text: &str) -> Option<IpAddr> {
    let bare = text
        .strip_prefix('[')
        .and_then(|t| t.strip_suffix(']'))
        .filter(|t| t.contains(':'))
        .unwrap_or(text);
    bare.parse().ok()
}

/// The socket address meant by `ip:port` or a bare IP, which gets
/// `default_port`. `None` for anything else: hostnames are not resolved.
#[must_use]
pub fn parse_address(text: &str, default_port: u16) -> Option<SocketAddr> {
    text.parse()
        .ok()
        .or_else(|| parse_ip(text).map(|ip| SocketAddr::new(ip, default_port)))
}

/// The settings in `content` that `config`, parsed from it, has no field for,
/// such as `daemon.prt` or `screens[0].adress`. They have no effect, so they
/// are usually typos.
///
/// Every field that is set is written back when `config` is serialized, so
/// what does not come back was not read.
#[must_use]
pub fn unknown_settings(content: &str, config: &Config) -> Vec<String> {
    let (Ok(given), Ok(read)) = (
        content.parse::<toml::Table>(),
        toml::Table::try_from(config),
    ) else {
        return Vec::new();
    };
    let mut unknown = Vec::new();
    collect_unknown(&given, &read, "", &mut unknown);
    unknown
}

fn collect_unknown(given: &toml::Table, read: &toml::Table, prefix: &str, out: &mut Vec<String>) {
    use toml::Value;

    for (key, value) in given {
        let path = format!("{prefix}{key}");
        match (value, read.get(key)) {
            (_, None) => out.push(path),
            (Value::Table(g), Some(Value::Table(r))) => {
                collect_unknown(g, r, &format!("{path}."), out);
            }
            (Value::Array(g), Some(Value::Array(r))) => {
                for (i, pair) in g.iter().zip(r).enumerate() {
                    if let (Value::Table(g), Value::Table(r)) = pair {
                        collect_unknown(g, r, &format!("{path}[{i}]."), out);
                    }
                }
            }
            _ => {}
        }
    }
}

/// An adjacency edge between two screens in the full screen graph.
///
/// Used by the server to know where to route the cursor when it leaves
/// a remote screen (multi-hop navigation).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenAdjacency {
    /// The screen the cursor is leaving.
    pub screen: String,
    /// The neighboring screen in the given direction.
    pub neighbor: String,
    /// The position of `neighbor` relative to `screen`.
    pub position: Position,
}

/// Daemon network and runtime settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonConfig {
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_bind")]
    pub bind: String,
    #[serde(default = "default_true")]
    pub discovery: bool,
    #[serde(default = "default_log_level")]
    pub log_level: String,
    #[serde(default = "default_screen_width")]
    pub screen_width: u32,
    #[serde(default = "default_screen_height")]
    pub screen_height: u32,
}

impl DaemonConfig {
    /// The address the daemon listens on, or `None` if `bind` is not an IP
    /// address (which [`Config::validate`] refuses).
    #[must_use]
    pub fn bind_addr(&self) -> Option<SocketAddr> {
        parse_ip(&self.bind).map(|ip| SocketAddr::new(ip, self.port))
    }
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            port: default_port(),
            bind: default_bind(),
            discovery: true,
            log_level: default_log_level(),
            screen_width: default_screen_width(),
            screen_height: default_screen_height(),
        }
    }
}

/// Machine identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityConfig {
    #[serde(default = "default_name")]
    pub name: String,
    /// TLS certificate (PEM) to use instead of the one generated in the
    /// configuration directory — e.g. issued by your own PKI or deployed by
    /// configuration management. Set together with `key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert: Option<std::path::PathBuf>,
    /// Private key (PEM) for `cert`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<std::path::PathBuf>,
}

impl Default for IdentityConfig {
    fn default() -> Self {
        Self {
            name: default_name(),
            cert: None,
            key: None,
        }
    }
}

/// Input subsystem settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputConfig {
    #[serde(default = "default_release_hotkey")]
    pub release_hotkey: Vec<String>,
    /// Which input backend to use.
    #[serde(default)]
    pub backend: InputBackend,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            release_hotkey: default_release_hotkey(),
            backend: InputBackend::default(),
        }
    }
}

/// Input backend selection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputBackend {
    /// The platform's native backend.
    #[default]
    Auto,
    /// evdev capture and uinput emulation (Linux).
    Evdev,
    /// Low-level hooks and `SendInput` (Windows).
    Windows,
    /// Quartz event taps and event posting (macOS).
    Macos,
    /// Touch no input devices: the daemon still connects, authenticates and
    /// syncs the clipboard, but neither shares nor receives keyboard and
    /// mouse. For smoke-testing deployments (containers, CI) and headless
    /// machines.
    None,
}

/// Peer authentication settings.
///
/// Every connection is mutually authenticated with TLS certificates; these
/// settings decide which certificates are trusted (see `trust.rs`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SecurityConfig {
    /// Accept and remember peers that are not yet trusted. Convenient on a
    /// network you control, but the first connection is unauthenticated:
    /// anyone reachable can become a trusted peer. Off by default — use
    /// `cross-control pair` / `cross-control trust add` instead.
    #[serde(default)]
    pub trust_on_first_use: bool,
    /// Location of the `known_peers` file. Defaults to `known_peers` in the
    /// configuration directory.
    #[serde(default)]
    pub known_peers: Option<std::path::PathBuf>,
}

/// Largest clipboard payload that fits in one protocol message, leaving room
/// for the message envelope. Clipboard content is sent in a single message,
/// so this caps `clipboard.max_size`.
pub const MAX_CLIPBOARD_SIZE: usize =
    cross_control_protocol::wire::MAX_MESSAGE_SIZE as usize - 4096;

/// Clipboard subsystem settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Largest clipboard content synced, in bytes. Values above
    /// [`MAX_CLIPBOARD_SIZE`] are treated as that.
    #[serde(default = "default_max_clipboard_size")]
    pub max_size: usize,
}

impl ClipboardConfig {
    /// `max_size`, capped at what one message can carry.
    #[must_use]
    pub fn effective_max_size(&self) -> usize {
        self.max_size.min(MAX_CLIPBOARD_SIZE)
    }
}

impl Default for ClipboardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_size: default_max_clipboard_size(),
        }
    }
}

/// One monitor attached to this machine. Position is given by the top-left
/// `x`/`y` offset within the machine's combined desktop; both default to 0
/// for a single-monitor setup.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorConfig {
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
}

/// A remote screen definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenConfig {
    pub name: String,
    #[serde(default)]
    pub address: Option<String>,
    pub position: Position,
    #[serde(default)]
    pub fingerprint: Option<String>,
}

fn default_port() -> u16 {
    24800
}

fn default_bind() -> String {
    "0.0.0.0".to_string()
}

fn default_true() -> bool {
    true
}

/// Whether `level` names a tracing level (case-insensitive).
fn is_log_level(level: &str) -> bool {
    ["error", "warn", "info", "debug", "trace", "off"]
        .iter()
        .any(|l| l.eq_ignore_ascii_case(level))
}

fn default_log_level() -> String {
    "info".to_string()
}

fn default_name() -> String {
    hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .and_then(|h| name_from_hostname(&h))
        .unwrap_or_else(|| "cross-control".to_string())
}

/// A name peers can trust, from a hostname. One that is too long, such as
/// `<long id>.local`, loses its domain, then its end.
fn name_from_hostname(hostname: &str) -> Option<String> {
    let max = crate::trust::MAX_NAME_LEN;
    let mut name = hostname.trim();
    if name.len() > max {
        name = name.split('.').next().unwrap_or_default();
        let end = (0..=name.len().min(max))
            .rev()
            .find(|&i| name.is_char_boundary(i))?;
        name = name[..end].trim_end();
    }
    crate::trust::validate_name(name).ok()?;
    Some(name.to_string())
}

/// The release hotkey must be non-empty and name only real keys, or the user
/// could never get control back from the keyboard.
fn validate_release_hotkey(hotkey: &[String]) -> Result<(), String> {
    if hotkey.is_empty() {
        return Err("input.release_hotkey must name at least one key".to_string());
    }
    for name in hotkey {
        if KeyCode::from_name(name).is_none() {
            return Err(format!(
                "input.release_hotkey has unknown key \"{name}\"; use key names such as \
                 \"LeftCtrl\", \"LeftShift\", \"Escape\" or \"F12\""
            ));
        }
    }
    Ok(())
}

fn default_release_hotkey() -> Vec<String> {
    vec![
        "LeftCtrl".to_string(),
        "LeftShift".to_string(),
        "Escape".to_string(),
    ]
}

fn default_max_clipboard_size() -> usize {
    MAX_CLIPBOARD_SIZE
}

fn default_screen_width() -> u32 {
    1920
}

fn default_screen_height() -> u32 {
    1080
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_rejects_empty_identity_name() {
        for name in ["", "   "] {
            let mut cfg = Config::default();
            cfg.identity.name = name.to_string();
            let err = cfg.validate().unwrap_err();
            assert!(err.contains("identity.name"), "{err}");
        }
        let mut cfg = Config::default();
        cfg.identity.name = "desk".to_string();
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn validate_rejects_names_that_peers_refuse() {
        let long = "x".repeat(crate::trust::MAX_NAME_LEN + 1);
        for name in ["desk ", " desk", "de\nsk", long.as_str()] {
            let mut cfg = Config::default();
            cfg.identity.name = name.to_string();
            let err = cfg.validate().unwrap_err();
            assert!(err.starts_with("identity.name:"), "{err}");
            assert!(!err.contains('\n'), "{err}");

            let mut cfg = Config::default();
            cfg.identity.name = "desk".to_string();
            cfg.screens = vec![ScreenConfig {
                name: name.to_string(),
                address: None,
                position: Position::Right,
                fingerprint: None,
            }];
            let err = cfg.validate().unwrap_err();
            assert!(err.starts_with("[[screens]] name:"), "{err}");
        }
        let mut cfg = Config::default();
        cfg.identity.name = "x".repeat(crate::trust::MAX_NAME_LEN);
        assert!(cfg.validate().is_ok());
        cfg.identity.name = "Chaise longue \u{e9}".to_string();
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn default_name_is_one_that_peers_accept() {
        let id = "sat12-dp147-976fcf19-d5bf-46c7-bb89-98a7f4c52178-0EBFE5B97404";
        assert_eq!(
            name_from_hostname(&format!("{id}.local")).as_deref(),
            Some(id)
        );
        assert_eq!(
            name_from_hostname("desk.example.org").as_deref(),
            Some("desk.example.org")
        );
        assert_eq!(name_from_hostname(&"x".repeat(80)), Some("x".repeat(64)));
        assert_eq!(
            name_from_hostname(&"\u{e9}".repeat(40)),
            Some("\u{e9}".repeat(32))
        );
        assert_eq!(name_from_hostname(""), None);
    }

    #[test]
    fn input_backend_parses_and_defaults_to_auto() {
        assert_eq!(Config::default().input.backend, InputBackend::Auto);
        let c: Config = toml::from_str("[input]\nbackend = \"none\"\n").unwrap();
        assert_eq!(c.input.backend, InputBackend::None);
        assert!(toml::from_str::<Config>("[input]\nbackend = \"wayland\"\n").is_err());
    }

    #[test]
    fn clipboard_limit_fits_in_one_message() {
        use cross_control_types::{ClipboardContent, ClipboardMessage, ControlMessage};

        let cfg = ClipboardConfig {
            enabled: true,
            max_size: 10 * 1024 * 1024,
        };
        assert_eq!(cfg.effective_max_size(), MAX_CLIPBOARD_SIZE);
        assert_eq!(
            ClipboardConfig::default().effective_max_size(),
            MAX_CLIPBOARD_SIZE
        );

        // The largest allowed payload must actually encode within the frame
        // limit, or it would be refused at send time.
        let msg = ControlMessage::Clipboard(ClipboardMessage::Data(ClipboardContent::png(
            vec![0xAB; MAX_CLIPBOARD_SIZE],
        )));
        let encoded = cross_control_protocol::wire::encode_message(&msg).unwrap();
        assert!(encoded.len() <= cross_control_protocol::wire::MAX_MESSAGE_SIZE as usize);
    }

    #[test]
    fn unknown_settings_are_named_with_their_place() {
        let text = r#"
            colour = "red"
            [daemon]
            prt = 5
            [clipbord]
            enabled = false
            [[screens]]
            name = "a"
            position = "Left"
            [[screens]]
            name = "b"
            position = "Right"
            adress = "10.0.0.2"
        "#;
        let config: Config = toml::from_str(text).unwrap();
        let mut unknown = unknown_settings(text, &config);
        unknown.sort();
        assert_eq!(
            unknown,
            ["clipbord", "colour", "daemon.prt", "screens[1].adress"]
        );
    }

    #[test]
    fn every_real_setting_is_known() {
        let text = r#"
            [daemon]
            port = 24801
            bind = "127.0.0.1"
            discovery = false
            log_level = "debug"
            screen_width = 800
            screen_height = 600
            [identity]
            name = "me"
            cert = "/c.pem"
            key = "/k.pem"
            [input]
            release_hotkey = ["F12"]
            backend = "none"
            [clipboard]
            enabled = false
            max_size = 10
            [security]
            trust_on_first_use = true
            known_peers = "/known"
            [[monitors]]
            width = 800
            height = 600
            x = 0
            y = 0
            [[screens]]
            name = "a"
            position = "Left"
            address = "10.0.0.1"
            fingerprint = "SHA256:aa"
            [[screen_adjacency]]
            screen = "a"
            neighbor = "b"
            position = "Left"
        "#;
        let config: Config = toml::from_str(text).unwrap();
        assert_eq!(unknown_settings(text, &config), Vec::<String>::new());

        let example = include_str!("../../../examples/config.toml");
        let config: Config = toml::from_str(example).unwrap();
        assert_eq!(unknown_settings(example, &config), Vec::<String>::new());
    }

    #[test]
    fn default_config_serializes() {
        let config = Config::default();
        let toml_str = toml::to_string_pretty(&config).unwrap();
        assert!(toml_str.contains("port = 24800"));
    }

    #[test]
    fn parse_example_config() {
        let toml_str = r#"
[daemon]
port = 24800
bind = "0.0.0.0"
discovery = true
log_level = "info"

[identity]
name = "workstation-left"

[input]
release_hotkey = ["LeftCtrl", "LeftShift", "Escape"]

[clipboard]
enabled = true
max_size = 10485760

[[screens]]
name = "laptop-right"
address = "192.168.1.42"
position = "Right"
fingerprint = "SHA256:abc123"
"#;
        let config: Config = toml::from_str(toml_str).unwrap();
        assert_eq!(config.daemon.port, 24800);
        assert_eq!(config.identity.name, "workstation-left");
        assert_eq!(config.screens.len(), 1);
        assert_eq!(config.screens[0].name, "laptop-right");
        assert_eq!(config.screens[0].position, Position::Right);
    }

    /// Build a screen with a name and position, no address.
    fn screen(name: &str, position: Position) -> ScreenConfig {
        ScreenConfig {
            name: name.to_string(),
            address: None,
            position,
            fingerprint: None,
        }
    }

    #[test]
    fn valid_multi_hop_layout_passes() {
        // desk: [center] -- right --> [right] -- right --> [far-right]
        let toml_str = r#"
[identity]
name = "center"

[[screens]]
name = "right"
position = "Right"

[[screen_adjacency]]
screen = "right"
neighbor = "far-right"
position = "Right"
"#;
        let config: Config = toml::from_str(toml_str).unwrap();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn default_config_validates() {
        assert!(Config::default().validate().is_ok());
    }

    #[test]
    fn bad_log_level_rejected() {
        let mut config = Config::default();
        config.daemon.log_level = "loud".to_string();
        let err = config.validate().unwrap_err();
        assert!(err.contains("daemon.log_level"), "{err}");
        config.daemon.log_level = "DEBUG".to_string();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn duplicate_screen_name_rejected() {
        let mut config = Config::default();
        config.identity.name = "center".to_string();
        config.screens = vec![
            screen("laptop", Position::Left),
            screen("laptop", Position::Right),
        ];
        let err = config.validate().unwrap_err();
        assert!(err.contains("duplicate screen name"), "{err}");
    }

    #[test]
    fn two_screens_on_same_edge_rejected() {
        let mut config = Config::default();
        config.identity.name = "center".to_string();
        config.screens = vec![screen("a", Position::Right), screen("b", Position::Right)];
        let err = config.validate().unwrap_err();
        assert!(err.contains("Right edge"), "{err}");
    }

    #[test]
    fn screen_named_like_self_rejected() {
        let mut config = Config::default();
        config.identity.name = "center".to_string();
        config.screens = vec![screen("center", Position::Left)];
        let err = config.validate().unwrap_err();
        assert!(err.contains("identity.name"), "{err}");
    }

    #[test]
    fn adjacency_reachable_through_chain_passes() {
        // center -[right]- right -[right]- far  (far is 2 hops away and is
        // introduced only by the adjacency entry, not by [[screens]]).
        let mut config = Config::default();
        config.identity.name = "center".to_string();
        config.screens = vec![screen("right", Position::Right)];
        config.screen_adjacency = vec![ScreenAdjacency {
            screen: "right".to_string(),
            neighbor: "far".to_string(),
            position: Position::Right,
        }];
        assert!(config.validate().is_ok(), "{:?}", config.validate());
    }

    #[test]
    fn orphaned_adjacency_block_rejected() {
        // An adjacency edge between two screens that never connect back to
        // this machine — a dead block, usually a typo.
        let mut config = Config::default();
        config.identity.name = "center".to_string();
        config.screens = vec![screen("right", Position::Right)];
        config.screen_adjacency = vec![ScreenAdjacency {
            screen: "island-a".to_string(),
            neighbor: "island-b".to_string(),
            position: Position::Right,
        }];
        let err = config.validate().unwrap_err();
        assert!(err.contains("not connected"), "{err}");
    }

    #[test]
    fn self_loop_adjacency_rejected() {
        let mut config = Config::default();
        config.identity.name = "center".to_string();
        config.screens = vec![screen("right", Position::Right)];
        config.screen_adjacency = vec![ScreenAdjacency {
            screen: "right".to_string(),
            neighbor: "right".to_string(),
            position: Position::Right,
        }];
        let err = config.validate().unwrap_err();
        assert!(err.contains("itself"), "{err}");
    }

    #[test]
    fn display_layout_falls_back_to_screen_dimensions() {
        let mut config = Config::default();
        config.daemon.screen_width = 2560;
        config.daemon.screen_height = 1440;
        let bb = config.display_layout().bounding_box();
        assert_eq!((bb.width, bb.height), (2560, 1440));
    }

    #[test]
    fn display_layout_uses_monitors_when_present() {
        let config = Config {
            monitors: vec![
                MonitorConfig {
                    width: 1920,
                    height: 1080,
                    x: 0,
                    y: 0,
                },
                MonitorConfig {
                    width: 1920,
                    height: 1080,
                    x: 1920,
                    y: 0,
                },
            ],
            ..Config::default()
        };
        let layout = config.display_layout();
        assert_eq!(layout.monitors.len(), 2);
        // Combined desktop is 3840 wide.
        assert_eq!(layout.bounding_box().width, 3840);
    }

    #[test]
    fn zero_daemon_port_allowed_for_ephemeral_bind() {
        // Port 0 asks the OS for a free port; the CLI integration tests rely on it.
        let mut config = Config::default();
        config.daemon.port = 0;
        assert!(config.validate().is_ok());
    }

    #[test]
    fn empty_release_hotkey_rejected() {
        let mut config = Config::default();
        config.input.release_hotkey = Vec::new();
        let err = config.validate().unwrap_err();
        assert!(err.contains("release_hotkey"), "{err}");
    }

    #[test]
    fn unknown_release_hotkey_name_rejected() {
        for bad in ["Ctrl", "F-12", "LeftControl", ""] {
            let mut config = Config::default();
            config.input.release_hotkey = vec!["LeftCtrl".to_string(), bad.to_string()];
            let err = config.validate().unwrap_err();
            assert!(err.contains(&format!("\"{bad}\"")), "{err}");
        }
        let mut config = Config::default();
        config.input.release_hotkey = vec!["LeftAlt".to_string(), "F12".to_string()];
        assert!(config.validate().is_ok());
    }

    #[test]
    fn non_ip_daemon_bind_rejected() {
        let mut config = Config::default();
        config.daemon.bind = "not-an-ip".to_string();
        let err = config.validate().unwrap_err();
        assert!(err.contains("daemon.bind"), "{err}");
    }

    #[test]
    fn ipv6_works_with_and_without_brackets() {
        for bind in ["::", "[::]"] {
            let mut config = Config::default();
            config.daemon.bind = bind.to_string();
            assert!(config.validate().is_ok(), "{bind}");
            assert_eq!(config.daemon.bind_addr().unwrap().to_string(), "[::]:24800");
        }
        for bad in ["[0.0.0.0]", "[::", "::]", "[]", "", "0.0.0.0:24800"] {
            let mut config = Config::default();
            config.daemon.bind = bad.to_string();
            assert!(config.validate().is_err(), "{bad}");
        }

        for (text, addr) in [
            ("fd00::2", "[fd00::2]:24800"),
            ("[fd00::2]", "[fd00::2]:24800"),
            ("[fd00::2]:5000", "[fd00::2]:5000"),
            ("192.0.2.1", "192.0.2.1:24800"),
            ("192.0.2.1:5000", "192.0.2.1:5000"),
        ] {
            assert_eq!(parse_address(text, 24800).unwrap().to_string(), addr);
        }
        assert_eq!(parse_address("laptop.local", 24800), None);
    }

    #[test]
    fn ipv6_screen_needs_an_ipv6_bind() {
        let config = |bind: &str| -> Config {
            toml::from_str(&format!(
                "[daemon]\nbind = \"{bind}\"\n[[screens]]\nname = \"laptop\"\nposition = \"Right\"\naddress = \"fd00::2\"\n"
            ))
            .unwrap()
        };
        let err = config("0.0.0.0").validate().unwrap_err();
        assert!(err.contains("bind = \"::\""), "{err}");
        assert!(config("::").validate().is_ok());
    }

    #[test]
    fn zero_screen_size_rejected() {
        let mut config = Config::default();
        config.daemon.screen_width = 0;
        let err = config.validate().unwrap_err();
        assert!(err.contains("daemon.screen_width"), "{err}");
        let mut config = Config::default();
        config.daemon.screen_height = 0;
        let err = config.validate().unwrap_err();
        assert!(err.contains("daemon.screen_height"), "{err}");
    }

    #[test]
    fn bad_screen_address_rejected_and_good_forms_accepted() {
        let with_addr = |a: &str| -> Config {
            toml::from_str(&format!(
                "[[screens]]\nname = \"laptop\"\nposition = \"Right\"\naddress = \"{a}\"\n"
            ))
            .unwrap()
        };
        let err = with_addr("laptop.local").validate().unwrap_err();
        assert!(err.contains("laptop"), "{err}");
        assert!(err.contains("address"), "{err}");
        assert!(with_addr("192.168.1.20").validate().is_ok());
        assert!(with_addr("192.168.1.20:24800").validate().is_ok());
    }

    #[test]
    fn zero_size_monitor_rejected() {
        let config = Config {
            monitors: vec![MonitorConfig {
                width: 1920,
                height: 0,
                x: 0,
                y: 0,
            }],
            ..Config::default()
        };
        let err = config.validate().unwrap_err();
        assert!(err.contains("zero dimension"), "{err}");
    }

    #[test]
    fn cert_without_key_or_key_without_cert_rejected() {
        let mut config = Config::default();
        config.identity.cert = Some("cert.pem".into());
        config.identity.key = None;
        let err = config.validate().unwrap_err();
        assert!(err.contains("identity.cert and identity.key"), "{err}");

        let mut config = Config::default();
        config.identity.cert = None;
        config.identity.key = Some("key.pem".into());
        let err = config.validate().unwrap_err();
        assert!(err.contains("identity.cert and identity.key"), "{err}");

        let mut config = Config::default();
        config.identity.cert = Some("cert.pem".into());
        config.identity.key = Some("key.pem".into());
        assert!(config.validate().is_ok());
    }

    #[test]
    fn empty_screen_name_rejected() {
        for name in ["", "  "] {
            let mut config = Config::default();
            config.identity.name = "center".to_string();
            config.screens = vec![screen(name, Position::Right)];
            let err = config.validate().unwrap_err();
            assert!(err.contains("empty name"), "{name:?}: {err}");
        }
    }

    #[test]
    fn bad_screen_fingerprint_rejected() {
        let mut config = Config::default();
        config.identity.name = "center".to_string();
        let mut sc = screen("right", Position::Right);
        sc.fingerprint = Some("SHA256:abc123".to_string());
        config.screens = vec![sc];
        let err = config.validate().unwrap_err();
        assert!(err.starts_with("screen \"right\":"), "{err}");
    }

    #[test]
    fn valid_screen_fingerprint_forms_pass() {
        let hex = "ab".repeat(32);
        let colons = vec!["ab"; 32].join(":");
        for fp in [
            hex.clone(),
            format!("SHA256:{hex}"),
            colons.clone(),
            format!("SHA256:{colons}"),
        ] {
            let mut config = Config::default();
            config.identity.name = "center".to_string();
            let mut sc = screen("right", Position::Right);
            sc.fingerprint = Some(fp.clone());
            config.screens = vec![sc];
            assert!(config.validate().is_ok(), "{fp}");
        }
    }

    #[test]
    fn conflicting_adjacency_edges_rejected() {
        // right's Right edge is given two different neighbors.
        let mut config = Config::default();
        config.identity.name = "center".to_string();
        config.screens = vec![screen("right", Position::Right)];
        config.screen_adjacency = vec![
            ScreenAdjacency {
                screen: "right".to_string(),
                neighbor: "far-a".to_string(),
                position: Position::Right,
            },
            ScreenAdjacency {
                screen: "right".to_string(),
                neighbor: "far-b".to_string(),
                position: Position::Right,
            },
        ];
        let err = config.validate().unwrap_err();
        assert!(err.contains("two neighbors on its Right edge"), "{err}");
    }

    fn link(screen: &str, neighbor: &str, position: Position) -> ScreenAdjacency {
        ScreenAdjacency {
            screen: screen.to_string(),
            neighbor: neighbor.to_string(),
            position,
        }
    }

    #[test]
    fn adjacency_that_overwrites_a_way_back_rejected() {
        let mut config = Config::default();
        config.identity.name = "center".to_string();
        config.screens = vec![screen("right", Position::Right)];

        // "right" is right of "center", so its Left edge leads back here.
        config.screen_adjacency = vec![link("right", "far", Position::Left)];
        let err = config.validate().unwrap_err();
        assert!(
            err.contains("\"right\" two neighbors on its Left edge: \"center\" and \"far\""),
            "{err}"
        );

        // The same clash through the way back of the second entry.
        config.screen_adjacency = vec![
            link("right", "far", Position::Right),
            link("other", "far", Position::Right),
        ];
        let err = config.validate().unwrap_err();
        assert!(
            err.contains("\"far\" two neighbors on its Left edge"),
            "{err}"
        );

        // It must not replace this machine's own neighbor either.
        config.screen_adjacency = vec![link("center", "far", Position::Right)];
        let err = config.validate().unwrap_err();
        assert!(
            err.contains("\"center\" two neighbors on its Right edge"),
            "{err}"
        );
    }

    #[test]
    fn adjacency_that_repeats_a_known_edge_passes() {
        // Writing out both directions is redundant, not a conflict.
        let mut config = Config::default();
        config.identity.name = "center".to_string();
        config.screens = vec![screen("right", Position::Right)];
        config.screen_adjacency = vec![
            link("right", "center", Position::Left),
            link("right", "far", Position::Right),
            link("far", "right", Position::Left),
        ];
        assert!(config.validate().is_ok(), "{:?}", config.validate());
    }
}
