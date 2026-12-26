use std::io::{Read, Write};
use std::net::TcpListener;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use app::services::browser::{BrowserHandle, BrowserIdentity, BrowserSettings, BrowserWindow, owned_browser};

const FOREIGN_ID: &str = "FOREIGN-BROWSER-ID";
const STUB_ID: &str = "STUB-BROWSER-ID";

fn settings(profile_dir: PathBuf, executable: Option<PathBuf>, debug_port: u16) -> BrowserSettings {
    BrowserSettings {
        window: BrowserWindow::Headless,
        profile_dir,
        executable,
        ws_url: None,
        debug_port,
        timeout: Duration::from_secs(10),
        settle: Duration::from_millis(10),
        no_sandbox: false,
        user_agent: None,
    }
}

/// A loopback listener advertising someone else's browser on a CDP port.
struct ForeignCdp {
    port: u16,
    version_probes: Arc<AtomicUsize>,
    page_commands: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    accept: Option<std::thread::JoinHandle<()>>,
}

impl Drop for ForeignCdp {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

fn start_foreign() -> ForeignCdp {
    start_foreign_on(0)
}

fn start_foreign_on(port: u16) -> ForeignCdp {
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let version_probes = Arc::new(AtomicUsize::new(0));
    let page_commands = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let probes = version_probes.clone();
    let commands = page_commands.clone();
    let stop_thread = stop.clone();

    let accept = std::thread::spawn(move || {
        while !stop_thread.load(Ordering::SeqCst) {
            let stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(_) => break,
            };
            let mut stream = stream;
            let probes = probes.clone();
            let commands = commands.clone();
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut request = [0_u8; 8192];
                let read = stream.read(&mut request).unwrap_or(0);
                let text = String::from_utf8_lossy(&request[..read]);

                if text.contains("/json/version") {
                    probes.fetch_add(1, Ordering::SeqCst);
                    let body = serde_json::json!({
                        "Browser": "ForeignChrome/1.0",
                        "Protocol-Version": "1.3",
                        "User-Agent": "ForeignChrome/1.0",
                        "V8-Version": "1",
                        "WebKit-Version": "1",
                        "webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/devtools/browser/{FOREIGN_ID}"),
                    })
                    .to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                } else {
                    // Any websocket upgrade or other CDP traffic is a page command
                    // sent to a browser we do not own.
                    commands.fetch_add(1, Ordering::SeqCst);
                    let _ =
                        stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
            });
        }
    });

    ForeignCdp {
        port,
        version_probes,
        page_commands,
        stop,
        accept: Some(accept),
    }
}

#[tokio::test]
async fn unowned_cdp_listener_is_never_attached() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let foreign = start_foreign();
    let settings = settings(profile, None, foreign.port);

    assert!(owned_browser(&settings).await.unwrap().is_none());
    assert_eq!(foreign.page_commands.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn browser_missing_preserves_http_mode() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let missing = PathBuf::from("/nonexistent-cv-chrome/chrome");
    let settings = settings(profile.clone(), Some(missing.clone()), 0);

    assert!(owned_browser(&settings).await.unwrap().is_none());

    // HTTP mode never needs a browser executable or a valid window.
    let config = app::config::services::Scan {
        fetcher: "http".into(),
        window: "not-a-window".into(),
        profile_dir: profile.to_string_lossy().into_owned(),
        executable: Some(missing.to_string_lossy().into_owned()),
        ws_url: None,
        debug_port: 7002,
        timeout_seconds: 30,
        settle_ms: 1200,
        no_sandbox: false,
        user_agent: None,
    };
    assert!(matches!(
        app::services::job_scan::fetcher::Fetcher::from_config(&config, dir.path()),
        Ok(app::services::job_scan::fetcher::Fetcher::Http(_))
    ));
}

#[cfg(unix)]
const STUB_CHROME: &str = r##"#!/usr/bin/env python3
import base64, hashlib, json, os, socketserver, struct, sys, time

COUNT_FILE = __COUNT_FILE__
LOG_FILE = __LOG_FILE__
PID_FILE = __PID_FILE__
BROWSER_ID = __BROWSER_ID__

port = 0
for arg in sys.argv[1:]:
    if arg.startswith("--remote-debugging-port="):
        port = int(arg.split("=", 1)[1])
with open(COUNT_FILE, "a") as f:
    f.write("launch\n")
with open(PID_FILE, "a") as f:
    f.write(str(os.getpid()) + "\n")

def result_for(method):
    if method == "Target.getTargets" and os.path.exists(COUNT_FILE + ".hang-pages"):
        time.sleep(30)
        return {"targetInfos": []}
    if method == "Browser.getVersion":
        return {"protocolVersion": "1.3", "product": "FakeChrome/1.0", "revision": "1", "userAgent": "FakeChrome/1.0", "jsVersion": "13"}
    if method == "Target.getTargets":
        return {"targetInfos": []}
    if method == "Target.getBrowserContexts":
        return {"browserContextIds": []}
    if method == "Target.createBrowserContext":
        return {"browserContextId": "FAKE_CONTEXT"}
    if method == "Target.createTarget":
        return {"targetId": "FAKE_TARGET"}
    return {}

class Conn:
    def __init__(self, sock):
        self.sock = sock
        self.buf = b""
    def exact(self, n):
        while len(self.buf) < n:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise EOFError
            self.buf += chunk
        out, self.buf = self.buf[:n], self.buf[n:]
        return out
    def frame(self):
        h = self.exact(2)
        opcode = h[0] & 0x0F
        masked = h[1] & 0x80
        ln = h[1] & 0x7F
        if ln == 126:
            ln = struct.unpack(">H", self.exact(2))[0]
        elif ln == 127:
            ln = struct.unpack(">Q", self.exact(8))[0]
        mask = self.exact(4) if masked else None
        payload = bytearray(self.exact(ln))
        if mask:
            for i in range(ln):
                payload[i] ^= mask[i % 4]
        return opcode, bytes(payload)
    def send(self, opcode, payload):
        header = bytes([0x80 | opcode])
        ln = len(payload)
        if ln < 126:
            header += bytes([ln])
        elif ln < 65536:
            header += bytes([126]) + struct.pack(">H", ln)
        else:
            header += bytes([127]) + struct.pack(">Q", ln)
        self.sock.sendall(header + payload)

def handle_ws(conn):
    try:
        while True:
            opcode, payload = conn.frame()
            if opcode == 8:
                break
            if opcode == 9:
                conn.send(0x8A, payload)
                continue
            if opcode not in (1, 2):
                continue
            msg = json.loads(payload.decode())
            method = msg.get("method", "")
            with open(LOG_FILE, "a") as f:
                f.write(method + "\n")
            resp = json.dumps({"id": msg.get("id"), "result": result_for(method)}).encode()
            conn.send(1, resp)
    except Exception:
        pass

