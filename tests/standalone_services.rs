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
    let trials = [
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
    ]
    .map(|(name, test)| {
        Trial::test(name, move || {
            let _guard = standalone::serial_guard();
            test();
            Ok(())
        })
    });
    libtest_mimic::run(&Arguments::from_args(), trials.into()).exit()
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
        let encoded: String = url::form_urlencoded::byte_serialize(key.as_bytes()).collect();
        let mut req = format!("ws://127.0.0.1:{port}/app/{encoded}?protocol=7&client=js&version=8.4.0")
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
