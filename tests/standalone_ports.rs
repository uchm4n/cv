#![cfg(feature = "standalone")]

use std::collections::BTreeSet;
use std::net::TcpListener;
use std::path::PathBuf;

use app::standalone::Settings;
use app::standalone::child::ChildConfig;
use app::standalone::ports::{Ports, probe_unavailable, select_server_ports};
use app::standalone::server::ServerConfig;

fn busy(ports: &[u16]) -> BTreeSet<u16> {
    ports.iter().copied().collect()
}

#[test]
fn ports_preserve_free_preferences() {
    let defaults = Ports::default();
    assert_eq!((defaults.http, defaults.reverb, defaults.chrome), (49737, 49738, 49739));

    // All free preferences are kept verbatim.
    assert_eq!(
        Ports::select(defaults.clone(), true, &BTreeSet::new()).unwrap(),
        defaults
    );
    assert_eq!(
        Ports::select(defaults.clone(), false, &BTreeSet::new()).unwrap(),
        defaults
    );

    // A busy HTTP preference falls back to the first free managed port;
    // free preferences stay put.
    let ports = Ports::select(defaults.clone(), true, &busy(&[49737])).unwrap();
    assert_eq!((ports.http, ports.reverb, ports.chrome), (49152, 49738, 49739));

    // A free custom preference is reserved before fallback assignment, so
    // the fallback for a busy port never steals it.
    let custom = Ports {
        http: 50100,
        reverb: 49738,
        chrome: 49739,
    };
    let ports = Ports::select(custom, true, &busy(&[49738])).unwrap();
    assert_eq!((ports.http, ports.reverb, ports.chrome), (50100, 49152, 49739));
}

