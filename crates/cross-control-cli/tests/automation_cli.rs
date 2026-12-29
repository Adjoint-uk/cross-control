//! The CLI as configuration management drives it: `--json` output, exit
//! codes, and idempotent commands. Each test runs the real binary against a
//! private config/runtime directory.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

struct Home(PathBuf);

impl Home {
    fn new(tag: &str) -> Self {
        // Short: the control socket lives under it, and macOS limits socket
        // paths to 104 bytes (its temp dir alone is ~50).
        let tag: String = tag.chars().take(4).collect();
        let dir = std::env::temp_dir().join(format!(
            "cc{tag}{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        ));
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::create_dir_all(dir.join("run")).unwrap();
        Self(dir)
    }

    fn config_dir(&self) -> PathBuf {
        self.0.join("config/cross-control")
    }

    /// Run the binary; returns (exit code, stdout, stderr).
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_cross-control"))
            .args(args)
            .env("CROSS_CONTROL_CONFIG_DIR", self.config_dir())
            .env("CROSS_CONTROL_RUNTIME_DIR", self.0.join("run"))
            .env_remove("RUST_LOG")
            .output()
            .expect("run cross-control");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// Run with `--json`, expecting `code`; returns the parsed document.
    fn json(&self, args: &[&str], code: i32) -> Value {
        let mut full = args.to_vec();
        full.push("--json");
        let (got, stdout, stderr) = self.run(&full);
        assert_eq!(got, code, "{args:?}: stdout={stdout} stderr={stderr}");
        serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("{args:?}: stdout is not JSON ({e}): {stdout}"))
    }

    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.0.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn identity_is_created_once_and_stable() {
    let home = Home::new("identity");
    let first = home.json(&["identity"], 0);
    assert_eq!(first["created"], true);
    let fp = first["fingerprint"].as_str().unwrap().to_string();
    assert!(fp.starts_with("SHA256:"), "{fp}");
    assert!(home.config_dir().join("cross-control.key").exists());

    let second = home.json(&["identity"], 0);
    assert_eq!(
        second["created"], false,
        "second run must not create anything"
    );
    assert_eq!(second["fingerprint"], fp.as_str());
    assert_eq!(second["machine_id"], first["machine_id"]);
}

#[test]
fn identity_uses_configured_certificate() {
    let home = Home::new("pki");
    let cert = cross_control_certgen::generate_certificate("issued").unwrap();
    let cert_path = home.write("pki/host.crt", &cert.cert_pem);
    let key_path = home.write("pki/host.key", &cert.key_pem);
    let config = home.write(
        "custom.toml",
        &format!(
            // Literal strings: Windows paths contain backslashes.
            "[identity]\nname = \"desk\"\ncert = '{}'\nkey = '{}'\n",
            s(&cert_path),
            s(&key_path)
        ),
    );

    let id = home.json(&["identity", "--config", s(&config)], 0);
    assert_eq!(id["name"], "desk");
    assert_eq!(id["fingerprint"], cert.fingerprint.as_str());
    assert!(
        !home.config_dir().join("cross-control.crt").exists(),
        "must not generate a certificate when one is configured"
    );
}

#[test]
fn config_check_gates_invalid_files() {
    let home = Home::new("check");
    let good = home.write(
        "good.toml",
        "[identity]\nname = \"a\"\n\n[[screens]]\nname = \"b\"\nposition = \"Right\"\n",
    );
    let doc = home.json(&["config", "check", s(&good)], 0);
    assert_eq!(doc["valid"], true);
    assert_eq!(doc["screens"], 1);

    // Two neighbours on the same edge: invalid layout.
    let bad = home.write(
        "bad.toml",
        "[identity]\nname = \"a\"\n\n[[screens]]\nname = \"b\"\nposition = \"Right\"\n\n\
         [[screens]]\nname = \"c\"\nposition = \"Right\"\n",
    );
    let (code, _, stderr) = home.run(&["config", "check", s(&bad)]);
    assert_eq!(code, 4, "{stderr}");
    assert!(stderr.contains("Right"), "{stderr}");

    let (code, _, _) = home.run(&["config", "check", "/no/such/file.toml"]);
    assert_eq!(code, 4, "a missing explicit config is a config error");

    // Half-configured certificate.
    let half = home.write("half.toml", "[identity]\nname = \"a\"\ncert = \"/x.crt\"\n");
    let (code, _, _) = home.run(&["config", "check", s(&half)]);
    assert_eq!(code, 4);
}

#[test]
fn config_check_warns_about_settings_that_do_not_exist() {
    let home = Home::new("typo");
    let path = home.write(
        "typo.toml",
        "[identity]\nname = \"a\"\n\n[clipbord]\nenabled = false\n",
    );
    let (code, _, stderr) = home.run(&["config", "check", s(&path)]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stderr.contains("unknown setting `clipbord`"), "{stderr}");

    let doc = home.json(&["config", "check", s(&path)], 0);
    assert_eq!(doc["unknown_settings"], serde_json::json!(["clipbord"]));
}

#[test]
fn explicit_missing_config_refuses_to_run() {
    let home = Home::new("missing");
    let (code, _, stderr) = home.run(&["identity", "--config", "/no/such/config.toml"]);
    assert_eq!(code, 4, "{stderr}");
    assert!(stderr.contains("not found"), "{stderr}");
}

#[test]
fn trust_add_and_remove_report_changes() {
    let home = Home::new("trust");
    let peer = cross_control_certgen::generate_certificate("peer").unwrap();
    let fp = peer.fingerprint.as_str();

    assert_eq!(
        home.json(&["trust", "add", "laptop", fp], 0)["changed"],
        true
    );
    assert_eq!(
        home.json(&["trust", "add", "laptop", fp], 0)["changed"],
        false,
        "re-adding the same entry must be a no-op"
    );

    let list = home.json(&["trust", "list"], 0);
    let trusted = list["trusted"].as_array().unwrap();
    assert_eq!(trusted.len(), 1);
    assert_eq!(trusted[0]["name"], "laptop");
    assert_eq!(trusted[0]["fingerprint"], fp);
    assert_eq!(trusted[0]["source"], "known_peers");
    assert!(list["self"]["fingerprint"]
        .as_str()
        .unwrap()
        .starts_with("SHA256:"));

    assert_eq!(
        home.json(&["trust", "remove", "laptop"], 0)["changed"],
        true
    );
    assert_eq!(
        home.json(&["trust", "remove", "laptop"], 0)["changed"],
        false
    );
    assert_eq!(
        home.json(&["trust", "list"], 0)["trusted"],
        Value::Array(vec![])
    );

    let (code, _, _) = home.run(&["trust", "add", "laptop", "SHA256:nope"]);
    assert_eq!(code, 1, "an invalid fingerprint is an error");
}

/// A machine pinned in config.toml can still connect after `trust remove`, so
/// the command must not say that it is no longer trusted.
#[test]
fn trust_remove_says_when_a_config_pin_still_trusts_the_machine() {
    let home = Home::new("pinned");
    let peer = cross_control_certgen::generate_certificate("peer").unwrap();
    let fp = peer.fingerprint.as_str();
    home.write(
        "config/cross-control/config.toml",
        &format!("[[screens]]\nname = \"laptop\"\nposition = \"Right\"\nfingerprint = \"{fp}\"\n"),
    );
    home.json(&["trust", "add", "laptop", fp], 0);

    // First it is in known_peers too, then only pinned.
    for listed in [true, false] {
        let (code, stdout, stderr) = home.run(&["trust", "remove", "laptop"]);
        assert_eq!(code, 0, "{stderr}");
        assert_eq!(stdout.contains("Removed"), listed, "{stdout}");
        assert!(stdout.contains("STILL TRUSTED"), "{stdout}");
        assert!(!stdout.contains("No longer trusting"), "{stdout}");
        let left = home.json(&["trust", "list"], 0);
        assert_eq!(left["trusted"][0]["source"], "config");
    }

    // Without a pin the plain message is right.
    home.json(&["trust", "add", "desktop", fp], 0);
    let (_, stdout, _) = home.run(&["trust", "remove", "desktop"]);
    assert!(
        stdout.contains("No longer trusting \"desktop\""),
        "{stdout}"
    );
}

#[test]
fn status_and_stop_report_not_running() {
    let home = Home::new("status");
    let doc = home.json(&["status"], 3);
    assert_eq!(doc["running"], false);
    assert_eq!(doc["peers"], Value::Array(vec![]));

    let (code, _, _) = home.run(&["status"]);
    assert_eq!(code, 3, "plain status follows the same exit code");

    let (code, _, stderr) = home.run(&["stop"]);
    assert_eq!(code, 3, "{stderr}");
}

/// The real daemon, headless: `start` runs, a second `start` is refused,
/// `status` sees it, and `stop` shuts it down cleanly over the control
/// channel and waits for it to exit.
#[test]
fn daemon_starts_once_and_stops_gracefully() {
    let home = Home::new("lifecycle");
    let config = home.write(
        "etc/cc.toml",
        "[identity]\nname = \"lifecycle\"\n\
         [daemon]\nbind = \"127.0.0.1\"\nport = 0\ndiscovery = false\n\
         [input]\nbackend = \"none\"\n\
         [clipboard]\nenabled = false\n",
    );
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_cross-control"))
        .args(["start", "--config", s(&config)])
        .env("CROSS_CONTROL_CONFIG_DIR", home.config_dir())
        .env("CROSS_CONTROL_RUNTIME_DIR", home.0.join("run"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("start the daemon");

    // Wait for it to come up.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let (code, _, _) = home.run(&["status"]);
        if code == 0 {
            break;
        }
        assert!(
            daemon.try_wait().unwrap().is_none(),
            "the daemon exited during startup"
        );
        assert!(
            std::time::Instant::now() < deadline,
            "the daemon never started"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    let (code, _, stderr) = home.run(&["start", "--config", s(&config)]);
    assert_ne!(code, 0, "a second daemon must not start");
    assert!(stderr.contains("already running"), "{stderr}");

    let doc = home.json(&["stop"], 0);
    assert_eq!(doc["graceful"], true, "{doc}");
    assert_eq!(doc["stopped"], daemon.id());
    // `stop` returns only once the daemon has gone, and it exited cleanly.
    let status = daemon
        .try_wait()
        .unwrap()
        .expect("daemon still running after stop");
    assert!(status.success(), "{status}");

    let (code, _, _) = home.run(&["status"]);
    assert_eq!(code, 3);
}

// macOS gets a launchd agent instead of a systemd unit.
#[cfg(target_os = "macos")]
#[test]
fn service_unit_is_a_launch_agent_running_this_binary_with_config() {
    let home = Home::new("service");
    let config = home.write("etc/cc.toml", "[identity]\nname = \"a\"\n");
    let (code, plist, stderr) = home.run(&["service", "unit", "--config", s(&config)]);
    assert_eq!(code, 0, "{stderr}");
    let exe = std::fs::canonicalize(env!("CARGO_BIN_EXE_cross-control")).unwrap();
    assert!(
        plist.contains("<key>Label</key><string>uk.adjoint.cross-control</string>"),
        "{plist}"
    );
    assert!(
        plist.contains(&format!("<string>{}</string>", s(&exe))),
        "{plist}"
    );
    assert!(plist.contains("<string>--config</string>"), "{plist}");
    assert!(
        plist.contains(s(&std::fs::canonicalize(&config).unwrap())),
        "{plist}"
    );
}

// systemd units are Linux-only.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn service_unit_runs_this_binary_with_config() {
    let home = Home::new("service");
    let config = home.write("etc/cc.toml", "[identity]\nname = \"a\"\n");
    let (code, unit, stderr) = home.run(&["service", "unit", "--config", s(&config)]);
    assert_eq!(code, 0, "{stderr}");
    let exe = std::fs::canonicalize(env!("CARGO_BIN_EXE_cross-control")).unwrap();
    let exec_line = unit
        .lines()
        .find(|l| l.starts_with("ExecStart="))
        .expect("unit has ExecStart");
    assert!(exec_line.contains(s(&exe)), "{exec_line}");
    assert!(exec_line.contains("--config"), "{exec_line}");
    assert!(exec_line.contains(s(&std::fs::canonicalize(&config).unwrap())));
}

#[test]
fn json_output_is_not_polluted_by_logs() {
    // Logs go to stderr; stdout must be exactly one JSON document even with
    // verbose logging.
    let home = Home::new("logs");
    let out = Command::new(env!("CARGO_BIN_EXE_cross-control"))
        .args(["identity", "--json"])
        .env("CROSS_CONTROL_CONFIG_DIR", home.config_dir())
        .env("CROSS_CONTROL_RUNTIME_DIR", home.0.join("run"))
        .env("RUST_LOG", "debug")
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str::<Value>(&stdout).expect("stdout is pure JSON");
}

#[test]
fn doctor_reports_checks_and_fails_only_on_failures() {
    let home = Home::new("doctor");
    let peer = cross_control_certgen::generate_certificate("peer").unwrap();
    let config = home.write(
        "doctor.toml",
        "[identity]\nname = \"a\"\n[daemon]\nport = 0\n[input]\nbackend = \"none\"\n\
         [[screens]]\nname = \"b\"\nposition = \"Right\"\n",
    );

    // Neighbour "b" is not trusted yet: a warning, not a failure.
    let doc = home.json(&["doctor", "--config", s(&config)], 0);
    assert_eq!(doc["ok"], true);
    let checks = doc["checks"].as_array().unwrap();
    assert!(checks
        .iter()
        .any(|c| c["name"] == "trust" && c["status"] == "warn" && c["fix"].is_string()));

    home.run(&[
        "trust",
        "add",
        "b",
        &peer.fingerprint,
        "--config",
        s(&config),
    ]);
    let doc = home.json(&["doctor", "--config", s(&config)], 0);
    assert!(doc["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["name"] == "trust" && c["status"] == "ok"));

    // An invalid config is a failure: exit 1, ok = false.
    let bad = home.write("bad.toml", "[identity\n");
    let doc = home.json(&["doctor", "--config", s(&bad)], 1);
    assert_eq!(doc["ok"], false);
}
