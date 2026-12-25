#[cfg(not(unix))]
fn main() {}

#[cfg(unix)]
#[path = "support/job_source.rs"]
mod job_source;
#[cfg(unix)]
#[path = "support/standalone.rs"]
mod standalone;

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    use libtest_mimic::{Arguments, Trial};
    if let Some(code) = app::standalone::child::try_main() {
        return code;
    }
    if let Some(home) = std::env::var_os("CV_TEST_SUPERVISOR") {
        assert_eq!(Some(home), std::env::var_os("HOME"));
        return app::standalone::run();
    }
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut trials: Vec<(&str, fn())> = vec![
        (
            "interrupted_apply_needs_fresh_intent",
            services::interrupted_apply_needs_fresh_intent as fn(),
        ),
        (
            "worker_handles_real_database_queue",
            services::worker_handles_real_database_queue,
        ),
        (
            "tick_does_not_restore_paused_sources",
            services::tick_does_not_restore_paused_sources,
        ),
        (
            "concurrent_scan_and_session_writes",
            services::concurrent_scan_and_session_writes,
        ),
    ];
    #[cfg(target_os = "linux")]
    trials.push((
        "server_private_realtime_isolates_logins",
        server_realtime::server_private_realtime_isolates_logins,
    ));
    let trials: Vec<Trial> = trials
        .into_iter()
        .map(|(name, test)| {
            Trial::test(name, move || {
                let _guard = standalone::serial_guard();
                test();
                Ok(())
            })
        })
        .collect();
    libtest_mimic::run(&Arguments::from_args(), trials).exit()
}

#[cfg(unix)]
mod services {
    use super::standalone::*;
    use app::models::{ApplyRun, ApplyRunStatus, Cv, CvType, ScanRun};
    use app::standalone::InstallationSecrets;
    use hmac::{Hmac, KeyInit, Mac};
    use laravel::model::{create, update};
    use laravel::queue::Queueable;
    use laravel::time::ToSpan;
    use laravel::workflow::{Run, workflow};
    use rusqlite::Connection;
    use serde_json::{Value, json};
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;
    use tungstenite::{WebSocket, client::IntoClientRequest};

    // Only the integration executable registers this workflow. Its children
    // use the production supervisor, database queue and scan engine.
    #[derive(Queueable)]
    struct FixtureScan {
        id: i64,
    }

    #[workflow(name = "fixture.scan", queue = "scans")]
    impl FixtureScan {
        async fn handle(self, run: &Run) -> laravel::Result<()> {
            run.step("scan", async {
                let scan = ScanRun::find_or_fail(self.id).await?;
                let cv = Cv::find_or_fail(scan.cv_id).await?;
                app::services::job_scan::runs::execute_scan_run(scan, &super::job_source::one_job(), &cv).await?;
                laravel::cache::put("scan-worker", std::process::id(), 1.minutes()).await
            })
            .await
        }
    }

    fn boot(f: &Fixture) -> (Running, Connection) {
        let mut supervisor = launch(f, &std::env::current_exe().unwrap());
        assert_eq!(wait_serving(f), (f.ports.http, f.ports.reverb));
        assert!(!supervisor.exited());
        let db = Connection::open(&f.paths.database).unwrap();
        db.busy_timeout(Duration::from_secs(5)).unwrap();
        (supervisor, db)
    }

    fn scope<T>(f: &Fixture, action: impl AsyncFnOnce() -> laravel::Result<T>) -> T {
        let (_, config) = read_generation_child_config(&f.roots.config);
        let config: Value = serde_json::from_str(&config).unwrap();
        let vars: Vec<(String, String)> = serde_json::from_value(config["overrides"].clone()).unwrap();
        for key in ["QUEUE_CONNECTION", "SESSION_DRIVER", "CACHE_STORE", "WORKFLOW_STORE"] {
            assert!(vars.iter().any(|(k, v)| k == key && v == "database"));
        }
        let app = app::configure()
            .replace_env(vars.into_iter().collect())
            .with_env("APP_BASE_PATH", config["runtime"].as_str().unwrap())
            .create();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(app.scope(action))
            .unwrap()
    }

