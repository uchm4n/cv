use std::collections::BTreeSet;
use std::net::TcpListener;

use serde::{Deserialize, Serialize};

use super::StandaloneError;

/// First and last managed listener ports: the IANA dynamic/private range,
/// which carries no registered internet services.
pub const FIRST: u16 = 49152;
pub const LAST: u16 = 65535;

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
            http: 49737,
            reverb: 49738,
            chrome: 49739,
        }
    }
}

impl Ports {
    pub fn all(&self) -> [u16; 3] {
        [self.http, self.reverb, self.chrome]
    }

    /// Upgrade the pre-49737 default triple once on load so existing
    /// installations leave the AirPlay-conflicted port 7000 automatically.
    pub(crate) fn migrate_legacy_defaults(&mut self) {
        if (self.http, self.reverb, self.chrome) == (7000, 7001, 7002) {
            *self = Self::default();
        }
    }

    /// Pick effective ports deterministically: every free preference is kept
    /// (and reserved first); a busy preference fails unless `fallback` is on,
    /// in which case it receives the first free managed port from 49152
    /// upward, never another service's chosen port.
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
            if !(FIRST..=LAST).contains(&port) {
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

/// Server mode pins HTTP 49737 and Reverb 49738 with no fallback; a busy
/// service port aborts startup. Chrome 49739 is preserved for later verified
/// adoption and never forces an HTTP/Reverb fallback.
pub fn select_server_ports(excluded: &BTreeSet<u16>) -> Result<Ports, StandaloneError> {
    let ports = Ports::default();
    if excluded.contains(&ports.http) || excluded.contains(&ports.reverb) {
        return Err(StandaloneError::PortsExhausted);
    }
    ports.validate()?;
    Ok(ports)
}

/// Fallback candidates in assignment order.
fn fallback_candidates() -> impl Iterator<Item = u16> {
    FIRST..=LAST
}

/// Both loopback and wildcard IPv4 binds must succeed: a wildcard listener
/// such as macOS AirPlay Receiver on 7000 can coexist with a loopback bind
/// while answering request that land on the port when no loopback listener
/// is active.
fn port_available(port: u16) -> bool {
    let loopback_ok = TcpListener::bind(("127.0.0.1", port)).is_ok();
    let wildcard_ok = TcpListener::bind(("0.0.0.0", port)).is_ok();
    loopback_ok && wildcard_ok
}

/// The subset of `ports` that cannot be bound on loopback and wildcard IPv4
/// right now. Any bind failure counts as unavailable; this is a
/// point-in-time probe, not a reservation.
pub fn probe_unavailable(ports: &[u16]) -> BTreeSet<u16> {
    ports.iter().copied().filter(|port| !port_available(*port)).collect()
}