class Handler(socketserver.BaseRequestHandler):
    def handle(self):
        self.request.settimeout(60)
        conn = Conn(self.request)
        while b"\r\n\r\n" not in conn.buf:
            chunk = self.request.recv(65536)
            if not chunk:
                return
            conn.buf += chunk
        head, conn.buf = conn.buf.split(b"\r\n\r\n", 1)
        lines = head.decode("iso-8859-1").split("\r\n")
        parts = lines[0].split(" ")
        path = parts[1] if len(parts) > 1 else "/"
        headers = {}
        for line in lines[1:]:
            if ":" in line:
                k, v = line.split(":", 1)
                headers[k.strip().lower()] = v.strip()
        if path.startswith("/json/version"):
            body = json.dumps({
                "Browser": "FakeChrome/1.0",
                "Protocol-Version": "1.3",
                "User-Agent": "FakeChrome/1.0",
                "V8-Version": "13",
                "WebKit-Version": "537",
                "webSocketDebuggerUrl": f"ws://127.0.0.1:{port}/devtools/browser/{BROWSER_ID}",
            }).encode()
            resp = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: " + str(len(body)).encode() + b"\r\n\r\n" + body
            self.request.sendall(resp)
            # Chrome keeps the socket open even when the request says Connection: close.
            if os.path.exists(COUNT_FILE + ".keep-alive"):
                self.request.recv(1)
            return
        if headers.get("upgrade", "").lower() == "websocket":
            key = headers.get("sec-websocket-key", "")
            accept = base64.b64encode(hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()).decode()
            resp = f"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n".encode()
            self.request.sendall(resp)
            handle_ws(conn)
            return
        self.request.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]")

class Server(socketserver.ThreadingTCPServer):
    daemon_threads = True
    allow_reuse_address = True

Server(("127.0.0.1", port), Handler).serve_forever()
"##;