    fn scalar(db: &Connection, sql: &str) -> i64 {
        db.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    fn children(f: &Fixture, role: &str) -> Vec<u32> {
        let dir = generations_dir(&f.roots.config).join(active_generation(&f.roots.config));
        let records: Value = serde_json::from_slice(&std::fs::read(dir.join("pids.json")).unwrap()).unwrap();
        records["children"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["role"] == role)
            .map(|c| c["pid"].as_u64().unwrap() as u32)
            .collect()
    }

    fn interrupt_worker(f: &Fixture) -> std::fs::File {
        let gate = scope(f, async || app::support::apply_runs::admission_file());
        gate.lock().unwrap();
        let worker = children(f, "queue")[0];
        assert!(
            std::process::Command::new("kill")
                .args(["-KILL", &worker.to_string()])
                .status()
                .unwrap()
                .success()
        );
        assert!(poll_until(|| children(f, "standalone:recover").len() == 2));
        assert_eq!(children(f, "queue"), [worker]);
        gate
    }

    pub fn interrupted_apply_needs_fresh_intent() {
        let f = fixture();
        let (mut supervisor, db) = boot(&f);
        let owner = scalar(&db, "SELECT user_id FROM local_workspaces");
        db.execute("INSERT INTO pipelines(url,original_url,status,created_at,updated_at) VALUES ('https://example.org','https://example.org','fetched',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",[]).unwrap();
        let pipeline = db.last_insert_rowid();
        let insert = |status: &str| {
            db.execute("INSERT INTO apply_runs(user_id,pipeline_id,status,steps,created_at,updated_at) VALUES (?1,?2,?3,'[]',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)", rusqlite::params![owner,pipeline,status]).unwrap();
            db.last_insert_rowid()
        };
        let queued = insert("queued");
        let waiting = insert("needs_human");
        supervisor.quit_via_control(&f);
        let (mut supervisor, _) = boot(&f);
        let check = |id| {
            scope(&f, async || {
                let interrupted = ApplyRun::find_or_fail(id).await?;
                let waiting = ApplyRun::find_or_fail(waiting).await?;
                assert_eq!(interrupted.status, ApplyRunStatus::Cancelled);
                assert!(interrupted.message.as_deref().unwrap().contains("Start Apply again"));
                assert_eq!(waiting.status, ApplyRunStatus::NeedsHuman);
                let gate = app::services::application::tools::PhaseGate::new();
                let mut resumed_browser_actions = 0;
                if app::services::application::tools::ensure_active(&gate, id)
                    .await
                    .is_ok()
                {
                    resumed_browser_actions += 1;
                }
                assert_eq!(resumed_browser_actions, 0);
                Ok(())
            })
        };
        check(queued);
        let running = insert("running");
        let gate = interrupt_worker(&f);
        scope(&f, async || {
            let user = app::models::User::find_or_fail(owner as u64).await?;
            let job = app::models::Pipeline::find_or_fail(pipeline).await?;
            let refused = app::actions::application::start(&user, &job).await.unwrap_err();
            assert!(refused.to_string().contains("recovering"));
            let mut row = ApplyRun::find_or_fail(running).await?;
            let workflow = app::workflows::ApplyToPipeline {
                apply_run_id: running,
                ai_revision: None,
            }
            .start()
            .unique(format!("apply.user.{owner}"))
            .claim(app::workflows::apply_resume_token(running))
            .await?;
            update!(row {
                workflow_run_id: Some(workflow.id())
            })
            .await?;
            Ok(())
        });
        assert_eq!(children(&f, "queue").len(), 1);
        assert_eq!(
            scalar(&db, "SELECT COUNT(*) FROM workflow_runs WHERE status='pending'"),
            1
        );
        drop(gate);
        assert!(poll_until(|| children(&f, "queue").len() == 2));
        check(running);
        assert_eq!(
            scalar(
                &db,
                "SELECT COUNT(*) FROM workflow_runs WHERE status='cancelled' AND unique_key IS NULL"
            ),
            1
        );
        assert_eq!(children(&f, "standalone:recover").len(), 2);
        supervisor.quit_via_control(&f);
    }

    pub fn tick_does_not_restore_paused_sources() {
        let f = fixture();
        let (mut supervisor, db) = boot(&f);
        let (locator, _) = read_generation_child_config(&f.roots.config);
        let gate = interrupt_worker(&f);
        db.execute("INSERT INTO scan_sources(user_id,url,kind,enabled,created_at,updated_at) SELECT user_id,?1,'json',1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP FROM local_workspaces",[format!("http://127.0.0.1:{}/feed",f.ports.http)]).unwrap();
        let exe = std::env::current_exe().unwrap();
        let scheduled = || spawn_descendant_args(&exe, &locator, &f.paths.data, &["sources:fetch", "--scheduled"]);
        assert!(scheduled().status.success());
        assert!(scalar(&db, "SELECT COUNT(*) FROM jobs") > 0);
        let mut settings = app::standalone::Settings::load(&f.roots.config).unwrap();
        settings.scheduled_scans = false;
        settings.write(&f.roots.config, settings.revision).unwrap();
        let tick = scheduled();
        assert!(tick.status.success() && String::from_utf8_lossy(&tick.stdout).contains("Dispatched 0"));
        assert_eq!(scalar(&db, "SELECT enabled FROM scan_sources"), 1);
        drop(gate);
        assert!(poll_until(|| scalar(&db, "SELECT COUNT(*) FROM jobs") == 0));
        assert_eq!(
            scalar(
                &db,
                "SELECT COUNT(*) FROM scan_sources WHERE last_fetched_at IS NOT NULL"
            ),
            0
        );
        let manual = spawn_descendant_args(&exe, &locator, &f.paths.data, &["sources:fetch"]);
        assert!(
            manual.status.success() && String::from_utf8_lossy(&manual.stdout).contains("Dispatched 1"),
            "{manual:?}"
        );
        assert!(poll_until(|| scalar(
            &db,
            "SELECT COUNT(*) FROM scan_sources WHERE last_fetched_at IS NOT NULL"
        ) == 1));
        supervisor.quit_via_control(&f);
    }

    fn dispatch(f: &Fixture, owner: u64) -> i64 {
        scope(f, async || {
            let cv = create!(Cv {
                cv_type: CvType::FullStackDeveloper,
                profile_name: "Fixture",
                full_name: "Test",
                role: "Rust",
                location: "Test",
                linkedin_url: "",
                github_url: "",
                summary: "Fixture",
                work_history: laravel::db::Json(vec![]),
                skills: laravel::db::Json(vec![]),
                projects: laravel::db::Json(vec![]),
                education: laravel::db::Json(vec![]),
                certificates: laravel::db::Json(vec![]),
            })
            .await?;
            let scan = create!(ScanRun {
                user_id: owner,
                cv_id: cv.id,
                input: laravel::db::Json(vec!["https://example.com/jobs/1".into()])
            })
            .await?;
            FixtureScan { id: scan.id }.start().await?;
            Ok(scan.id)
        })
    }

    fn frame(ws: &mut WebSocket<TcpStream>) -> Value {
        serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap()
    }

    fn subscribe(f: &Fixture, channel: &str) -> WebSocket<TcpStream> {
        let secrets = InstallationSecrets::load(&f.roots.config).unwrap();
        let key = secrets.reverb_app_key;
        let port = f.ports.reverb;
        assert!(
            !key.is_empty()
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
            "reverb app key must be URL-path-safe"
        );
        let mut req = format!("ws://127.0.0.1:{port}/app/{key}?protocol=7&client=js&version=8.4.0")
            .into_client_request()
            .unwrap();
        req.headers_mut()
            .insert("Origin", format!("http://127.0.0.1:{}", f.ports.http).parse().unwrap());
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(12))).unwrap();
        let (mut ws, _) = tungstenite::client(req, stream).unwrap();
        let data: Value = serde_json::from_str(frame(&mut ws)["data"].as_str().unwrap()).unwrap();
        let socket = data["socket_id"].as_str().unwrap();
        let mut mac = Hmac::<sha2_11::Sha256>::new_from_slice(secrets.reverb_app_secret.as_bytes()).unwrap();
        mac.update(format!("{socket}:{channel}").as_bytes());
        let signature: String = mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
        let auth = format!("{key}:{signature}");
        ws.send(
            json!({"event":"pusher:subscribe","data":{"auth":auth,"channel":channel}})
                .to_string()
                .into(),
        )
        .unwrap();
        assert_eq!(frame(&mut ws)["event"], "pusher_internal:subscription_succeeded");
        ws
    }

    pub fn worker_handles_real_database_queue() {
        let f = fixture();
        let (mut supervisor, db) = boot(&f);
        let owner = scalar(&db, "SELECT user_id FROM local_workspaces") as u64;
        let channel = format!("private-scan-runs.{owner}");
        let first = subscribe(&f, &channel);
        let reverb = children(&f, "reverb")[0];
        assert!(
            std::process::Command::new("kill")
                .args(["-KILL", &reverb.to_string()])
                .status()
                .unwrap()
                .success()
        );
        assert!(poll_until(
            || children(&f, "reverb").len() == 2 && connects(f.ports.reverb)
        ));
        drop(first);
        let mut ws = subscribe(&f, &channel);
        let id = dispatch(&f, owner);
        for event in ["started", "progress", "completed"] {
            let message = frame(&mut ws);
            assert_eq!(message["channel"], channel);
            assert_eq!(message["event"], "ScanRunStream");
            let payload: Value = serde_json::from_str(message["data"].as_str().unwrap()).unwrap();
            assert_eq!(payload["type"], event);
            assert_eq!(payload["run"]["scan_run_id"], id);
        }
        assert!(poll_until(|| scalar(
            &db,
            "SELECT COUNT(*) FROM workflow_runs WHERE status='completed'"
        ) == 1));
        let pid = scope(&f, async || laravel::cache::get::<u32>("scan-worker").await).unwrap();
        assert_eq!(children(&f, "queue"), [pid]);
        assert_eq!(
            scalar(&db, "SELECT COUNT(*) FROM pipelines WHERE status='evaluated'"),
            1
        );
        let completed_scan_count = scalar(
            &db,
            "SELECT COUNT(*) FROM scan_runs WHERE status='completed' AND evaluated=1",
        );
        assert_eq!(completed_scan_count, 1);
        scope(&f, async || {
            app::jobs::RunScan {
                scan_run_id: id,
                ai_revision: None,
            }
            .dispatch()
            .await?;
            Ok(())
        });
        assert!(poll_until(|| scalar(&db, "SELECT COUNT(*) FROM jobs") == 0));
        assert_eq!(scalar(&db, "SELECT COUNT(*) FROM scans"), 1);
        assert_eq!(scalar(&db, "SELECT COUNT(*) FROM failed_jobs"), 0);
        supervisor.quit_via_control(&f);
    }

    pub fn concurrent_scan_and_session_writes() {
        let f = fixture();
        let (mut supervisor, db) = boot(&f);
        let owner = scalar(&db, "SELECT user_id FROM local_workspaces") as u64;
        std::thread::scope(|threads| {
            let writer = threads.spawn(|| {
                let until = std::time::Instant::now() + Duration::from_secs(15);
                let other = Connection::open(&f.paths.database).unwrap();
                let mut writes = 0;
                loop {
                    let mut stream = TcpStream::connect(("127.0.0.1", f.ports.http)).unwrap();
                    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                    write!(
                        stream,
                        "GET /local/boot-proof HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
                        f.ports.http
                    )
                    .unwrap();
                    let mut response = String::new();
                    stream.read_to_string(&mut response).unwrap();
                    assert!(response.starts_with("HTTP/1.1 200"));
                    writes += 1;
                    if scalar(&other, "SELECT COUNT(*) FROM scan_runs WHERE status='completed'") == 1 {
                        break;
                    }
                    assert!(std::time::Instant::now() < until);
                    std::thread::sleep(Duration::from_millis(10));
                }
                writes
            });
            let before = scalar(&db, "SELECT COUNT(*) FROM sessions");
            dispatch(&f, owner);
            let writes = writer.join().unwrap();
            assert!(writes > 1);
            assert!(scalar(&db, "SELECT COUNT(*) FROM sessions") >= before + writes - 1);
        });
        let database_locked_failures = scalar(&db, "SELECT COUNT(*) FROM failed_jobs");
        assert_eq!(database_locked_failures, 0);
        assert_eq!(scalar(&db, "SELECT evaluated FROM scan_runs"), 1);
        supervisor.quit_via_control(&f);
    }
}

