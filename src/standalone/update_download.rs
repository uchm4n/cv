use std::collections::HashSet;

use super::updates::{Failure, Target};

pub fn expected_digest(sums: &[u8], target: Target) -> Result<[u8; 32], Failure> {
    let mut remaining = HashSet::from(Target::ALL.map(Target::asset_name));
    let mut expected = None;
    for line in std::str::from_utf8(sums).map_err(|_| Failure::Integrity)?.lines() {
        let (hash, name) = line.split_once("  ").ok_or(Failure::Integrity)?;
        if !remaining.remove(name) || hash.len() != 64 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(Failure::Integrity);
        }
        if name == target.asset_name() {
            expected = Some(hash);
        }
    }

    let hash = expected.ok_or(Failure::Integrity)?;
    let mut digest = [0; 32];
    for (i, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hash[i * 2..i * 2 + 2], 16).map_err(|_| Failure::Integrity)?;
    }
    Ok(digest)
}

pub fn allowed_cdn(url: &url::Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("release-assets.githubusercontent.com")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}
