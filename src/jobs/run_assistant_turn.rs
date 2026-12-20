use std::time::Instant;

use aisdk::core::LanguageModelStreamChunkType;
use futures::StreamExt;
use laravel::queue::{IntoMiddleware, Queueable, job};

use crate::config::services::Ai as AiConfig;
use crate::models::{AssistantMessage, AssistantRole, AssistantStatus};
use crate::services::ai::{STREAM_INCOMPLETE, StreamWatch, stream_failed_message};
use crate::services::assistant::state::AssistantTurnState;
use crate::services::assistant::tools::tools;
use crate::services::assistant::turn::{
    abandon_turn, fail_message, finish_message, parse_tool_output, persist_progress,
};
use crate::services::assistant::{build_history, build_recent_results, build_system_prompt};
use crate::services::job_scan::ai::{AiClient, ai_pin_mismatch};
use crate::services::realtime::broadcast_assistant;
use crate::support::assistant::{AssistantFrame, AssistantMessageView};

#[derive(Queueable)]
pub struct RunAssistantTurn {
    pub message_id: i64,
    #[serde(default)]
    pub ai_revision: Option<u64>,
}

#[job(queue = "assistant", timeout = 10.minutes())]
impl RunAssistantTurn {
    fn middleware(&self) -> impl IntoMiddleware {
        crate::jobs::standalone_admission
    }

    async fn handle(self) -> laravel::Result<()> {
        let Some(message) = AssistantMessage::find(self.message_id).await? else {
            return Ok(());
        };

        if message.role != AssistantRole::Assistant || message.status != AssistantStatus::Streaming {
            return Ok(());
        }

        if let Some(message_text) = ai_pin_mismatch(self.ai_revision) {
            return fail_turn(&message, &message_text).await;
        }

        let Some(cv) = crate::support::cvs::active().await? else {
            return fail_turn(&message, "No active CV is configured.").await;
        };
        let mut views: Vec<AssistantMessageView> = AssistantMessage::query()
            .filter(AssistantMessage::user_id.eq(message.user_id))
            .filter(AssistantMessage::id.lt(message.id))
            .order_by(AssistantMessage::id.desc())
            .limit(20)
            .get()
            .await?
            .iter()
            .map(AssistantMessageView::from)
            .collect();
        views.reverse();

        let recent_results = build_recent_results(&views, 10);
        let base_profiles = crate::models::Cv::query()
            .filter(crate::models::Cv::pipeline_id.is_null())
            .order_by(crate::models::Cv::id.asc())
            .get()
            .await?
            .iter()
            .map(|base| (base.id, base.profile_name.clone()))
            .collect::<Vec<_>>();
        let system = build_system_prompt(&cv, &base_profiles, &recent_results);

        let ai = match AiClient::new(laravel::config().section::<AiConfig>()) {
            Ok(ai) => ai,
            Err(error) => return fail_turn(&message, &error.to_string()).await,
        };
        let history = build_history(&views, ai.supports_reasoning_replay());

        let mut response = match ai.stream_chat(system, history, tools(message.user_id)).await {
            Ok(response) => response,
            Err(error) => return fail_turn(&message, &error.to_string()).await,
        };

        let mut state = AssistantTurnState::new(message.id);
        let mut watch = StreamWatch::default();
        let mut last_flush = Instant::now();
        let mut stream_failed = false;

        {
            let stream = &mut response.stream;
            while let Some(chunk) = stream.next().await {
                if let Err(error) = watch.observe(&chunk) {
                    return fail_turn_with_state(&message, &state, error).await;
                }

                match chunk {
                    LanguageModelStreamChunkType::ReasoningDelta(delta) => state.push_reasoning(&delta),
                    LanguageModelStreamChunkType::TextDelta(delta) => state.push_text(&delta),
                    LanguageModelStreamChunkType::ToolCallAvailable(info) => {
                        state.tool_started(&info.tool.name, info.input.clone());
                        broadcast_assistant(
                            message.user_id,
                            AssistantFrame::ToolStart {
                                message_id: message.id,
                                tool: info.tool.name,
                                input: info.input,
                            },
                        )
                        .await;
                    }
                    LanguageModelStreamChunkType::ToolCallEnd(info) => {
                        let raw = match &info.output {
                            Ok(value) => value.clone(),
                            Err(error) => {
                                serde_json::json!({ "kind": "error", "message": error.to_string() })
                            }
                        };
                        let (output, error) = parse_tool_output(&raw);

                        state.tool_finished(&info.tool.name, &output);
                        broadcast_assistant(
                            message.user_id,
                            AssistantFrame::ToolEnd {
                                message_id: message.id,
                                tool: info.tool.name,
                                output,
                                error,
                            },
                        )
                        .await;
                    }
                    LanguageModelStreamChunkType::Failed(_) => {
                        stream_failed = true;
                        break;
                    }
                    LanguageModelStreamChunkType::Incomplete(_) => {
                        return fail_turn_with_state(&message, &state, STREAM_INCOMPLETE).await;
                    }
                    _ => {}
                }

                if state.should_flush(last_flush.elapsed()) {
                    let frames = state.drain_frames();
                    persist_progress(&message, &state).await?;

                    for frame in frames {
                        broadcast_assistant(message.user_id, frame).await;
                    }

                    last_flush = Instant::now();
                }
            }
        }

        if stream_failed {
            let error = stream_failed_message(&response).await;
            return fail_turn_with_state(&message, &state, &error).await;
        }

        if let Err(error) = watch.finish() {
            return fail_turn_with_state(&message, &state, error).await;
        }

        finish_message(&message, &state, ai.model()).await?;

        for frame in state.finish_frames() {
            broadcast_assistant(message.user_id, frame).await;
        }
        Ok(())
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        if let Some(message) = AssistantMessage::find(self.message_id).await?
            && message.status == AssistantStatus::Streaming
        {
            let failed = fail_message(&message, &error.to_string()).await?;
            broadcast_assistant(
                message.user_id,
                AssistantFrame::Failed {
                    message_id: failed.id,
                    error: error.to_string(),
                },
            )
            .await;
        }

        Ok(())
    }
}

async fn fail_turn(message: &AssistantMessage, error: &str) -> laravel::Result<()> {
    let failed = fail_message(message, error).await?;
    broadcast_assistant(
        message.user_id,
        AssistantFrame::Failed {
            message_id: failed.id,
            error: error.to_string(),
        },
    )
    .await;

    Err(laravel::Error::msg(error))
}

async fn fail_turn_with_state(
    message: &AssistantMessage,
    state: &AssistantTurnState,
    error: &str,
) -> laravel::Result<()> {
    let failed = abandon_turn(message, state, error).await?;

    for result in &state.results {
        broadcast_assistant(
            message.user_id,
            AssistantFrame::Result {
                message_id: message.id,
                result: result.clone(),
            },
        )
        .await;
    }

    broadcast_assistant(
        message.user_id,
        AssistantFrame::Failed {
            message_id: failed.id,
            error: error.to_string(),
        },
    )
    .await;

    Err(laravel::Error::msg(error))
}
