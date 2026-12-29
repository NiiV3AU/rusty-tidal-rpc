use std::fmt;

use anyhow::{Context, Result};
use serde::{Deserialize, Deserializer, Serializer, de::IgnoredAny, ser::Error as _};

use crate::platform::{diagnostics, dpapi};

/// Confidential text that never shows up in debug output.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Secret(String);

impl Secret {
    pub(crate) fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

fn encrypt(secret: &Secret) -> Result<String> {
    use fmt::Write as _;

    let encrypted = dpapi::protect(secret.expose().as_bytes())?;
    let mut hex = String::with_capacity(encrypted.len() * 2);
    for byte in encrypted {
        write!(hex, "{byte:02x}")?;
    }
    Ok(hex)
}

fn decrypt(hex: &str) -> Result<Secret> {
    let encrypted = hex
        .as_bytes()
        .chunks(2)
        .map(|pair| {
            let digits = str::from_utf8(pair)?;
            Ok(u8::from_str_radix(digits, 16)?)
        })
        .collect::<Result<Vec<u8>>>()
        .context("Invalid hex data")?;
    Ok(Secret(String::from_utf8(dpapi::unprotect(&encrypted)?)?))
}

#[expect(
    clippy::ref_option,
    reason = "`#[serde(with)]` passes a reference to the field"
)]
pub(super) fn serialize<S: Serializer>(
    secret: &Option<Secret>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match secret {
        Some(secret) => serializer.serialize_str(&encrypt(secret).map_err(S::Error::custom)?),
        None => serializer.serialize_none(),
    }
}

/// Treats unreadable data as missing, so that it cannot discard the other settings.
pub(super) fn deserialize<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Secret>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Encrypted(String),
        Other(IgnoredAny),
    }

    let Stored::Encrypted(hex) = Stored::deserialize(deserializer)? else {
        return Ok(None);
    };
    Ok(decrypt(&hex)
        .inspect_err(|err| {
            diagnostics::log_warn("config", &format!("Stored secret is unreadable: {err:#}"));
        })
        .ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_hides_the_value() {
        assert_eq!(format!("{:?}", Secret::new("hunter2")), "Secret(..)");
    }

    #[test]
    fn encrypted_text_round_trips() {
        let secret = Secret::new("s3cret=");
        let hex = encrypt(&secret).expect("encrypt");
        assert!(!hex.contains("s3cret"));
        assert_eq!(decrypt(&hex).expect("decrypt"), secret);
        assert!(decrypt("zz").is_err());
        assert!(decrypt("ü").is_err());
    }
}
