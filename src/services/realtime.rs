use laravel::broadcast;
use serde::Serialize;
use serde_json::{Value, json};

use crate::support::apply_runs::ApplyRunFrame;
use crate::support::assistant::AssistantFrame;
use crate::support::scan_runs::ScanRunFrame;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelKind {
    ScanRuns,
    ApplyRuns,
    Assistant,
}

impl ChannelKind {
    pub const ALL: [Self; 3] = [Self::ScanRuns, Self::ApplyRuns, Self::Assistant];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::ScanRuns => "scan-runs",
            Self::ApplyRuns => "apply-runs",
            Self::Assistant => "assistant",
        }
    }

    pub const fn event_name(self) -> &'static str {
        match self {
            Self::ScanRuns => "ScanRunStream",
            Self::ApplyRuns => "ApplyRunStream",
            Self::Assistant => "AssistantStream",
        }
    }
}

/// Server mode scopes private channels to one login audience; hosted and
/// desktop keep the per-user channel name unchanged.
pub fn channel_name(kind: ChannelKind, user_id: u64, audience: Option<&str>) -> String {
    match audience {
        Some(audience) => format!("server.{}.{audience}", kind.slug()),
        None => format!("{}.{user_id}", kind.slug()),
    }
}

/// Serialize one frame and publish it to the current owner audiences in
/// server mode (none on an empty or failed lookup, never a wildcard or
/// user-channel fallback) or to the per-user channel otherwise.
pub async fn publish<F: Serialize>(kind: ChannelKind, user_id: u64, frame: F) {
    let frame = match serde_json::to_value(frame) {
        Ok(frame) => frame,
        Err(_) => {
            tracing::warn!(kind = kind.slug(), "realtime frame serialization failed");
            return;
        }
    };

    #[cfg(feature = "standalone")]
    if crate::config::services::server_mode() {
        let audiences = match crate::models::LocalSession::active_audiences(user_id).await {
            Ok(audiences) => audiences,
            Err(_) => {
                tracing::warn!(kind = kind.slug(), "realtime audience lookup failed");
                return;
            }
        };
        for audience in audiences {
            let channel = channel_name(kind, user_id, Some(&audience));
            send(kind, kind.event_name(), channel, frame.clone()).await;
        }
        return;
    }

    let channel = channel_name(kind, user_id, None);
    send(kind, kind.event_name(), channel, frame).await;
}

async fn send(kind: ChannelKind, event: &str, channel: String, frame: Value) {
    if broadcast::private(channel).send_now(event, frame).await.is_err() {
        tracing::warn!(kind = kind.slug(), event, "realtime broadcast failed");
    }
}

/// Capture active audiences before a credential or logout revocation so
/// best-effort lock instructions can still address the old sockets.
pub(crate) async fn capture_audiences(user_id: u64) -> Vec<String> {
    #[cfg(feature = "standalone")]
    if crate::config::services::server_mode() {
        return match crate::models::LocalSession::active_audiences(user_id).await {
            Ok(audiences) => audiences,
            Err(_) => {
                tracing::warn!("realtime audience lookup failed");
                Vec::new()
            }
        };
    }
    let _ = user_id;
    Vec::new()
}

pub(crate) async fn publish_local_lock(user_id: u64, audiences: &[String]) {
    let frame = json!({ "locked": true });
    let _ = audiences;
    #[cfg(feature = "standalone")]
    if crate::config::services::server_mode() {
        for audience in audiences {
            for kind in ChannelKind::ALL {
                send(
                    kind,
                    "LocalLock",
                    channel_name(kind, user_id, Some(audience)),
                    frame.clone(),
                )
                .await;
            }
        }
        return;
    }
    for kind in ChannelKind::ALL {
        send(kind, "LocalLock", channel_name(kind, user_id, None), frame.clone()).await;
    }
}

pub async fn broadcast_scan_run(user_id: u64, frame: ScanRunFrame) {
    publish(ChannelKind::ScanRuns, user_id, frame).await;
}

pub async fn broadcast_apply_run(user_id: u64, frame: ApplyRunFrame) {
    publish(ChannelKind::ApplyRuns, user_id, frame).await;
}

pub async fn broadcast_assistant(user_id: u64, frame: AssistantFrame) {
    publish(ChannelKind::Assistant, user_id, frame).await;
}