#[cfg(target_os = "linux")]
mod server_realtime {
    use std::io::Write as _;
    use std::net::TcpStream;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::time::Duration;

    use app::models::{Cv, CvType, ScanRun, ScanRunStatus, User};
    use app::services::realtime::{ChannelKind, publish};
    use laravel::db;
    use laravel::model::{create, update};
    use laravel::testing::prelude::*;
    use laravel::testing::{TestRequest, TestResponse};
    use serde_json::{Value, json};
    use tungstenite::client::IntoClientRequest;
    use tungstenite::{Message, WebSocket};

    use super::standalone::free_triple;

    const HOST: &str = "cv.example.com";
    const ORIGIN: &str = "https://cv.example.com";
    const CLIENT_IP: &str = "203.0.113.7";
    const GENERATION: &str = "server-realtime-generation-0001";
    const SESSION_COOKIE: &str = "__Host-cv_realtimetest";
    const PASSWORD: &str = "correct horse battery staple";
    const REVERB_KEY: &str = "test-key";
    const REVERB_SECRET: &str = "test-secret";
    const APP_KEY: &str = "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    struct ReverbChild {
        child: Child,
    }

    impl Drop for ReverbChild {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn spawn_reverb(dir: &Path, port: u16) -> ReverbChild {
        let runtime = dir.join("runtime");
        std::fs::create_dir_all(&runtime).expect("reverb runtime dir");
        let log = dir.join("reverb.log");
        let overrides = vec![
            ("APP_KEY".to_owned(), APP_KEY.to_owned()),
            ("APP_ENV".to_owned(), "production".to_owned()),
            ("APP_DEBUG".to_owned(), "false".to_owned()),
            ("APP_URL".to_owned(), ORIGIN.to_owned()),
            ("DATABASE_URL".to_owned(), "sqlite::memory:".to_owned()),
            ("SESSION_DRIVER".to_owned(), "memory".to_owned()),
            ("CACHE_STORE".to_owned(), "memory".to_owned()),
            ("QUEUE_CONNECTION".to_owned(), "sync".to_owned()),
            ("WORKFLOW_STORE".to_owned(), "memory".to_owned()),
            ("BROADCAST_CONNECTION".to_owned(), "reverb".to_owned()),
            ("REVERB_APP_ID".to_owned(), "test-app".to_owned()),
            ("REVERB_APP_KEY".to_owned(), REVERB_KEY.to_owned()),
            ("REVERB_APP_SECRET".to_owned(), REVERB_SECRET.to_owned()),
            ("REVERB_HOST".to_owned(), "127.0.0.1".to_owned()),
            ("REVERB_PORT".to_owned(), port.to_string()),
            ("REVERB_SCHEME".to_owned(), "http".to_owned()),
            ("REVERB_SERVER_HOST".to_owned(), "127.0.0.1".to_owned()),
            ("REVERB_SERVER_PORT".to_owned(), port.to_string()),
            ("REVERB_APP_ALLOWED_ORIGINS".to_owned(), HOST.to_owned()),
            ("REVERB_MAX_REQUEST_SIZE".to_owned(), "100000".to_owned()),
        ];
        let payload = serde_json::to_vec(&json!({
            "version": 1,
            "runtime": runtime,
            "overrides": overrides,
        }))
        .expect("reverb config");
        let mut child = Command::new(std::env::current_exe().expect("test executable"))
            .arg("reverb:start")
            .current_dir(&runtime)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("CV_STANDALONE_CHILD", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::from(std::fs::File::create(&log).expect("reverb log")))
            .spawn()
            .expect("spawn reverb child");
        let mut stdin = child.stdin.take().expect("reverb stdin");
        stdin.write_all(&payload).expect("write reverb config");
        drop(stdin);
        assert!(
            super::standalone::poll_until(|| super::standalone::connects(port)),
            "reverb child did not listen on {port}; log:\n{}",
            std::fs::read_to_string(&log).unwrap_or_default()
        );
        ReverbChild { child }
    }

    fn server_app(dir: &Path, reverb_port: u16) -> Application {
        let cache = dir.join("cache");
        std::fs::create_dir_all(&cache).expect("cache dir");
        let generation = dir.join("generations").join(GENERATION);
        std::fs::create_dir_all(&generation).expect("generation dir");
        std::fs::write(dir.join("active-generation"), GENERATION).expect("active generation");
        std::fs::write(generation.join("active-attempt"), "1").expect("active attempt");
        let reverb_port = reverb_port.to_string();
        app::testing::configure()
            .with_env("APP_URL", ORIGIN)
            .with_env("STANDALONE_SERVER", "true")
            .with_env("STANDALONE_SERVER_ORIGIN", ORIGIN)
            .with_env("STANDALONE_CONFIG_DIR", dir.to_string_lossy().into_owned())
            .with_env("STANDALONE_CACHE_DIR", cache.to_string_lossy().into_owned())
            .with_env("STANDALONE_GENERATION", GENERATION)
            .with_env("STANDALONE_ATTEMPT", "1")
            .with_env("SESSION_DRIVER", "database")
            .with_env("SESSION_LIFETIME", "120")
            .with_env("SESSION_COOKIE", SESSION_COOKIE)
            .with_env("SESSION_SECURE_COOKIE", "true")
            .with_env("SESSION_HTTP_ONLY", "true")
            .with_env("SESSION_PATH", "/")
            .with_env("SESSION_SAME_SITE", "strict")
            .with_env("SESSION_EXPIRE_ON_CLOSE", "true")
            .with_env("BROADCAST_CONNECTION", "reverb")
            .with_env("REVERB_APP_ID", "test-app")
            .with_env("REVERB_APP_KEY", REVERB_KEY)
            .with_env("REVERB_APP_SECRET", REVERB_SECRET)
            .with_env("REVERB_HOST", "127.0.0.1")
            .with_env("REVERB_PORT", &reverb_port)
            .with_env("REVERB_SCHEME", "http")
            .create()
    }

    fn ingress(request: TestRequest) -> TestRequest {
        request
            .header("host", HOST)
            .header("x-forwarded-proto", "https")
            .header("x-forwarded-for", CLIENT_IP)
    }

    async fn seed_owner(app: &Application) -> laravel::Result<User> {
        app.scope(async || {
            let mut owner = User::factory().admin().create().await?;
            let password = laravel::hash::make(PASSWORD).await?;
            update!(owner { password }).await?;
            let now = laravel::now();
            let owner_id = owner.id;
            db::query!(
                "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at) VALUES (1, {owner_id}, true, 0, 'complete', {now}, {now})"
            )
            .insert()
            .await?;
            Ok(owner)
        })
        .await
    }

    async fn login(app: &Application) -> TestResponse {
        let response = ingress(app.post("/admin/login"))
            .header("origin", ORIGIN)
            .form([("password", PASSWORD)])
            .await;
        response.assert_redirect_to("/admin");
        response
    }

    async fn admin_audience(app: &Application, session: &TestResponse) -> String {
        let response = ingress(app.get("/admin")).with_cookies_from(session).await;
        let page = response.assert_ok().assert_inertia();
        page.page().props["realtime_audience"]
            .as_str()
            .expect("realtime_audience prop")
            .to_owned()
    }

    async fn authorize(
        app: &Application,
        session: &TestResponse,
        csrf: &str,
        socket_id: &str,
        channel: &str,
    ) -> TestResponse {
        ingress(app.post("/broadcasting/auth"))
            .header("origin", ORIGIN)
            .header("sec-fetch-site", "cross-site")
            .header("x-csrf-token", csrf)
            .with_cookies_from(session)
            .json(json!({"socket_id": socket_id, "channel_name": channel}))
            .await
    }

    async fn run_scan(app: &Application, owner_id: u64) -> laravel::Result<ScanRun> {
        app.scope(async || {
            let cv = create!(Cv {
                cv_type: CvType::FullStackDeveloper,
                profile_name: "Fixture",
                full_name: "Test",
                role: "Rust",
                location: "Test",
                linkedin_url: "",
                github_url: "",
                summary: "Fixture",
                work_history: laravel::db::Json(vec![]),
                skills: laravel::db::Json(vec![]),
                projects: laravel::db::Json(vec![]),
                education: laravel::db::Json(vec![]),
                certificates: laravel::db::Json(vec![]),
            })
            .await?;
            let scan = create!(ScanRun {
                user_id: owner_id,
                cv_id: cv.id,
                input: laravel::db::Json(vec!["https://example.com/jobs/1".into()])
            })
            .await?;
            app::services::job_scan::runs::execute_scan_run(scan, &super::job_source::one_job(), &cv).await
        })
        .await
    }

    struct Socket {
        ws: WebSocket<TcpStream>,
        socket_id: String,
    }

    fn connect_socket(port: u16) -> Socket {
        assert!(
            !REVERB_KEY.is_empty()
                && REVERB_KEY
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
            "reverb app key must be URL-path-safe"
        );
        let mut request = format!("ws://127.0.0.1:{port}/app/{REVERB_KEY}?protocol=7&client=js&version=8.4.0")
            .into_client_request()
            .expect("websocket request");
        request
            .headers_mut()
            .insert("Origin", ORIGIN.parse().expect("origin header"));
        let stream = TcpStream::connect(("127.0.0.1", port)).expect("connect reverb");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("read timeout");
        let (mut ws, _) = tungstenite::client(request, stream).expect("websocket handshake");
        let message = read_json(&mut ws, Duration::from_secs(5)).expect("connection established");
        assert_eq!(message["event"], "pusher:connection_established", "{message}");
        let data: Value = serde_json::from_str(message["data"].as_str().expect("event data")).expect("event data json");
        let socket_id = data["socket_id"].as_str().expect("socket id").to_owned();
        Socket { ws, socket_id }
    }

    fn read_json(ws: &mut WebSocket<TcpStream>, timeout: Duration) -> Option<Value> {
        ws.get_mut().set_read_timeout(Some(timeout)).expect("set timeout");
        loop {
            match ws.read() {
                Ok(Message::Text(text)) => {
                    return Some(serde_json::from_str(text.as_str()).expect("websocket json"));
                }
                Ok(Message::Ping(payload)) => {
                    let _ = ws.send(Message::Pong(payload));
                }
                Ok(Message::Close(_)) => return None,
                Ok(_) => {}
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return None;
                }
                Err(error) => panic!("websocket read failed: {error}"),
            }
        }
    }

    fn subscribe(socket: &mut Socket, channel: &str, auth: &str) {
        socket
            .ws
            .send(
                json!({"event": "pusher:subscribe", "data": {"auth": auth, "channel": channel}})
                    .to_string()
                    .into(),
            )
            .expect("subscribe send");
        let message = read_json(&mut socket.ws, Duration::from_secs(5)).expect("subscription response");
        assert_eq!(message["event"], "pusher_internal:subscription_succeeded", "{message}");
        assert_eq!(message["channel"], channel);
    }

    fn frame_payload(frame: &Value) -> Value {
        serde_json::from_str(frame["data"].as_str().expect("frame data")).expect("frame payload json")
    }

    pub fn server_private_realtime_isolates_logins() {
        let dir = tempfile::tempdir().expect("tempdir");
        let port = free_triple().reverb;
        let _reverb = spawn_reverb(dir.path(), port);
        let app = server_app(dir.path(), port);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");

        let owner = runtime.block_on(seed_owner(&app)).expect("seed owner");
        let owner_id = owner.id;

        // A completed job with zero live sessions still persists its full result.
        let scan = runtime.block_on(run_scan(&app, owner_id)).expect("zero-session scan");
        assert_eq!(scan.status, ScanRunStatus::Completed);
        assert_eq!(scan.evaluated, 1);
        let (complete_scans, evaluated_pipelines) = runtime
            .block_on(app.scope(async || {
                let scans: Option<i64> =
                    db::query!("SELECT COUNT(*) FROM scan_runs WHERE status = 'completed' AND evaluated = 1")
                        .scalar()
                        .await?;
                let pipelines: Option<i64> = db::query!("SELECT COUNT(*) FROM pipelines WHERE status = 'evaluated'")
                    .scalar()
                    .await?;
                Ok::<_, laravel::Error>((scans.unwrap_or_default(), pipelines.unwrap_or_default()))
            }))
            .expect("scan db check");
        assert_eq!((complete_scans, evaluated_pipelines), (1, 1));

        // Login A: the live HTTP /broadcasting/auth grants the real socket subscription.
        let login_a = runtime.block_on(login(&app));
        let audience_a = runtime.block_on(admin_audience(&app, &login_a));
        let csrf_a = login_a.cookie("XSRF-TOKEN").expect("csrf a");
        let mut socket_a = connect_socket(port);
        let channel_a = format!("private-server.scan-runs.{audience_a}");
        let auth_a = runtime
            .block_on(authorize(&app, &login_a, &csrf_a, &socket_a.socket_id, &channel_a))
            .assert_ok()
            .json();
        let auth_a = auth_a["auth"].as_str().expect("auth a").to_owned();
        subscribe(&mut socket_a, &channel_a, &auth_a);

        // Wrong channel/audience, missing cookie, foreign owner, wrong Origin and CSRF are denied.
        let legacy = format!("private-scan-runs.{owner_id}");
        runtime
            .block_on(authorize(&app, &login_a, &csrf_a, &socket_a.socket_id, &legacy))
            .assert_status(403);
        let guessed = "0123456789abcdef0123456789abcdef";
        assert_ne!(guessed, audience_a);
        runtime
            .block_on(authorize(
                &app,
                &login_a,
                &csrf_a,
                &socket_a.socket_id,
                &format!("private-server.scan-runs.{guessed}"),
            ))
            .assert_status(403);
        runtime
            .block_on(async {
                ingress(app.post("/broadcasting/auth"))
                    .header("origin", ORIGIN)
                    .header("sec-fetch-site", "same-origin")
                    .json(json!({"socket_id": socket_a.socket_id, "channel_name": channel_a}))
                    .await
            })
            .assert_status(403);
        let foreign = runtime
            .block_on(app.scope(async || {
                let mut foreign = User::factory().admin().create().await?;
                let password = laravel::hash::make(PASSWORD).await?;
                update!(foreign { password }).await?;
                Ok::<_, laravel::Error>(foreign)
            }))
            .expect("foreign user");
        runtime
            .block_on(async {
                ingress(app.post("/broadcasting/auth"))
                    .acting_as(&foreign)
                    .with_cookies_from(&login_a)
                    .header("origin", ORIGIN)
                    .header("sec-fetch-site", "same-origin")
                    .json(json!({"socket_id": socket_a.socket_id, "channel_name": channel_a}))
                    .await
            })
            .assert_status(403);
        runtime
            .block_on(async {
                ingress(app.post("/broadcasting/auth"))
                    .header("origin", "https://evil.example")
                    .header("sec-fetch-site", "same-origin")
                    .with_cookies_from(&login_a)
                    .json(json!({"socket_id": socket_a.socket_id, "channel_name": channel_a}))
                    .await
            })
            .assert_status(403);
        runtime
            .block_on(async {
                ingress(app.post("/broadcasting/auth"))
                    .header("origin", ORIGIN)
                    .header("sec-fetch-site", "cross-site")
                    .header("x-csrf-token", "wrong-token")
                    .with_cookies_from(&login_a)
                    .json(json!({"socket_id": socket_a.socket_id, "channel_name": channel_a}))
                    .await
            })
            .assert_status(403)
            .assert_header("x-csrf-error", "token-mismatch");

        // Publishing after login delivers exactly one frame to the matching audience.
        runtime
            .block_on(app.scope(async || {
                publish(ChannelKind::ScanRuns, owner_id, json!({"type": "started", "seq": 1})).await;
                Ok::<_, laravel::Error>(())
            }))
            .expect("publish");
        let frame = read_json(&mut socket_a.ws, Duration::from_secs(5)).expect("published frame");
        assert_eq!(frame["event"], "ScanRunStream");
        assert_eq!(frame["channel"], channel_a);
        assert_eq!(frame_payload(&frame), json!({"type": "started", "seq": 1}));
        assert!(
            read_json(&mut socket_a.ws, Duration::from_millis(400)).is_none(),
            "expected exactly one frame"
        );

        // A new login has its own audience; the old cookie cannot authorize it.
        let login_b = runtime.block_on(login(&app));
        let audience_b = runtime.block_on(admin_audience(&app, &login_b));
        assert_ne!(audience_a, audience_b);
        let csrf_b = login_b.cookie("XSRF-TOKEN").expect("csrf b");
        let mut socket_b = connect_socket(port);
        let channel_b = format!("private-server.scan-runs.{audience_b}");
        let auth_b = runtime
            .block_on(authorize(&app, &login_b, &csrf_b, &socket_b.socket_id, &channel_b))
            .assert_ok()
            .json();
        let auth_b = auth_b["auth"].as_str().expect("auth b").to_owned();
        subscribe(&mut socket_b, &channel_b, &auth_b);
        runtime
            .block_on(authorize(&app, &login_a, &csrf_a, &socket_a.socket_id, &channel_b))
            .assert_status(403);

        runtime
            .block_on(app.scope(async || {
                publish(ChannelKind::ScanRuns, owner_id, json!({"type": "both"})).await;
                Ok::<_, laravel::Error>(())
            }))
            .expect("publish both");
        let frame_a = read_json(&mut socket_a.ws, Duration::from_secs(5)).expect("frame a");
        assert_eq!(frame_a["channel"], channel_a);
        assert_eq!(frame_payload(&frame_a), json!({"type": "both"}));
        let frame_b = read_json(&mut socket_b.ws, Duration::from_secs(5)).expect("frame b");
        assert_eq!(frame_b["channel"], channel_b);
        assert_eq!(frame_payload(&frame_b), json!({"type": "both"}));

        // Close the second socket, log out (revoking all sessions), then create
        // a new run/event: the stale first socket gets the non-sensitive lock
        // but no later private event; the persisted result remains complete.
        drop(socket_b);
        let logged_out = runtime.block_on(async {
            ingress(app.post("/admin/logout"))
                .header("origin", ORIGIN)
                .with_cookies_from(&login_a)
                .await
        });
        logged_out.assert_redirect_to("/admin/login");
        let lock = read_json(&mut socket_a.ws, Duration::from_secs(5)).expect("lock frame");
        assert_eq!(lock["event"], "LocalLock");
        assert_eq!(lock["channel"], channel_a);
        assert_eq!(frame_payload(&lock), json!({"locked": true}));

        let second_scan = runtime.block_on(run_scan(&app, owner_id)).expect("post-logout scan");
        assert_eq!(second_scan.status, ScanRunStatus::Completed);
        runtime
            .block_on(app.scope(async || {
                publish(ChannelKind::ScanRuns, owner_id, json!({"type": "after_logout"})).await;
                Ok::<_, laravel::Error>(())
            }))
            .expect("publish after logout");
        assert!(
            read_json(&mut socket_a.ws, Duration::from_millis(800)).is_none(),
            "old socket received a private event after logout"
        );
        let completed: Option<i64> = runtime
            .block_on(app.scope(async || {
                db::query!("SELECT COUNT(*) FROM scan_runs WHERE status = 'completed'")
                    .scalar()
                    .await
            }))
            .expect("completed count");
        assert_eq!(completed, Some(2));
        runtime
            .block_on(authorize(&app, &login_a, &csrf_a, &socket_a.socket_id, &channel_a))
            .assert_status(403);
    }
}
