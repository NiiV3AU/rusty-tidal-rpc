use windows::core::{PCWSTR, w};

pub(crate) const APP_DISPLAY_NAME: &str = "Rusty TIDAL RPC";
pub(crate) const DEFAULT_DISCORD_APP_ID: &str = "1587273421790908549";
pub(crate) const UPSTREAM_DISCORD_APP_ID: &str = "584458858731405315";
pub(crate) const USER_AGENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));
pub(crate) const DIAGNOSTICS_DIR_NAME: &str = "rusty-tidal-rpc";

pub(crate) const SINGLE_INSTANCE_MUTEX: PCWSTR = w!("Local\\rusty-tidal-rpc-single-instance");
pub(crate) const REG_APP_KEY: PCWSTR = w!(r"Software\rusty-tidal-rpc");
pub(crate) const LEGACY_REG_APP_KEYS: [PCWSTR; 2] = [
    w!(r"Software\tidal-rpc-rust"),
    w!(r"Software\tidal-discord-rpc"),
];
pub(crate) const REG_AUTOSTART_VAL: PCWSTR = w!("RustyTidalRpc");
pub(crate) const LEGACY_REG_AUTOSTART_VALS: [PCWSTR; 2] =
    [w!("TidalRpcRust"), w!("TidalDiscordRpc")];
pub(crate) const TRAY_HOST_WINDOW_CLASS: PCWSTR = w!("RustyTidalRpcTrayHost");
pub(crate) const FLYOUT_WINDOW_CLASS: PCWSTR = w!("RustyTidalRpcFlyout");
pub(crate) const FLYOUT_WINDOW_TITLE: PCWSTR = w!("Rusty TIDAL RPC");
