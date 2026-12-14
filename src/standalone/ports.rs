use std::collections::BTreeSet;
use std::net::TcpListener;

use serde::{Deserialize, Serialize};

use super::StandaloneError;

/// First and last managed listener ports (7000-7999 inclusive).
pub const FIRST: u16 = 7000;
pub const LAST: u16 = 7999;
/// Vite's development-server port; reserved, never handed to another service.
pub const RESERVED_VITE: u16 = 7003;
/// Fallback assignment starts here after all preferred ports are reserved.
pub const FALLBACK_FIRST: u16 = 7004;

/// Preferred managed ports, persisted in settings. Effective ports (after
/// fallback for busy preferences) are never written back over these.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ports {
    pub http: u16,
    pub reverb: u16,
    pub chrome: u16,
}

impl Default for Ports {
    fn default() -> Self {
        Self {
            http: 7000,
            reverb: 7001,
            chrome: 7002,
        }
    }
}

impl Ports {
    pub fn all(&self) -> [u16; 3] {
        [self.http, self.reverb, self.chrome]
    }

    /// Pick effective ports deterministically: every free preference is kept
    /// (and reserved first); a busy preference fails unless `fallback` is on,
    /// in which case it receives the first free port from 7004 upward, then
    /// the unused lower ports, never the reserved Vite port or another
    /// service's chosen port.
    pub fn select(preferred: Ports, fallback: bool, unavailable: &BTreeSet<u16>) -> Result<Ports, StandaloneError> {
        preferred.validate()?;

        let mut reserved: BTreeSet<u16> = preferred
            .all()
            .iter()
            .filter(|port| !unavailable.contains(port))
            .copied()
            .collect();

        let mut pick = |port: u16| -> Result<u16, StandaloneError> {
            if !unavailable.contains(&port) {
                return Ok(port);
            }
            if !fallback {
                return Err(StandaloneError::PortsExhausted);
            }
            fallback_candidates()
                .find(|candidate| !unavailable.contains(candidate) && !reserved.contains(candidate))
                .ok_or(StandaloneError::PortsExhausted)
                .inspect(|candidate| {
                    reserved.insert(*candidate);
                })
        };

        Ok(Ports {
            http: pick(preferred.http)?,
            reverb: pick(preferred.reverb)?,
            chrome: pick(preferred.chrome)?,
        })
    }

    /// Probe actual loopback listeners, select, then re-probe the chosen
    /// ports: a listener that raced the first probe joins the exclusion set
    /// and selection retries. Probing only proves a port free at that
    /// instant; the supervisor still retries a generation on a verified
    /// bind conflict.
    pub fn select_probed(preferred: Ports, fallback: bool) -> Result<Ports, StandaloneError> {
        preferred.validate()?;

        let mut unavailable = probe_unavailable(&preferred.all());
        let mut selected = Self::select(preferred.clone(), fallback, &unavailable)?;
        loop {
            let raced: BTreeSet<u16> = probe_unavailable(&selected.all())
                .difference(&unavailable)
                .copied()
                .collect();
            if raced.is_empty() {
                return Ok(selected);
            }
            unavailable.extend(raced);
            selected = Self::select(preferred.clone(), fallback, &unavailable)?;
        }
    }

    pub(crate) fn validate(&self) -> Result<(), StandaloneError> {
        let ports = self.all();
        for port in ports {
            if !(FIRST..=LAST).contains(&port) || port == RESERVED_VITE {
                return Err(StandaloneError::InvalidPorts);
            }
        }
        let unique: BTreeSet<u16> = ports.iter().copied().collect();
        if unique.len() != ports.len() {
            return Err(StandaloneError::InvalidPorts);
        }
        Ok(())
    }
}

/// Fallback candidates in assignment order: 7004 upward, then the unused
/// lower ports, excluding the reserved Vite port.
fn fallback_candidates() -> impl Iterator<Item = u16> {
    (FALLBACK_FIRST..=LAST)
        .chain(FIRST..FALLBACK_FIRST)
        .filter(|port| *port != RESERVED_VITE)
}

/// The subset of `ports` that cannot be bound on loopback right now. Any
/// bind failure counts as unavailable; this is a point-in-time probe, not a
/// reservation.
pub fn probe_unavailable(ports: &[u16]) -> BTreeSet<u16> {
    ports
        .iter()
        .copied()
        .filter(|port| TcpListener::bind(("127.0.0.1", *port)).is_err())
        .collect()
}
