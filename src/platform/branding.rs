use windows::core::{PCWSTR, w};

pub(crate) const APP_DISPLAY_NAME: &str = "TIDAL RPC (Rust)";
pub(crate) const DEFAULT_DISCORD_APP_ID: &str = "584458858731405315";
pub(crate) const USER_AGENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));
pub(crate) const DIAGNOSTICS_DIR_NAME: &str = "tidal-rpc-rust";

pub(crate) const SINGLE_INSTANCE_MUTEX: PCWSTR = w!("Local\\tidal-rpc-rust-single-instance");
pub(crate) const REG_APP_KEY: PCWSTR = w!(r"Software\tidal-rpc-rust");
pub(crate) const LEGACY_REG_APP_KEY: PCWSTR = w!(r"Software\tidal-discord-rpc");
pub(crate) const REG_AUTOSTART_VAL: PCWSTR = w!("TidalRpcRust");
pub(crate) const LEGACY_REG_AUTOSTART_VAL: PCWSTR = w!("TidalDiscordRpc");
pub(crate) const FLYOUT_WINDOW_CLASS: PCWSTR = w!("TidalRpcRustFlyout");
pub(crate) const FLYOUT_WINDOW_TITLE: PCWSTR = w!("TIDAL RPC (Rust)");
