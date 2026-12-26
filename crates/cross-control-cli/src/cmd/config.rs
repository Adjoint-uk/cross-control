//! `config check`.

use std::path::PathBuf;

use cross_control_daemon::config::unknown_settings;
use cross_control_daemon::setup;
use serde_json::json;

use crate::exit;
use crate::Ctx;

/// Validate a configuration file. An invalid or missing file is an error
/// with exit code 4, so it can gate a deployment (e.g. Ansible's
/// `validate:`) before the daemon is restarted with it. A setting that does
/// not exist is only warned about, so a file written for a newer release
/// still loads.
pub fn check(ctx: &Ctx, path: Option<PathBuf>) -> anyhow::Result<u8> {
    let path = path.unwrap_or_else(|| ctx.config_file());
    let config = setup::load_config(Some(&path.to_string_lossy()))?;
    if ctx.json {
        let unknown = std::fs::read_to_string(&path)
            .map(|text| unknown_settings(&text, &config))
            .unwrap_or_default();
        Ctx::print_json(&json!({
            "valid": true,
            "path": path,
            "name": config.identity.name,
            "screens": config.screens.len(),
            "unknown_settings": unknown,
        }));
    } else {
        println!("{}: OK", path.display());
    }
    Ok(exit::OK)
}
