use laravel::queue::Queueable;
use laravel::time::ToSpan;
use laravel::workflow::{Run, Token, workflow};
use serde::{Deserialize, Serialize};

use crate::config::services::{Ai as AiConfig, Scan as ScanConfig};
use crate::models::{ApplyRun, ApplyRunStatus};
use crate::services::application::{ApplyOutcome, ApplyPhase, ApplySession, ApplyStatus, run_phase};
use crate::services::browser::BrowserSettings;
use crate::services::job_scan::ai::AiClient;
use crate::support::apply_runs;

#[derive(Queueable)]
pub struct ApplyToPipeline {
    pub apply_run_id: i64,
    #[serde(default)]
    pub ai_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ApplyCommand {
    Resume { phase: i64 },
}

pub fn apply_resume_token(run_id: i64) -> Token<ApplyCommand> {
    Token::new(format!("apply.{run_id}.resume"))
}

#[workflow(name = "apply.pipeline", queue = "apply")]
impl ApplyToPipeline {
    async fn handle(self, run: &Run) -> laravel::Result<()> {
        // Revoked attempt (drain/storage move): start no step of this
        // run. The advance job settles unstarted and interrupted-work
        // recovery owns the apply row at next boot, exactly as after a
        // worker crash. In-flight invocations already past this check
        // complete their steps gracefully.
        #[cfg(feature = "standalone")]
        if !crate::standalone::control::web_admitted() {
            return Ok(());
        }
        let Some(session) = run.step("prepare", self.prepare()).await? else {
            return Ok(());
        };
        let mut session = session;
        let mut phase = 1;
        let mut inbox = run.inbox_for::<ApplyCommand>(apply_resume_token(self.apply_run_id));

        loop {
            if run
                .step(
                    format!("check cancelled {phase}"),
                    apply_runs::cancelled(self.apply_run_id),
                )
                .await?
            {
                return Ok(());
            }

            run.step(
                format!("set phase {phase}"),
                apply_runs::set_phase(self.apply_run_id, phase),
            )
            .await?;

            let result = run
                .step(format!("agent phase {phase}"), self.phase(session, phase > 1))
                .tries(1)
                .timeout(10.minutes())
                .await?;
            let ApplyPhase {
                outcome,
                session: next_session,
                cancelled,
            } = result;
            session = next_session;

            if cancelled
                || run
                    .step(
                        format!("check cancelled after {phase}"),
                        apply_runs::cancelled(self.apply_run_id),
                    )
                    .await?
            {
                return Ok(());
            }

            let ApplyOutcome { status, message } = outcome;

            match status {
                ApplyStatus::Ready => {
                    run.step(
                        "mark ready",
                        apply_runs::set_status(self.apply_run_id, ApplyRunStatus::Ready, Some(message.as_str()), None),
                    )
                    .await?;
                    return Ok(());
                }
                ApplyStatus::Failed => {
                    run.step(
                        "mark failed",
                        apply_runs::set_status(
                            self.apply_run_id,
                            ApplyRunStatus::Failed,
                            Some(message.as_str()),
                            Some(message.as_str()),
                        ),
                    )
                    .await?;
                    return Ok(());
                }
                ApplyStatus::NeedsHuman => {
                    session.last_blocker = Some(message.clone());

                    let apply_run_id = self.apply_run_id;
                    run.step(format!("needs human {phase}"), async move {
                        apply_runs::set_phase(apply_run_id, phase).await?;
                        apply_runs::set_status(apply_run_id, ApplyRunStatus::NeedsHuman, Some(message.as_str()), None)
                            .await
                    })
                    .await?;

                    loop {
                        match inbox.next().timeout(1.hours()).await? {
                            Some(ApplyCommand::Resume { phase: resume_phase }) if resume_phase == phase => {
                                run.step(
                                    format!("resume phase {phase}"),
                                    apply_runs::set_status(
                                        self.apply_run_id,
                                        ApplyRunStatus::Running,
                                        Some("Resumed; continuing the application."),
                                        None,
                                    ),
                                )
                                .await?;
                                phase += 1;
                                break;
                            }
                            Some(ApplyCommand::Resume { .. }) => {}
                            None => {
                                run.step(
                                    "cancel timeout",
                                    apply_runs::set_status(
                                        self.apply_run_id,
                                        ApplyRunStatus::Cancelled,
                                        Some("Waiting for you timed out after 1 hour; the tab is still open."),
                                        None,
                                    ),
                                )
                                .await?;
                                return Ok(());
                            }
                        }
                    }
                }
            }
        }
    }

    async fn failed(self, error: &laravel::Error) {
        let _ = apply_runs::set_status(
            self.apply_run_id,
            ApplyRunStatus::Failed,
            Some("The apply run failed."),
            Some(&error.to_string()),
        )
        .await;
    }
}

impl ApplyToPipeline {
    async fn prepare(&self) -> laravel::Result<Option<ApplySession>> {
        let Some(run) = ApplyRun::find(self.apply_run_id).await? else {
            return Ok(None);
        };

        crate::actions::application::prepare(&run).await
    }

    async fn phase(&self, session: ApplySession, resume: bool) -> laravel::Result<ApplyPhase> {
        // A recorded "check cancelled" may predate the worker interruption.
        let Some(row) = ApplyRun::find(self.apply_run_id)
            .await?
            .filter(|row| matches!(row.status, ApplyRunStatus::Queued | ApplyRunStatus::Running))
        else {
            return Ok(ApplyPhase {
                outcome: ApplyOutcome {
                    status: ApplyStatus::Failed,
                    message: "Apply stopped.".into(),
                },
                session,
                cancelled: true,
            });
        };
        let config = laravel::config();
        let settings = BrowserSettings::from_config(config.section::<ScanConfig>(), &config.app.base_path)
            .map_err(crate::services::application::ApplyError::Browser)
            .map_err(|error| laravel::Error::msg(error.to_string()))?;
        // Compare the pin before the first provider call of this step,
        // for delayed and resumed phases alike.
        if let Some(message) = crate::services::job_scan::ai::ai_pin_mismatch(self.ai_revision) {
            return Err(laravel::Error::msg(message));
        }
        let ai = AiClient::new(config.section::<AiConfig>()).map_err(|error| laravel::Error::msg(error.to_string()))?;
        run_phase(&ai, &settings, session, resume, self.apply_run_id, row.user_id)
            .await
            .map_err(|error| laravel::Error::msg(error.to_string()))
    }
}