#[test]
fn ports_exhaustion_is_actionable() {
    let defaults = Ports::default();
    let busy = busy(&[49737]);
    assert!(Ports::select(defaults.clone(), false, &busy).is_err());
    assert!(Ports::select(defaults.clone(), true, &(49152..=65535).collect()).is_err());

    let error = Ports::select(defaults.clone(), true, &(49152..=65535).collect()).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("49152"), "error must name the range: {message}");
    assert!(message.contains("65535"), "error must name the range: {message}");

    // Invalid preferences are rejected, not silently repaired.
    for invalid in [
        Ports {
            http: 49738,
            reverb: 49738,
            chrome: 49739,
        },
        Ports {
            http: 7003,
            reverb: 49738,
            chrome: 49739,
        },
        Ports {
            http: 49151,
            reverb: 49738,
            chrome: 49739,
        },
        Ports {
            http: 0,
            reverb: 49738,
            chrome: 49739,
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
fn probe_detects_a_wildcard_listener() {
    let listener = TcpListener::bind(("0.0.0.0", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();

    assert!(probe_unavailable(&[port]).contains(&port));
    drop(listener);
    assert!(!probe_unavailable(&[port]).contains(&port));
}

#[test]
fn probed_selection_retries_past_a_live_listener() {
    let mut listener = None;
    let mut base = 0;
    for port in 50100..50200 {
        if let Ok(bound) = TcpListener::bind(("127.0.0.1", port)) {
            base = port;
            listener = Some(bound);
            break;
        }
    }
    let listener = listener.expect("a free port in the managed range");
    let preferred = Ports {
        http: base,
        reverb: 49738,
        chrome: 49739,
    };

    let selected = Ports::select_probed(preferred.clone(), true).unwrap();
    assert_ne!(selected.http, base);
    assert!((49152..=65535).contains(&selected.http));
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

    // The old default triple migrates to the dynamic-range defaults.
    std::fs::write(
        config.join("settings.json"),
        br#"{"version":1,"revision":1,"ports":{"http":7000,"reverb":7001,"chrome":7002}}"#,
    )
    .unwrap();
    let legacy = Settings::load(&config).unwrap();
    assert_eq!(legacy.ports, Ports::default());

    let custom = Settings {
        ports: Ports {
            http: 50100,
            reverb: 50101,
            chrome: 50102,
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
fn server_ports_stay_fixed_without_fallback() {
    assert_eq!(
        select_server_ports(&BTreeSet::from([49739])).unwrap().all(),
        [49737, 49738, 49739]
    );
    assert!(select_server_ports(&BTreeSet::from([49737])).is_err());
    assert!(select_server_ports(&BTreeSet::from([49738])).is_err());
    assert!(select_server_ports(&BTreeSet::from([49737, 49738])).is_err());
    assert_eq!(select_server_ports(&BTreeSet::new()).unwrap(), Ports::default());
}

#[test]
fn child_server_overrides_apply_after_ports_without_duplicates() {
    let cfg = ServerConfig::parse(
        "https://CV.example.com:443/",
        Some("https://Browser.Example.com/"),
        None,
    )
    .unwrap();
    let config = ChildConfig {
        executable: PathBuf::from("cv-rust"),
        runtime: PathBuf::from("/runtime"),
        config_file: PathBuf::from("/runtime/child.json"),
        overrides: vec![
            ("APP_URL".to_owned(), "http://127.0.0.1:1".to_owned()),
            ("SESSION_COOKIE".to_owned(), "cv_local_desktop".to_owned()),
            ("SESSION_DOMAIN".to_owned(), ".example.com".to_owned()),
            (
                "STANDALONE_REMOTE_BROWSER_URL".to_owned(),
                "https://old.example.com".to_owned(),
            ),
            ("AI_API_KEY".to_owned(), "secret-canary".to_owned()),
        ],
    }
    .try_with_ports(&Ports::default())
    .expect("valid managed ports")
    .with_server(&cfg, "0123456789abcdefdeadbeef");

    let env: std::collections::HashMap<&str, &str> = config
        .overrides
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    assert_eq!(
        env.len(),
        config.overrides.len(),
        "server overrides replace, never duplicate keys"
    );
    assert_eq!(env["STANDALONE_SERVER"], "true");
    assert_eq!(env["APP_URL"], "https://cv.example.com");
    assert_eq!(env["APP_ENV"], "production");
    assert_eq!(env["APP_DEBUG"], "false");
    assert_eq!(env["SERVER_HOST"], "127.0.0.1");
    assert_eq!(env["SERVER_PORT"], "49737");
    assert_eq!(env["REVERB_SERVER_HOST"], "127.0.0.1");
    assert_eq!(env["REVERB_SERVER_PORT"], "49738");
    assert_eq!(env["REVERB_HOST"], "127.0.0.1");
    assert_eq!(env["REVERB_PORT"], "49738");
    assert_eq!(env["REVERB_SCHEME"], "http");
    assert_eq!(env["REVERB_APP_ALLOWED_ORIGINS"], "cv.example.com");
    assert_eq!(env["SESSION_SECURE_COOKIE"], "true");
    assert_eq!(env["SESSION_COOKIE"], "__Host-cv_0123456789abcdef");
    assert_eq!(env["SESSION_HTTP_ONLY"], "true");
    assert_eq!(env["SESSION_PATH"], "/");
    assert_eq!(env["SESSION_SAME_SITE"], "strict");
    assert_eq!(env["SESSION_EXPIRE_ON_CLOSE"], "false");
    assert_eq!(env["SESSION_LIFETIME"], "1440");
    assert_eq!(env["SESSION_DRIVER"], "database");
    assert_eq!(env["CACHE_STORE"], "database");
    assert_eq!(env["QUEUE_CONNECTION"], "database");
    assert_eq!(env["WORKFLOW_STORE"], "database");
    assert_eq!(env["BROADCAST_CONNECTION"], "reverb");
    assert_eq!(env["STANDALONE_REMOTE_BROWSER_URL"], "https://browser.example.com");
    assert_eq!(env["BROWSER_DEBUG_PORT"], "49739");
    assert!(!env.contains_key("SESSION_DOMAIN"), "server cookie is host-only");
    assert_eq!(env["AI_API_KEY"], "secret-canary");

    let no_browser = ServerConfig::parse("https://cv.example.com", None, None)
        .unwrap()
        .with_session_lifetime(45);
    let config = ChildConfig {
        executable: PathBuf::from("cv-rust"),
        runtime: PathBuf::from("/runtime"),
        config_file: PathBuf::from("/runtime/child.json"),
        overrides: vec![
            (
                "STANDALONE_REMOTE_BROWSER_URL".to_owned(),
                "https://old.example.com".to_owned(),
            ),
            ("SESSION_DOMAIN".to_owned(), ".example.com".to_owned()),
        ],
    }
    .try_with_ports(&Ports::default())
    .unwrap()
    .with_server(&no_browser, "short-id");
    let env: std::collections::HashMap<&str, &str> = config
        .overrides
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    assert!(!env.contains_key("STANDALONE_REMOTE_BROWSER_URL"));
    assert!(!env.contains_key("SESSION_DOMAIN"));
    assert_eq!(env["SESSION_COOKIE"], "__Host-cv_short-id");
    assert_eq!(env["SESSION_LIFETIME"], "45");
}

#[test]
fn child_ports_apply_to_every_service_address() {
    let ports = Ports {
        http: 49800,
        reverb: 49801,
        chrome: 49802,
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
    assert_eq!(value("SERVER_PORT"), Some("49800"));
    assert_eq!(value("APP_URL"), Some("http://127.0.0.1:49800"));
    assert_eq!(value("REVERB_SERVER_HOST"), Some("127.0.0.1"));
    assert_eq!(value("REVERB_SERVER_PORT"), Some("49801"));
    assert_eq!(value("REVERB_HOST"), Some("127.0.0.1"));
    assert_eq!(value("REVERB_PORT"), Some("49801"));
    assert_eq!(value("REVERB_SCHEME"), Some("http"));
    assert_eq!(value("REVERB_APP_ALLOWED_ORIGINS"), Some("127.0.0.1"));
    assert_eq!(value("REVERB_MAX_REQUEST_SIZE"), Some("100000"));
    assert_eq!(value("BROWSER_DEBUG_PORT"), Some("49802"));
}
