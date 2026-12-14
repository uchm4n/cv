#![cfg(feature = "standalone")]

use std::collections::BTreeSet;
use std::net::TcpListener;
use std::path::PathBuf;

use app::standalone::Settings;
use app::standalone::child::ChildConfig;
use app::standalone::ports::{Ports, probe_unavailable};

fn busy(ports: &[u16]) -> BTreeSet<u16> {
    ports.iter().copied().collect()
}

#[test]
fn ports_preserve_free_preferences() {
    let defaults = Ports::default();
    assert_eq!((defaults.http, defaults.reverb, defaults.chrome), (7000, 7001, 7002));

    // All free preferences are kept verbatim.
    assert_eq!(
        Ports::select(defaults.clone(), true, &BTreeSet::new()).unwrap(),
        defaults
    );
    assert_eq!(
        Ports::select(defaults.clone(), false, &BTreeSet::new()).unwrap(),
        defaults
    );

    // A busy HTTP preference falls back from 7004 upward (7003 is the
    // reserved Vite port); free preferences stay put.
    let ports = Ports::select(defaults.clone(), true, &busy(&[7000])).unwrap();
    assert_eq!((ports.http, ports.reverb, ports.chrome), (7004, 7001, 7002));

    // A free custom preference is reserved before fallback assignment, so
    // the fallback for a busy port never steals it.
    let custom = Ports {
        http: 7100,
        reverb: 7001,
        chrome: 7002,
    };
    let ports = Ports::select(custom, true, &busy(&[7001])).unwrap();
    assert_eq!((ports.http, ports.reverb, ports.chrome), (7100, 7004, 7002));
}

#[test]
fn ports_exhaustion_is_actionable() {
    let defaults = Ports::default();
    let busy = busy(&[7000]);
    assert!(Ports::select(defaults.clone(), false, &busy).is_err());
    assert!(Ports::select(defaults.clone(), true, &(7000..=7999).collect()).is_err());

    let error = Ports::select(defaults.clone(), true, &(7000..=7999).collect()).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("7000"), "error must name the range: {message}");
    assert!(message.contains("7999"), "error must name the range: {message}");

    // Invalid preferences are rejected, not silently repaired.
    let above_range = 7999u16 + 1;
    for invalid in [
        Ports {
            http: 7001,
            reverb: 7001,
            chrome: 7002,
        },
        Ports {
            http: 7003,
            reverb: 7001,
            chrome: 7002,
        },
        Ports {
            http: 7000 - 1,
            reverb: 7001,
            chrome: 7002,
        },
        Ports {
            http: above_range,
            reverb: 7001,
            chrome: 7002,
        },
    ] {
        assert!(
            Ports::select(invalid, true, &BTreeSet::new()).is_err(),
            "invalid preference must be rejected"
        );
    }
}

#[test]
fn probe_detects_a_live_loopback_listener() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();

    assert!(probe_unavailable(&[port]).contains(&port));

    drop(listener);
    assert!(!probe_unavailable(&[port]).contains(&port));
}

#[test]
fn probed_selection_retries_past_a_live_listener() {
    let base = (7200..7300)
        .find(|port| TcpListener::bind(("127.0.0.1", *port)).is_ok())
        .expect("a free port in the managed range");
    let listener = TcpListener::bind(("127.0.0.1", base)).unwrap();
    let preferred = Ports {
        http: base,
        reverb: 7001,
        chrome: 7002,
    };

    let selected = Ports::select_probed(preferred.clone(), true).unwrap();
    assert_ne!(selected.http, base);
    assert!((7000..=7999).contains(&selected.http));
    assert_ne!(selected.http, selected.reverb);
    assert_ne!(selected.http, selected.chrome);

    drop(listener);
    assert_eq!(Ports::select_probed(preferred, true).unwrap().http, base);
}

#[test]
fn settings_persist_port_preferences_with_defaults_for_old_files() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");

    // Files written before port preferences existed load with defaults.
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("settings.json"), br#"{"version":1,"revision":1}"#).unwrap();
    let loaded = Settings::load(&config).unwrap();
    assert_eq!(loaded.ports, Ports::default());
    assert!(loaded.port_fallback);

    let custom = Settings {
        ports: Ports {
            http: 7100,
            reverb: 7101,
            chrome: 7102,
        },
        port_fallback: false,
        ..Settings::default()
    };
    custom.write(&config, loaded.revision).unwrap();
    let reloaded = Settings::load(&config).unwrap();
    assert_eq!(reloaded.ports, custom.ports);
    assert!(!reloaded.port_fallback);
}

#[test]
fn child_ports_apply_to_every_service_address() {
    let ports = Ports {
        http: 7004,
        reverb: 7012,
        chrome: 7002,
    };
    let config = ChildConfig {
        executable: PathBuf::from("cv-rust"),
        runtime: PathBuf::from("/runtime"),
        config_file: PathBuf::from("/runtime/child.json"),
        overrides: Vec::new(),
    }
    .try_with_ports(&ports)
    .expect("valid managed ports");

    let value = |key: &str| {
        config
            .overrides
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    };
    assert_eq!(value("SERVER_HOST"), Some("127.0.0.1"));
    assert_eq!(value("SERVER_PORT"), Some("7004"));
    assert_eq!(value("APP_URL"), Some("http://127.0.0.1:7004"));
    assert_eq!(value("REVERB_SERVER_HOST"), Some("127.0.0.1"));
    assert_eq!(value("REVERB_SERVER_PORT"), Some("7012"));
    assert_eq!(value("REVERB_HOST"), Some("127.0.0.1"));
    assert_eq!(value("REVERB_PORT"), Some("7012"));
    assert_eq!(value("REVERB_SCHEME"), Some("http"));
    assert_eq!(value("REVERB_APP_ALLOWED_ORIGINS"), Some("127.0.0.1"));
    assert_eq!(value("REVERB_MAX_REQUEST_SIZE"), Some("100000"));
    assert_eq!(value("BROWSER_DEBUG_PORT"), Some("7002"));
}
