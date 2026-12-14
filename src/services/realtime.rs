use laravel::broadcast;

use crate::support::apply_runs::ApplyRunFrame;
use crate::support::assistant::AssistantFrame;
use crate::support::scan_runs::ScanRunFrame;

pub fn scan_runs_channel(user_id: u64) -> String {
    format!("scan-runs.{user_id}")
}

pub fn apply_runs_channel(user_id: u64) -> String {
    format!("apply-runs.{user_id}")
}

pub fn assistant_channel(user_id: u64) -> String {
    format!("assistant.{user_id}")
}

pub async fn broadcast_scan_run(user_id: u64, frame: ScanRunFrame) {
    if let Err(error) = broadcast::private(scan_runs_channel(user_id))
        .send_now("ScanRunStream", frame)
        .await
    {
        tracing::warn!(%error, "scan run broadcast failed");
    }
}

pub async fn broadcast_apply_run(user_id: u64, frame: ApplyRunFrame) {
    if let Err(error) = broadcast::private(apply_runs_channel(user_id))
        .send_now("ApplyRunStream", frame)
        .await
    {
        tracing::warn!(%error, "apply run broadcast failed");
    }
}

pub async fn broadcast_assistant(user_id: u64, frame: AssistantFrame) {
    if let Err(error) = broadcast::private(assistant_channel(user_id))
        .send_now("AssistantStream", frame)
        .await
    {
        tracing::warn!(%error, "assistant broadcast failed");
    }
}