#[cfg(unix)]
fn stub_chrome(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let script = dir.join("fake-chrome.py");
    let text = STUB_CHROME
        .replace(
            "__COUNT_FILE__",
            &serde_json::to_string(&dir.join("launches").to_string_lossy()).unwrap(),
        )
        .replace(
            "__LOG_FILE__",
            &serde_json::to_string(&dir.join("methods").to_string_lossy()).unwrap(),
        )
        .replace(
            "__PID_FILE__",
            &serde_json::to_string(&dir.join("browser-pids").to_string_lossy()).unwrap(),
        )
        .replace("__BROWSER_ID__", &serde_json::to_string(STUB_ID).unwrap());
    std::fs::write(&script, text).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

#[cfg(unix)]
fn slow_chrome(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let script = dir.join("slow-chrome.py");
    let text = r##"#!/usr/bin/env python3
import os, time
with open(__COUNT_FILE__, "a") as f:
    f.write("launch\n")
with open(__PID_FILE__, "a") as f:
    f.write(str(os.getpid()) + "\n")
time.sleep(30)
"##
    .replace(
        "__COUNT_FILE__",
        &serde_json::to_string(&dir.join("launches").to_string_lossy()).unwrap(),
    )
    .replace(
        "__PID_FILE__",
        &serde_json::to_string(&dir.join("slow.pid").to_string_lossy()).unwrap(),
    );
    std::fs::write(&script, text).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

#[cfg(unix)]
fn launched_browsers(count_file: &Path) -> usize {
    std::fs::read_to_string(count_file)
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

#[cfg(unix)]
fn kill(pid: u32) {
    let _ = std::process::Command::new("kill")
        .arg(pid.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(all(unix, feature = "standalone"))]
fn process_started(pid: u32) -> u64 {
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
    )
    .expect("sysinfo");
    system
        .process(sysinfo::Pid::from(pid as usize))
        .expect("decoy process")
        .start_time()
}

#[cfg(unix)]
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

#[cfg(unix)]
fn identity_file(dir: &Path) -> PathBuf {
    let stored: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    assert_eq!(stored.len(), 1, "identity file next to the profile: {stored:?}");
    stored.into_iter().next().unwrap()
}

#[cfg(unix)]
fn tamper_identity(dir: &Path, mutate: impl Fn(&mut BrowserIdentity)) -> BrowserIdentity {
    let file = identity_file(dir);
    let mut identity: BrowserIdentity = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    mutate(&mut identity);
    std::fs::write(&file, serde_json::to_string_pretty(&identity).unwrap()).unwrap();
    identity
}

#[cfg(unix)]
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires Chrome"]
async fn reconnect_finds_existing_chrome_tab_before_opening_another() {
    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let initial = settings(profile, None, free_port());
    let handle = BrowserHandle::open(&initial).await.unwrap();
    let page = handle.new_page("about:blank").await.unwrap();
    let identity = owned_browser(&initial).await.unwrap().unwrap();
    let direct = BrowserSettings {
        ws_url: Some(format!(
            "ws://127.0.0.1:{}/devtools/browser/{}",
            identity.port, identity.browser_id
        )),
        ..initial.clone()
    };
    let handle = BrowserHandle::open(&direct).await.unwrap();
    let pages = handle.pages().await.unwrap();
    let found = pages.iter().any(|tab| tab.target_id() == page.target_id());
    std::fs::remove_file(identity_file(dir.path())).unwrap();
    let next = BrowserSettings {
        debug_port: free_port(),
        ..initial
    };
    let reconnected = BrowserHandle::open(&next).await.unwrap();
    reconnected.show_existing_or_blank().await.unwrap();
    reconnected.show_existing_or_blank().await.unwrap();
    let after = reconnected.pages().await.unwrap();
    let adopted = owned_browser(&next).await;
    BrowserHandle::shutdown().await.unwrap();
    assert!(found, "the first tab lookup missed an existing Chrome tab");
    assert_eq!(after.len(), pages.len());
    assert_eq!(adopted.unwrap(), Some(identity));
}

#[cfg(unix)]
#[tokio::test]
async fn chrome_version_with_a_persistent_connection_is_recognized() {
    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let settings = settings(dir.path().join("profile"), Some(stub_chrome(dir.path())), free_port());
    BrowserHandle::open(&settings).await.unwrap();
    let initial = owned_browser(&settings).await.unwrap().unwrap();
    std::fs::write(dir.path().join("launches.keep-alive"), "").unwrap();
    let running = owned_browser(&settings).await;
    BrowserHandle::shutdown().await.unwrap();
    kill(initial.pid);
    assert_eq!(running.unwrap(), Some(initial));
}

#[cfg(unix)]
#[tokio::test]
async fn cached_host_pages_checks_are_bounded() {
    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let settings = settings(dir.path().join("profile"), Some(stub_chrome(dir.path())), free_port());
    BrowserHandle::open(&settings).await.unwrap();
    let identity = owned_browser(&settings).await.unwrap().unwrap();
    std::fs::write(dir.path().join("launches.hang-pages"), "").unwrap();
    let bounded = BrowserSettings {
        timeout: Duration::from_millis(800),
        ..settings.clone()
    };

    let started = std::time::Instant::now();
    let handle = BrowserHandle::open(&bounded)
        .await
        .expect("bounded cached verification replaces a hanging host");
    let open_elapsed = started.elapsed();
    assert!(
        open_elapsed >= Duration::from_millis(600),
        "cached pages() verification must actually hit the hanging CDP call, took {open_elapsed:?}"
    );
    assert!(
        open_elapsed < Duration::from_secs(5),
        "cached pages() verification must be bounded, took {open_elapsed:?}"
    );
    drop(handle);

    let started = std::time::Instant::now();
    let existing = BrowserHandle::open_existing(&bounded)
        .await
        .expect("bounded existing verification")
        .expect("owned browser present");
    let existing_elapsed = started.elapsed();
    assert!(
        existing_elapsed >= Duration::from_millis(600),
        "open_existing cached pages() verification must hit the hanging CDP call, took {existing_elapsed:?}"
    );
    assert!(
        existing_elapsed < Duration::from_secs(5),
        "open_existing cached pages() verification must be bounded, took {existing_elapsed:?}"
    );
    drop(existing);
    assert_eq!(launched_browsers(&dir.path().join("launches")), 1);
    BrowserHandle::shutdown().await.ok();
    kill(identity.pid);
}

#[cfg(unix)]
#[tokio::test]
async fn occupied_profile_without_a_debug_port_is_not_relaunched() {
    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let executable = slow_chrome(dir.path());
    let settings = BrowserSettings {
        timeout: Duration::from_millis(500),
        ..settings(dir.path().join("profile"), Some(executable.clone()), free_port())
    };
    let mut chrome = std::process::Command::new("python3")
        .args(["-c", "import time; time.sleep(30)"])
        .arg(executable)
        .arg(format!("--user-data-dir={}", settings.profile_dir.display()))
        .spawn()
        .unwrap();
    let result = BrowserHandle::open(&settings).await;
    let _ = chrome.kill();
    chrome.wait().unwrap();
    stop_slow_browsers(dir.path());
    assert_eq!(launched_browsers(&dir.path().join("launches")), 0);
    assert!(result.err().unwrap().contains("close"));
}

#[cfg(unix)]
fn stop_slow_browsers(dir: &Path) {
    for pid in std::fs::read_to_string(dir.join("slow.pid"))
        .unwrap_or_default()
        .lines()
    {
        kill(pid.parse().unwrap());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn owned_profile_reconnects_after_restart() {
    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let foreign = start_foreign();
    let executable = stub_chrome(dir.path());
    let settings = settings(profile.clone(), Some(executable), foreign.port);

    // Two concurrent opens of one owned profile launch exactly one browser.
    let (first, second) = tokio::join!(BrowserHandle::open(&settings), BrowserHandle::open(&settings));
    first.unwrap();
    second.unwrap();
    assert_eq!(launched_browsers(&dir.path().join("launches")), 1);
    assert_eq!(foreign.page_commands.load(Ordering::SeqCst), 0);

    let identity = owned_browser(&settings).await.unwrap().expect("owned browser");
    assert_eq!(identity.browser_id, STUB_ID);
    assert_eq!(identity.profile, profile);
    assert_ne!(identity.port, foreign.port);
    assert!(identity.pid > 0);
    assert!(identity.started > 0);

    // The identity is stored privately outside the Chrome profile.
    let stored: Vec<PathBuf> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    assert_eq!(stored.len(), 1, "identity file next to the profile: {stored:?}");
    assert!(!stored[0].starts_with(&profile));
    let recorded: BrowserIdentity = serde_json::from_str(&std::fs::read_to_string(&stored[0]).unwrap()).unwrap();
    assert_eq!(recorded, identity);

    // App restart: the connection is dropped, the owned browser outlives it.
    BrowserHandle::shutdown().await.unwrap();
    let reconnected = owned_browser(&settings)
        .await
        .unwrap()
        .expect("owned browser after restart");
    assert_eq!(reconnected, identity);

    BrowserHandle::open(&settings).await.unwrap();
    assert_eq!(launched_browsers(&dir.path().join("launches")), 1);
    assert_eq!(foreign.page_commands.load(Ordering::SeqCst), 0);
    let _ = foreign.version_probes.load(Ordering::SeqCst);

    BrowserHandle::shutdown().await.unwrap();
    kill(identity.pid);
}

#[cfg(unix)]
#[tokio::test]
async fn adopts_owned_browser_on_previous_generation_port() {
    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let executable = stub_chrome(dir.path());
    let initial = settings(profile.clone(), Some(executable.clone()), free_port());

    BrowserHandle::open(&initial).await.unwrap();
    let identity = owned_browser(&initial).await.unwrap().expect("owned browser");
    let original_port = identity.port;
    BrowserHandle::shutdown().await.unwrap();

    // Simulate an orphaned owned Chrome: no identity record, and the new
    // generation selected a different effective debug port.
    std::fs::remove_file(identity_file(dir.path())).unwrap();
    let mut new_port = free_port();
    while new_port == original_port {
        new_port = free_port();
    }
    let new_settings = settings(profile, Some(executable), new_port);

    // Renderers inherit both flags. Only the browser process owns the profile.
    let mut renderer = std::process::Command::new("python3")
        .args(["-c", "import time; time.sleep(30)"])
        .arg(initial.executable.as_ref().unwrap())
        .args(app::services::browser::detached_args(&initial))
        .arg("--type=renderer")
        .spawn()
        .unwrap();
    let result = BrowserHandle::open(&new_settings).await;
    let _ = renderer.kill();
    renderer.wait().unwrap();
    if result.is_err() {
        kill(identity.pid);
    }
    result.unwrap();
    assert_eq!(
        launched_browsers(&dir.path().join("launches")),
        1,
        "existing owned Chrome must be adopted instead of spawning a duplicate"
    );
    let adopted = owned_browser(&new_settings).await.unwrap().expect("adopted browser");
    assert_eq!(adopted.port, original_port, "actual running port is recorded");
    assert_ne!(adopted.port, new_port);
    assert_eq!(adopted.browser_id, STUB_ID);

    BrowserHandle::shutdown().await.unwrap();
    kill(adopted.pid);
}

#[cfg(unix)]
#[tokio::test]
async fn launch_timeout_with_live_chrome_does_not_spawn_duplicate() {
    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let settings = BrowserSettings {
        timeout: Duration::from_millis(700),
        ..settings(profile, Some(slow_chrome(dir.path())), free_port())
    };

    let error = match BrowserHandle::open(&settings).await {
        Ok(_) => panic!("launch times out"),
        Err(error) => error,
    };
    assert!(error.contains("timed out waiting for Chrome"), "{error}");
    let retry = BrowserHandle::open(&settings).await;
    stop_slow_browsers(dir.path());
    assert!(retry.is_err());
    assert_eq!(
        launched_browsers(&dir.path().join("launches")),
        1,
        "a still-alive Chrome must not be duplicated on a fallback port"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn start_mismatch_identity_relaunches_owned_browser() {
    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let settings = settings(profile, Some(stub_chrome(dir.path())), free_port());

    BrowserHandle::open(&settings).await.unwrap();
    let identity = owned_browser(&settings).await.unwrap().expect("owned browser");
    assert_eq!(launched_browsers(&dir.path().join("launches")), 1);

    BrowserHandle::shutdown().await.unwrap();
    kill(identity.pid);
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Point the record at a live process (this test) with an impossible
    // start time: the recorded instance is gone, so this is stale.
    let own_pid = std::process::id();
    tamper_identity(dir.path(), |recorded| {
        recorded.pid = own_pid;
        recorded.started = 1;
    });
    assert!(owned_browser(&settings).await.unwrap().is_none());

    BrowserHandle::open(&settings).await.unwrap();
    assert_eq!(launched_browsers(&dir.path().join("launches")), 2);
    let relaunched = owned_browser(&settings).await.unwrap().expect("relaunched browser");
    assert_eq!(relaunched.browser_id, STUB_ID);
    assert_ne!(relaunched.pid, own_pid);

    BrowserHandle::shutdown().await.unwrap();
    kill(relaunched.pid);
}

#[cfg(unix)]
#[tokio::test]
async fn stale_pid_identity_relaunches_owned_browser() {
    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let settings = settings(profile, Some(stub_chrome(dir.path())), free_port());

    BrowserHandle::open(&settings).await.unwrap();
    let identity = owned_browser(&settings).await.unwrap().expect("owned browser");
    assert_eq!(launched_browsers(&dir.path().join("launches")), 1);

    BrowserHandle::shutdown().await.unwrap();
    kill(identity.pid);
    tokio::time::sleep(Duration::from_millis(100)).await;

    tamper_identity(dir.path(), |recorded| recorded.pid = 4_000_000_000);
    assert!(owned_browser(&settings).await.unwrap().is_none());

    BrowserHandle::open(&settings).await.unwrap();
    assert_eq!(launched_browsers(&dir.path().join("launches")), 2);
    let relaunched = owned_browser(&settings).await.unwrap().expect("relaunched browser");
    assert_eq!(relaunched.browser_id, STUB_ID);

    BrowserHandle::shutdown().await.unwrap();
    kill(relaunched.pid);
}

#[cfg(unix)]
#[tokio::test]
async fn corrupt_identity_file_is_unavailable_and_launch_recovers() {
    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(dir.path().join(".profile.browser-identity.json"), b"not json").unwrap();
    let foreign = start_foreign();
    let settings = settings(profile, Some(stub_chrome(dir.path())), foreign.port);

    let error = owned_browser(&settings).await.unwrap_err();
    assert!(error.contains("corrupt"), "{error}");

    BrowserHandle::open(&settings).await.unwrap();
    assert_eq!(launched_browsers(&dir.path().join("launches")), 1);
    assert_eq!(foreign.page_commands.load(Ordering::SeqCst), 0);

    let identity = owned_browser(&settings).await.unwrap().expect("owned browser");
    assert_eq!(identity.browser_id, STUB_ID);

    BrowserHandle::shutdown().await.unwrap();
    kill(identity.pid);
}

#[cfg(feature = "standalone")]
fn server_browser_app() -> laravel::Application {
    app::testing::configure()
        .with_env("APP_URL", "https://cv.example.com")
        .with_env("STANDALONE_SERVER", "true")
        .with_env("STANDALONE_SERVER_ORIGIN", "https://cv.example.com")
        .with_env("BROWSER_WINDOW", "headless")
        .with_env("BROWSER_DEBUG_PORT", "51234")
        .with_env("BROWSER_NO_SANDBOX", "true")
        .with_env("BROWSER_WS_URL", "ws://127.0.0.1:7002/devtools/browser/remote")
        .create()
}

#[cfg(feature = "standalone")]
#[tokio::test]
async fn server_browser_settings_force_visible_exact_port() {
    use app::config::services::Scan as ScanConfig;
    use app::standalone::settings::{BrowserWindowPref, Settings, automation_browser_settings};

    let app = server_browser_app();
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("storage/browser-profile");

    app.scope(async || {
        let config = laravel::config().section::<ScanConfig>().clone();
        assert_eq!(config.window, "headless");
        assert_eq!(config.debug_port, 51_234);
        assert!(config.no_sandbox);
        assert!(config.ws_url.is_some());

        let served = BrowserSettings::from_config(&config, dir.path()).expect("server browser settings");
        assert_eq!(served.window, BrowserWindow::Visible);
        assert_eq!(served.debug_port, 49_739);
        assert_eq!(served.profile_dir, profile);
        assert!(
            served.ws_url.is_none(),
            "server owns its local browser, never an external endpoint"
        );
        assert!(!served.no_sandbox, "server browser keeps the Chrome sandbox");

        let portable = Settings {
            browser_window: BrowserWindowPref::Headless,
            browser_executable: Some(dir.path().join("configured-chrome")),
            ..Settings::default()
        };
        let before = portable.clone();
        let automation =
            automation_browser_settings(&portable, profile.clone(), 51_234).expect("automation browser settings");
        assert_eq!(automation.window, BrowserWindow::Visible);
        assert_eq!(automation.debug_port, 49_739);
        assert_eq!(automation.profile_dir, profile);
        assert!(automation.ws_url.is_none());
        assert!(!automation.no_sandbox);
        assert_eq!(portable, before, "server rendering must not mutate portable settings");
    })
    .await;
}

#[cfg(all(unix, feature = "standalone"))]
#[tokio::test]
async fn server_profile_preparation_errors_are_generic_and_pathless() {
    use app::config::services::Scan as ScanConfig;
    use app::standalone::settings::{Settings, automation_browser_settings};

    let app = server_browser_app();
    let dir = tempfile::tempdir().unwrap();
    let blocked = dir.path().join("blocked-profile");
    std::fs::write(&blocked, b"not a directory").unwrap();
    let expected = "the automation browser is unavailable; check the server display and retry";
    let (from_config, automation) = app
        .scope(async || {
            let mut config = laravel::config().section::<ScanConfig>().clone();
            config.profile_dir = blocked.to_string_lossy().into_owned();
            let from_config = match BrowserSettings::from_config(&config, dir.path()) {
                Err(error) => error,
                Ok(_) => panic!("blocked profile must fail"),
            };
            let automation = match automation_browser_settings(&Settings::default(), blocked.clone(), 51_234) {
                Err(error) => error,
                Ok(_) => panic!("blocked profile must fail"),
            };
            (from_config, automation)
        })
        .await;
    for error in [from_config, automation] {
        assert_eq!(error, expected);
        assert!(!error.contains(&blocked.to_string_lossy().into_owned()));
    }
}

#[cfg(all(unix, feature = "standalone"))]
#[tokio::test]
async fn server_never_kills_or_adopts_foreign_listener() {
    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let executable = stub_chrome(dir.path());
    let foreign = start_foreign_on(49_739);
    let settings = BrowserSettings {
        window: BrowserWindow::Visible,
        profile_dir: profile.clone(),
        executable: Some(executable),
        ws_url: None,
        debug_port: 49_739,
        timeout: Duration::from_secs(2),
        settle: Duration::from_millis(10),
        no_sandbox: false,
        user_agent: None,
    };

    let app = server_browser_app();
    let result = std::sync::Arc::new(std::sync::Mutex::new(None::<Result<(), String>>));
    let slot = result.clone();
    let settings_for_scope = settings.clone();
    app.scope(async move || {
        let outcome = match BrowserHandle::open(&settings_for_scope).await {
            Ok(_) => {
                BrowserHandle::shutdown().await.ok();
                Err("foreign listener must not be adopted or bypassed on another port".to_string())
            }
            Err(message) => {
                assert!(
                    message.contains("browser") && message.contains("unavailable"),
                    "server browser error should be generic: {message}"
                );
                assert!(
                    !message.contains("49739"),
                    "generic error omits the CDP port: {message}"
                );
                assert!(!message.contains("headless"), "{message}");
                assert!(!message.contains("BROWSER_WS_URL"), "{message}");
                Ok(())
            }
        };
        *slot.lock().expect("result slot") = Some(outcome);
    })
    .await;

    let outcome = result.lock().expect("result slot").take().expect("outcome");
    assert_eq!(
        launched_browsers(&dir.path().join("launches")),
        0,
        "server must never fall back to another CDP port"
    );
    assert_eq!(
        foreign.page_commands.load(Ordering::SeqCst),
        0,
        "foreign listener received page commands"
    );
    assert!(
        std::net::TcpStream::connect(("127.0.0.1", 49_739)).is_ok(),
        "foreign listener must remain alive"
    );
    assert!(
        !dir.path().join(".profile.browser-identity.json").exists(),
        "a foreign listener must never be recorded as owned"
    );
    assert!(owned_browser(&settings).await.unwrap().is_none());
    outcome.unwrap();

    // Adopting a matching executable/profile/port process still requires its
    // observed browser ID to match any recorded ownership record.
    let second_profile = dir.path().join("profile-2");
    std::fs::create_dir_all(&second_profile).unwrap();
    let settings = BrowserSettings {
        profile_dir: second_profile.clone(),
        ..settings
    };
    let recorded_path = dir.path().join(".profile-2.browser-identity.json");
    let recorded = BrowserIdentity {
        pid: 4_000_000_000,
        started: 1,
        port: 49_739,
        profile: second_profile.clone(),
        browser_id: "RECORDED-BROWSER-ID".into(),
    };
    std::fs::write(&recorded_path, serde_json::to_vec_pretty(&recorded).unwrap()).unwrap();
    let mut decoy = std::process::Command::new("python3")
        .args(["-c", "import time; time.sleep(30)"])
        .arg(settings.executable.clone().unwrap())
        .arg(format!("--user-data-dir={}", second_profile.display()))
        .arg("--remote-debugging-port=49739")
        .spawn()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    let result = std::sync::Arc::new(std::sync::Mutex::new(None::<Result<(), String>>));
    let slot = result.clone();
    let settings_for_scope = settings.clone();
    app.scope(async move || {
        let outcome = match BrowserHandle::open(&settings_for_scope).await {
            Ok(_) => {
                BrowserHandle::shutdown().await.ok();
                Err("a mismatched recorded browser ID must never be adopted".to_string())
            }
            Err(message) => {
                assert!(
                    message.contains("browser") && message.contains("unavailable"),
                    "mismatched adoption error should be generic: {message}"
                );
                Ok(())
            }
        };
        *slot.lock().expect("result slot") = Some(outcome);
    })
    .await;

    let _ = decoy.kill();
    let _ = decoy.wait();
    let outcome = result.lock().expect("result slot").take().expect("outcome");
    assert_eq!(
        launched_browsers(&dir.path().join("launches")),
        0,
        "mismatched adoption must not launch a duplicate browser"
    );
    let stored: BrowserIdentity = serde_json::from_str(&std::fs::read_to_string(&recorded_path).unwrap()).unwrap();
    assert_eq!(stored, recorded, "the recorded ownership record must stay untouched");
    outcome.unwrap();

    // A previously verified owned endpoint whose connect fails must still be
    // reported generically in server mode; desktop keeps its actionable text.
    let third_profile = dir.path().join("profile-3");
    std::fs::create_dir_all(&third_profile).unwrap();
    let third = BrowserSettings {
        profile_dir: third_profile.clone(),
        ..settings.clone()
    };
    let mut decoy = std::process::Command::new("python3")
        .args(["-c", "import time; time.sleep(30)"])
        .arg(third.executable.clone().unwrap())
        .arg(format!("--user-data-dir={}", third_profile.display()))
        .arg("--remote-debugging-port=49739")
        .spawn()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let started = process_started(decoy.id());
    let owned = BrowserIdentity {
        pid: decoy.id(),
        started,
        port: 49_739,
        profile: third_profile.clone(),
        browser_id: FOREIGN_ID.into(),
    };
    std::fs::write(
        dir.path().join(".profile-3.browser-identity.json"),
        serde_json::to_vec_pretty(&owned).unwrap(),
    )
    .unwrap();

    let result = std::sync::Arc::new(std::sync::Mutex::new(None::<Result<(), String>>));
    let slot = result.clone();
    let third_for_scope = third.clone();
    app.scope(async move || {
        let outcome = match BrowserHandle::open(&third_for_scope).await {
            Ok(_) => {
                BrowserHandle::shutdown().await.ok();
                Err("owned endpoint connect failure must not succeed".to_string())
            }
            Err(message) => {
                assert!(
                    message.contains("browser") && message.contains("unavailable"),
                    "server connect error should be generic: {message}"
                );
                for forbidden in [
                    "49739",
                    "could not start Chrome",
                    "BROWSER_WINDOW=headless",
                    "BROWSER_WS_URL",
                    "close and reopen",
                ] {
                    assert!(
                        !message.contains(forbidden),
                        "server connect error leaked {forbidden}: {message}"
                    );
                }
                Ok(())
            }
        };
        *slot.lock().expect("result slot") = Some(outcome);
    })
    .await;
    let outcome = result.lock().expect("result slot").take().expect("outcome");
    let desktop_error = match BrowserHandle::open(&third).await {
        Ok(_) => {
            BrowserHandle::shutdown().await.ok();
            panic!("desktop connect unexpectedly succeeded");
        }
        Err(error) => error,
    };
    let _ = decoy.kill();
    let _ = decoy.wait();
    assert!(
        desktop_error.contains("could not start Chrome on port 49739"),
        "desktop owned-endpoint connect failure keeps its diagnostic: {desktop_error}"
    );
    assert!(desktop_error.contains("BROWSER_WINDOW=headless"), "{desktop_error}");
    assert!(desktop_error.contains("BROWSER_WS_URL"), "{desktop_error}");
    assert_eq!(
        launched_browsers(&dir.path().join("launches")),
        0,
        "connect failures must not launch a browser"
    );
    outcome.unwrap();
}

#[cfg(all(unix, feature = "standalone"))]
#[tokio::test]
async fn server_browser_connect_timeout_is_generic_and_desktop_unchanged() {
    let _serial = SERIAL.lock().await;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(400));
                drop(stream);
            });
        }
    });
    let ws_url = format!("ws://127.0.0.1:{port}/devtools/browser/secret-cdp-token");
    let timeout = Duration::from_millis(120);
    let dir = tempfile::tempdir().unwrap();

    let mut server_settings = BrowserSettings::for_server(
        dir.path().join("profile"),
        None,
        timeout,
        Duration::from_millis(10),
        None,
    );
    server_settings.ws_url = Some(ws_url.clone());
    let app = server_browser_app();
    let result = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
    let slot = result.clone();
    app.scope(async move || {
        let error = match BrowserHandle::open(&server_settings).await {
            Ok(_) => {
                BrowserHandle::shutdown().await.ok();
                "connect unexpectedly succeeded".to_string()
            }
            Err(error) => error,
        };
        *slot.lock().expect("result slot") = Some(error);
    })
    .await;
    let server_error = result.lock().expect("result slot").take().expect("error");
    assert_eq!(
        server_error,
        "the automation browser is unavailable; check the server display and retry"
    );
    for forbidden in [
        "49739",
        &port.to_string(),
        "secret-cdp-token",
        "BROWSER_WS_URL",
        "headless",
        "timed out",
    ] {
        assert!(
            !server_error.contains(forbidden),
            "server timeout leaked {forbidden}: {server_error}"
        );
    }

    let desktop_settings = BrowserSettings {
        window: BrowserWindow::Visible,
        profile_dir: dir.path().join("desktop-profile"),
        executable: None,
        ws_url: Some(ws_url),
        debug_port: 7002,
        timeout,
        settle: Duration::from_millis(10),
        no_sandbox: false,
        user_agent: None,
    };
    let desktop_error = match BrowserHandle::open(&desktop_settings).await {
        Ok(_) => {
            BrowserHandle::shutdown().await.ok();
            panic!("desktop timeout unexpectedly succeeded");
        }
        Err(error) => error,
    };
    assert_eq!(
        desktop_error,
        "The automation browser timed out. Check BROWSER_WS_URL and retry."
    );
}

#[cfg(all(target_os = "linux", feature = "standalone"))]
#[allow(dead_code)]
#[path = "support/standalone.rs"]
mod standalone;

#[cfg(all(target_os = "linux", feature = "standalone"))]
mod server_browser_health {
    use super::*;

    use std::net::TcpStream;
    use std::time::Instant;

    use app::standalone::control::{Action, Control};
    use serde_json::Value;
    use standalone::*;

    struct ServerFixture {
        _dir: tempfile::TempDir,
        home: PathBuf,
        roots: app::standalone::Roots,
        paths: app::standalone::Paths,
        script: PathBuf,
        launches: PathBuf,
        pids_file: PathBuf,
    }

    impl ServerFixture {
        fn new() -> Self {
            Self::with_executable(true)
        }

        fn without_executable() -> Self {
            Self::with_executable(false)
        }

        fn with_executable(with_executable: bool) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().join("home dir");
            std::fs::create_dir_all(&home).unwrap();
            let roots = home_roots(&home);
            let script = stub_chrome(dir.path());
            let configured = if with_executable {
                script
            } else {
                dir.path().join("missing-chrome")
            };
            let prefs = app::standalone::Settings {
                browser_executable: Some(configured.clone()),
                browser_timeout_seconds: 2,
                browser_settle_ms: 10,
                open_browser_on_launch: false,
                ..Default::default()
            };
            prefs.write(&roots.config, 0).expect("fixture settings");
            let loaded = app::standalone::Settings::load(&roots.config).expect("load settings");
            let paths = app::standalone::Paths::resolve(&roots, &loaded).expect("paths");
            let runtime = app::standalone::assets::prepare(&paths.data).expect("assets");
            let (_, secrets) = app::standalone::settings::ensure_installation(&paths.config).expect("installation");
            let child = app::standalone::ChildConfig {
                executable: PathBuf::from(env!("CARGO_BIN_EXE_cv-rust")),
                runtime,
                config_file: paths.data.join("runtime/browser-health-init.json"),
                overrides: vec![("APP_KEY".to_owned(), secrets.app_key)],
            };
            app::standalone::database::initialize(&paths, &child).expect("database init");
            let db = rusqlite::Connection::open(&paths.database).expect("db");
            db.execute(
                "UPDATE users SET role = 'admin', password = ?1 WHERE id = 1",
                ["$2y$10$92IXUNpkjO0rOQ5byMi.Ye4oKoEa3Ro9llC/.og/at2.uheWG/igi"],
            )
            .expect("owner hash");
            db.execute(
                "UPDATE local_workspaces SET password_enabled = 1, session_epoch = 1 WHERE id = 1",
                [],
            )
            .expect("enable owner password");
            drop(db);
            let installation_id = app::standalone::settings::installation_id(&paths.config).expect("installation id");
            std::fs::write(
                paths.config.join("server-owner.json"),
                serde_json::json!({ "version": 1, "installation_id": installation_id }).to_string(),
            )
            .expect("owner marker");
            Self {
                launches: dir.path().join("launches"),
                pids_file: dir.path().join("browser-pids"),
                _dir: dir,
                home,
                roots,
                paths,
                script: configured,
            }
        }

        fn launch(&self, display: Option<&str>) -> Running {
            self.launch_with(display, &[])
        }

        fn launch_with(&self, display: Option<&str>, extra: &[(&str, &str)]) -> Running {
            let mut envs = vec![
                ("CV_SERVER_URL", "https://cv.example.com"),
                ("CV_SERVER_CREDENTIALS", "file"),
                ("DISPLAY", display.unwrap_or("")),
            ];
            envs.extend_from_slice(extra);
            launch_server(Path::new(env!("CARGO_BIN_EXE_cv-rust")), &self.roots, &self.home, &envs)
        }

        fn launches(&self) -> usize {
            std::fs::read_to_string(&self.launches)
                .map(|text| text.lines().filter(|line| !line.is_empty()).count())
                .unwrap_or(0)
        }

        fn browser_pids(&self) -> Vec<u32> {
            std::fs::read_to_string(&self.pids_file)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| line.trim().parse().ok())
                .collect()
        }

        fn log(&self) -> String {
            std::fs::read_to_string(self.paths.logs.join("supervisor.log")).unwrap_or_default()
        }

        fn status(&self) -> Option<Value> {
            let generation = std::fs::read_to_string(self.roots.config.join("active-generation")).ok()?;
            let path = generations_dir(&self.roots.config)
                .join(generation.trim())
                .join("status.json");
            let text = std::fs::read_to_string(path).ok()?;
            serde_json::from_str(&text).ok()
        }

        fn wait_status(&self, label: &str, mut check: impl FnMut(&Value) -> bool) -> Value {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                if let Some(status) = self.status()
                    && check(&status)
                {
                    return status;
                }
                if Instant::now() >= deadline {
                    panic!(
                        "status {label} not reached; last {:?}; log:\n{}",
                        self.status(),
                        self.log()
                    );
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    impl Drop for ServerFixture {
        fn drop(&mut self) {
            for pid in self.browser_pids() {
                if pid_alive(pid) {
                    kill(pid);
                }
            }
        }
    }

    fn wait_server_ready(fixture: &ServerFixture) -> (u16, u16) {
        let mut found = None;
        let ready = poll_until(|| {
            found = status_text_at(&fixture.roots.config).and_then(|text| {
                let http = json_u16_after(&text, "\"http\":")?;
                let reverb = json_u16_after(&text, "\"reverb\":")?;
                (connects(http) && connects(reverb)).then_some((http, reverb))
            });
            found.is_some()
        });
        assert!(ready, "server becomes ready; log:\n{}", fixture.log());
        found.expect("serving ports")
    }

    fn stop_server(running: &mut Running, fixture: &ServerFixture) {
        let rc = unsafe { libc::kill(running.child.id() as i32, libc::SIGTERM) };
        assert_eq!(rc, 0, "send SIGTERM: {}", std::io::Error::last_os_error());
        assert!(
            running.wait_exit(),
            "server exits after SIGTERM; log:\n{}",
            fixture.log()
        );
    }

    fn pid_alive(pid: u32) -> bool {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let Some(after_name) = stat.rsplit(')').next() else {
            return false;
        };
        !matches!(after_name.trim_start().chars().next(), Some('Z' | 'X'))
    }

    fn wait_pid_dead(pid: u32) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while pid_alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(!pid_alive(pid), "browser {pid} exits after kill");
    }

    fn role_pid(fixture: &ServerFixture, role: &str) -> Option<u32> {
        let generation = std::fs::read_to_string(fixture.roots.config.join("active-generation")).ok()?;
        let text = std::fs::read_to_string(
            generations_dir(&fixture.roots.config)
                .join(generation.trim())
                .join("pids.json"),
        )
        .ok()?;
        let value: Value = serde_json::from_str(&text).ok()?;
        value["children"].as_array()?.iter().find_map(|child| {
            (child["role"].as_str() == Some(role)).then(|| child["pid"].as_u64().map(|pid| pid as u32))?
        })
    }

    fn http_responds() -> bool {
        let Ok(mut stream) = TcpStream::connect(("127.0.0.1", 49737)) else {
            return false;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        if stream
            .write_all(
                b"GET / HTTP/1.1\r\nHost: cv.example.com\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 203.0.113.7\r\nConnection: close\r\n\r\n",
            )
            .is_err()
        {
            return false;
        }
        let mut buffer = [0_u8; 64];
        matches!(stream.read(&mut buffer), Ok(read) if read > 0 && buffer.starts_with(b"HTTP/1.1"))
    }

    fn http_get(path: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", 49737)).expect("connect HTTP child");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("read timeout");
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: cv.example.com\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 203.0.113.7\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).expect("write request");
        let mut response = Vec::new();
        let mut chunk = [0_u8; 4096];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    response.extend_from_slice(&chunk[..read]);
                    if response.len() >= 512 * 1024 {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&response).into_owned()
    }

    fn assert_status_safe(fixture: &ServerFixture, status: &Value) {
        let browser = status["browser"].as_object().expect("browser status object");
        let mut keys: Vec<&str> = browser.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["display", "running", "state"]);
        let text = serde_json::to_string(status).expect("status json");
        for forbidden in [
            "ws://",
            "devtools/browser",
            STUB_ID,
            fixture.script.to_string_lossy().as_ref(),
            fixture.paths.browser_profile.to_string_lossy().as_ref(),
            "\"pid\"",
        ] {
            assert!(!text.contains(forbidden), "status leaked {forbidden}: {text}");
        }
    }

    fn wait_log(fixture: &ServerFixture, needle: &str) {
        assert!(
            poll_until(|| fixture.log().contains(needle)),
            "log missing {needle:?}; log:\n{}",
            fixture.log()
        );
    }

    fn assert_services_serving(fixture: &ServerFixture) {
        let status = fixture.status().expect("status");
        for role in ["http", "scheduler"] {
            let running =
                status["services"].as_array().expect("services").iter().any(|service| {
                    service["name"].as_str() == Some(role) && service["running"].as_bool() == Some(true)
                });
            assert!(running, "{role} stays running: {status}");
            let pid = role_pid(fixture, role).expect("role pid");
            assert!(pid_alive(pid), "{role} process {pid} stays alive");
        }
        assert!(http_responds(), "HTTP keeps serving");
    }

    #[tokio::test]
    async fn browser_health_runs_while_no_owner_is_signed_in() {
        let _serial = SERIAL.lock().await;
        let fixture = ServerFixture::new();
        let mut running = fixture.launch(Some(":1"));
        wait_server_ready(&fixture);
        let status = fixture.wait_status("browser ready", |status| {
            status["browser"]["state"].as_str() == Some("ready") && status["browser"]["running"].as_bool() == Some(true)
        });
        assert_eq!(status["locked"], true, "no owner session is signed in");
        assert_eq!(status["browser"]["display"], ":1");
        assert_eq!(fixture.launches(), 1, "the fake Chrome launched once");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::symlink_metadata(&fixture.paths.browser_profile)
                .expect("browser profile")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700, "server browser profile must be private");
        }
        let pid = fixture.browser_pids().first().copied().expect("browser pid");
        assert!(pid_alive(pid));
        assert_status_safe(&fixture, &status);
        assert_services_serving(&fixture);
        let sessions: i64 = rusqlite::Connection::open(&fixture.paths.database)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(sessions, 0);

        stop_server(&mut running, &fixture);
        assert!(
            pid_alive(pid),
            "terminating the server generation leaves the detached verified browser alive"
        );
        kill(pid);
        wait_pid_dead(pid);
    }

    #[tokio::test]
    async fn browser_restarts_with_bounded_backoff() {
        let _serial = SERIAL.lock().await;
        let fixture = ServerFixture::new();
        let mut running = fixture.launch(Some(":1"));
        wait_server_ready(&fixture);
        fixture.wait_status("browser ready", |status| {
            status["browser"]["state"].as_str() == Some("ready") && status["browser"]["running"].as_bool() == Some(true)
        });
        assert_eq!(fixture.launches(), 1);
        let first_pid = fixture.browser_pids()[0];
        let first_generation = active_generation(&fixture.roots.config);

        // Restarting the server generation must not kill the verified Chrome;
        // the new generation's first check reuses it without launching another.
        Control::new(fixture.roots.config.clone())
            .send(Action::Restart)
            .expect("request server restart");
        assert!(
            poll_until(|| {
                std::fs::read_to_string(fixture.roots.config.join("active-generation"))
                    .is_ok_and(|generation| generation.trim() != first_generation)
            }),
            "restart publishes a new generation; log:\n{}",
            fixture.log()
        );
        fixture.wait_status("browser adopted after restart", |status| {
            status["browser"]["state"].as_str() == Some("ready") && status["browser"]["running"].as_bool() == Some(true)
        });
        assert!(pid_alive(first_pid), "restart leaves the verified browser alive");
        assert_eq!(fixture.launches(), 1, "restart adopts instead of relaunching");

        // A killed owned browser is relaunched once; explicit retry resets the
        // scheduled wait immediately rather than leaving it for the timer.
        kill(first_pid);
        wait_pid_dead(first_pid);
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(fixture.launches(), 1, "no immediate duplicate relaunch");
        Control::new(fixture.roots.config.clone())
            .send(Action::Retry)
            .expect("explicit retry resets browser backoff");
        fixture.wait_status("browser relaunched once", |status| {
            status["browser"]["state"].as_str() == Some("ready")
                && status["browser"]["running"].as_bool() == Some(true)
                && fixture.browser_pids().len() == 2
        });
        assert_eq!(fixture.launches(), 2, "owned browser relaunched exactly once");
        let second_pid = fixture.browser_pids()[1];
        assert_ne!(second_pid, first_pid);
        assert_status_safe(&fixture, &fixture.status().expect("status"));
        assert_services_serving(&fixture);

        stop_server(&mut running, &fixture);
        assert!(pid_alive(second_pid), "detached browser survives server stop");
        kill(second_pid);
        wait_pid_dead(second_pid);
    }

    #[tokio::test]
    async fn browser_failure_does_not_fail_http_or_scheduler() {
        let _serial = SERIAL.lock().await;
        // Missing display: no browser launch, recoverable unavailable state.
        let fixture = ServerFixture::new();
        let mut running = fixture.launch(None);
        wait_server_ready(&fixture);
        let status = fixture.wait_status("browser unavailable", |status| {
            status["browser"]["state"].as_str() == Some("unavailable")
                && status["browser"]["running"].as_bool() == Some(false)
        });
        wait_log(&fixture, "automation browser unavailable");
        assert_eq!(status["browser"]["display"], Value::Null);
        assert_eq!(fixture.launches(), 0, "no display never launches Chrome");
        assert_status_safe(&fixture, &status);
        assert_services_serving(&fixture);
        stop_server(&mut running, &fixture);

        // A foreign listener on the pinned port is never adopted or killed;
        // browser health reports recoverable failure while services keep serving.
        let foreign = start_foreign_on(49_739);
        let fixture = ServerFixture::new();
        let mut running = fixture.launch(Some(":1"));
        wait_server_ready(&fixture);
        let status = fixture.wait_status("foreign port failure", |status| {
            status["browser"]["state"].as_str() == Some("unavailable")
                && status["browser"]["running"].as_bool() == Some(false)
        });
        wait_log(&fixture, "automation browser unavailable");
        assert_eq!(status["browser"]["state"], "unavailable");
        assert_eq!(status["browser"]["display"], ":1");
        assert_eq!(fixture.launches(), 0, "foreign port never launches Chrome");
        assert_eq!(foreign.page_commands.load(Ordering::SeqCst), 0);
        assert_status_safe(&fixture, &status);
        assert_services_serving(&fixture);
        let settings = BrowserSettings::for_server(
            fixture.paths.browser_profile.clone(),
            Some(fixture.script.clone()),
            Duration::from_secs(2),
            Duration::from_millis(10),
            None,
        );
        assert!(
            owned_browser(&settings).await.unwrap().is_none(),
            "no owned browser is observed behind the foreign listener"
        );
        assert!(
            TcpStream::connect(("127.0.0.1", 49_739)).is_ok(),
            "foreign listener stays alive"
        );
        stop_server(&mut running, &fixture);
        assert!(
            TcpStream::connect(("127.0.0.1", 49_739)).is_ok(),
            "foreign listener survives"
        );
        drop(foreign);
    }

    #[tokio::test]
    async fn browser_missing_executable_reports_missing_without_launch() {
        let _serial = SERIAL.lock().await;
        let fixture = ServerFixture::without_executable();
        let mut running = fixture.launch(Some(":1"));
        wait_server_ready(&fixture);
        let status = fixture.wait_status("browser missing", |status| {
            status["browser"]["state"].as_str() == Some("missing")
                && status["browser"]["running"].as_bool() == Some(false)
        });
        wait_log(&fixture, "automation browser missing");
        assert_eq!(status["browser"]["state"], "missing");
        assert_eq!(status["browser"]["display"], ":1");
        assert_eq!(fixture.launches(), 0, "missing executable never launches Chrome");
        assert_status_safe(&fixture, &status);
        assert_services_serving(&fixture);
        stop_server(&mut running, &fixture);
    }

    #[tokio::test]
    async fn missing_chrome_without_display_reports_missing() {
        let _serial = SERIAL.lock().await;
        let fixture = ServerFixture::without_executable();
        let mut running = fixture.launch(None);
        wait_server_ready(&fixture);
        let status = fixture.wait_status("browser missing without display", |status| {
            status["browser"]["state"].as_str() == Some("missing")
                && status["browser"]["running"].as_bool() == Some(false)
        });
        assert_eq!(status["browser"]["display"], Value::Null);
        assert_eq!(fixture.launches(), 0, "missing executable never launches Chrome");
        assert_status_safe(&fixture, &status);
        assert_services_serving(&fixture);
        stop_server(&mut running, &fixture);
    }

    #[tokio::test]
    async fn browser_relaunches_automatically_after_kill_without_retry() {
        let _serial = SERIAL.lock().await;
        let fixture = ServerFixture::new();
        let mut running = fixture.launch_with(
            Some(":1"),
            &[
                ("CV_TEST_BROWSER_CHECK_INTERVAL_MS", "150"),
                ("CV_TEST_BROWSER_RETRY_MAX_MS", "150"),
            ],
        );
        wait_server_ready(&fixture);
        fixture.wait_status("browser ready", |status| {
            status["browser"]["state"].as_str() == Some("ready") && status["browser"]["running"].as_bool() == Some(true)
        });
        assert_eq!(fixture.launches(), 1);
        let first_pid = fixture.browser_pids()[0];
        kill(first_pid);
        wait_pid_dead(first_pid);
        fixture.wait_status("periodic browser relaunch", |status| {
            status["browser"]["state"].as_str() == Some("ready")
                && status["browser"]["running"].as_bool() == Some(true)
                && fixture.browser_pids().len() == 2
        });
        assert_eq!(fixture.launches(), 2, "periodic check relaunches once without Retry");
        let second_pid = fixture.browser_pids()[1];
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(fixture.launches(), 2, "no duplicate relaunch occurs");
        assert_status_safe(&fixture, &fixture.status().expect("status"));
        assert_services_serving(&fixture);
        stop_server(&mut running, &fixture);
        kill(second_pid);
        wait_pid_dead(second_pid);
    }

    #[tokio::test]
    async fn server_serves_public_and_admin_when_file_credentials_unavailable() {
        let _serial = SERIAL.lock().await;
        let fixture = ServerFixture::new();
        let endpoint = "https://provider.example/v1";
        let mut prefs = app::standalone::settings::Settings::load(&fixture.roots.config).expect("settings");
        prefs.ai = Some(app::standalone::settings::AiPreferences {
            provider: app::config::services::AiProvider::Custom,
            model: "model-a".into(),
            endpoint: Some(endpoint.into()),
            effort: None,
            session_id: None,
            evaluation_timeout_seconds: 300,
            credential_ref: Some("kept-reference".into()),
        });
        prefs.write(&fixture.roots.config, prefs.revision).expect("settings");
        let settings_path = fixture.roots.config.join("settings.json");
        let settings_before = std::fs::read(&settings_path).expect("settings bytes");
        let credentials = fixture.roots.config.join("credentials");
        std::fs::create_dir(&credentials).expect("credentials root");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o755))
                .expect("loose credentials root");
        }
        {
            let db = rusqlite::Connection::open(&fixture.paths.database).expect("db");
            db.execute(
                "INSERT INTO cvs (cv_type, profile_name, full_name, role, location, linkedin_url, github_url, summary, work_history, skills, projects, education, certificates, status, created_at, updated_at) VALUES ('full_stack_developer', 'Server credentials check', 'Integration User', 'Integration Role', 'Remote', '', '', 'Public CV remains available', '[]', '[]', '[]', '[]', '[]', 1, '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
                [],
            )
            .expect("seed active CV");
        }

        let mut running = fixture.launch(None);
        wait_server_ready(&fixture);
        wait_log(&fixture, "serving generation ready");
        assert!(
            !fixture
                .log()
                .contains("credential backend unavailable; startup aborted"),
            "unavailable file root must not abort server boot:\n{}",
            fixture.log()
        );
        let login = http_get("/admin/login");
        assert!(
            login.starts_with("HTTP/1.1 200"),
            "admin login page served: {}",
            login.lines().next().unwrap_or("")
        );
        let public = http_get("/");
        assert!(
            public.starts_with("HTTP/1.1 200"),
            "public CV must serve with active content: {}",
            public.lines().next().unwrap_or("")
        );
        assert!(
            public.contains("Integration Role"),
            "public page carries the active CV content"
        );
        assert_eq!(
            std::fs::read(&settings_path).expect("settings bytes"),
            settings_before,
            "stored AI reference stays intact"
        );
        assert!(
            std::fs::read_dir(&credentials)
                .expect("credentials root")
                .next()
                .is_none(),
            "credential root stays empty"
        );
        stop_server(&mut running, &fixture);
    }
}
