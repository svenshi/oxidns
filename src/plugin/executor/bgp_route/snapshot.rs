// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! On-disk snapshot of the lease table.
//!
//! GoBGP keeps its RIB in memory only and the executor's leases live in memory
//! too, so a restart of either side would otherwise leave a window with no
//! routes until clients happen to query again. The snapshot closes that window:
//! a restarted executor re-injects what it knew before, then resumes normal
//! learning.
//!
//! Format is tab separated, one lease per line:
//!
//! ```text
//! # oxidns bgp_route snapshot v1
//! 10.0.0.1	1799999999	a.example,b.example
//! 10.0.0.2	-	a.example
//! ```
//!
//! `-` means "never expires".

use std::fs;
use std::net::IpAddr;
use std::path::Path;

use crate::infra::error::Result;

const HEADER: &str = "# oxidns bgp_route snapshot v1";

/// One restored lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Entry {
    pub(super) address: IpAddr,
    pub(super) expires_at: Option<u64>,
    pub(super) domains: Vec<String>,
}

/// Read a snapshot. A missing or unreadable file yields an empty list so a cold
/// start still works.
pub(super) fn load(path: &str) -> Vec<Entry> {
    let path = Path::new(path);
    if !path.is_file() {
        return Vec::new();
    }
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "failed to read bgp_route snapshot");
            return Vec::new();
        }
    };

    let mut entries = Vec::new();
    for line in content.lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split('\t');
        let (Some(raw_address), Some(raw_expires)) = (fields.next(), fields.next()) else {
            continue;
        };
        let Ok(address) = raw_address.trim().parse::<IpAddr>() else {
            continue;
        };
        let expires_at = match raw_expires.trim() {
            "-" | "" => None,
            raw => raw.parse::<u64>().ok(),
        };
        let domains = fields
            .next()
            .map(|raw| {
                raw.split(',')
                    .map(|item| item.trim().to_string())
                    .filter(|item| !item.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        entries.push(Entry {
            address,
            expires_at,
            domains,
        });
    }
    entries
}

/// Write the snapshot atomically.
pub(super) fn save(path: &str, entries: &[(IpAddr, Option<u64>, Vec<String>)]) -> Result<()> {
    let target = Path::new(path);
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let mut body = String::from(HEADER);
    body.push('\n');
    for (address, expires_at, domains) in entries {
        let expires = match expires_at {
            Some(value) => value.to_string(),
            None => "-".to_string(),
        };
        body.push_str(&format!(
            "{}\t{}\t{}\n",
            address,
            expires,
            domains.join(",")
        ));
    }

    // Write-then-rename so a crash mid-write cannot truncate the previous copy.
    let temporary = target.with_extension("tmp");
    fs::write(&temporary, body)?;
    fs::rename(&temporary, target)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("bgp_route.txt");
        let path_str = path.to_string_lossy().to_string();

        let entries = vec![
            (
                "10.0.0.1".parse::<IpAddr>().expect("ip"),
                Some(1_799_999_999),
                vec!["a.example".to_string(), "b.example".to_string()],
            ),
            ("10.0.0.2".parse::<IpAddr>().expect("ip"), None, vec![]),
        ];
        save(&path_str, &entries).expect("save");

        let loaded = load(&path_str);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].address, entries[0].0);
        assert_eq!(loaded[0].expires_at, Some(1_799_999_999));
        assert_eq!(loaded[0].domains, vec!["a.example", "b.example"]);
        assert_eq!(loaded[1].expires_at, None);
    }

    #[test]
    fn missing_file_is_empty() {
        assert!(load("/nonexistent/oxidns/bgp_route.txt").is_empty());
    }

    #[test]
    fn malformed_lines_are_skipped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("bgp_route.txt");
        fs::write(
            &path,
            "# header\ngarbage\n10.0.0.1\t1799999999\ta.example\n",
        )
        .expect("write");
        let loaded = load(&path.to_string_lossy());
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].domains, vec!["a.example"]);
    }
}
