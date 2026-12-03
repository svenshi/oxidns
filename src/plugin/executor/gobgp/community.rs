// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! BGP community encoding.
//!
//! A community is two `u16` halves packed into one `u32` on the wire, so
//! `65001:100` becomes `65001 << 16 | 100`.

use crate::infra::error::{DnsError, Result};

/// Parse `ASN:value` into the 4-byte community representation.
pub(crate) fn encode(raw: &str) -> Result<u32> {
    let (asn, value) = raw
        .split_once(':')
        .ok_or_else(|| DnsError::config(format!("community `{raw}` must use ASN:value form")))?;
    let asn: u16 = asn
        .trim()
        .parse()
        .map_err(|_| DnsError::config(format!("community `{raw}` has an invalid ASN")))?;
    let value: u16 = value
        .trim()
        .parse()
        .map_err(|_| DnsError::config(format!("community `{raw}` has an invalid value")))?;
    Ok((u32::from(asn) << 16) | u32::from(value))
}

/// Render a community back to `ASN:value` for logs and snapshots.
pub(crate) fn format(raw: u32) -> String {
    format!("{}:{}", raw >> 16, raw & 0xffff)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let encoded = encode("65001:100").expect("valid community");
        assert_eq!(encoded, (65001 << 16) | 100);
        assert_eq!(format(encoded), "65001:100");
    }

    #[test]
    fn rejects_bad_input() {
        assert!(encode("65001").is_err());
        assert!(encode("70000:1").is_err());
        assert!(encode("1:99999").is_err());
    }
}
