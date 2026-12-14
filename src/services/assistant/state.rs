use std::time::Duration;

use crate::support::assistant::{AssistantActivity, AssistantFrame, AssistantResult};

pub struct AssistantTurnState {
    pub message_id: i64,
    pub reasoning: String,
    pub text: String,
    pub activities: Vec<AssistantActivity>,
    pub results: Vec<AssistantResult>,
    pub pending_reasoning: String,
    pub pending_text: String,
}

impl AssistantTurnState {
    pub fn new(message_id: i64) -> Self {
        Self {
            message_id,
            reasoning: String::new(),
            text: String::new(),
            activities: Vec::new(),
            results: Vec::new(),
            pending_reasoning: String::new(),
            pending_text: String::new(),
        }
    }

    pub fn push_reasoning(&mut self, delta: &str) {
        self.reasoning.push_str(delta);
        self.pending_reasoning.push_str(delta);
    }

    pub fn push_text(&mut self, delta: &str) {
        self.text.push_str(delta);
        self.pending_text.push_str(delta);
    }

    pub fn tool_started(&mut self, tool: &str, input: serde_json::Value) {
        self.activities.push(AssistantActivity {
            tool: tool.into(),
            input,
            output: None,
            error: None,
        });
    }

    pub fn tool_finished(&mut self, tool: &str, output: &serde_json::Value) -> Option<AssistantResult> {
        let parsed = match output {
            serde_json::Value::String(raw) => serde_json::from_str::<serde_json::Value>(raw).ok(),
            other => Some(other.clone()),
        };
        let error = parsed
            .as_ref()
            .and_then(error_message)
            .or_else(|| error_message(output));

        if let Some(activity) = self
            .activities
            .iter_mut()
            .rev()
            .find(|activity| activity.tool == tool && activity.output.is_none())
        {
            activity.output = parsed.clone();
            activity.error = error;
        }

        let result = parsed.and_then(|value| serde_json::from_value::<AssistantResult>(value).ok());

        if let Some(result) = &result
            && !self.results.contains(result)
        {
            self.results.push(result.clone());
        }

        result
    }

    pub fn should_flush(&self, elapsed: Duration) -> bool {
        self.pending_reasoning.chars().count() + self.pending_text.chars().count() >= 200
            || elapsed >= Duration::from_millis(100)
    }

    pub fn drain_frames(&mut self) -> Vec<AssistantFrame> {
        let mut frames = Vec::new();

        if !self.pending_reasoning.is_empty() {
            frames.push(AssistantFrame::ReasoningDelta {
                message_id: self.message_id,
                delta: std::mem::take(&mut self.pending_reasoning),
            });
        }

        if !self.pending_text.is_empty() {
            frames.push(AssistantFrame::TextDelta {
                message_id: self.message_id,
                delta: std::mem::take(&mut self.pending_text),
            });
        }

        frames
    }

    pub fn finish_frames(&mut self) -> Vec<AssistantFrame> {
        let mut frames = self.drain_frames();

        for result in &self.results {
            frames.push(AssistantFrame::Result {
                message_id: self.message_id,
                result: result.clone(),
            });
        }

        frames.push(AssistantFrame::Done {
            message_id: self.message_id,
        });

        frames
    }
}

fn error_message(value: &serde_json::Value) -> Option<String> {
    if let Some(object) = value.as_object()
        && object.get("kind").and_then(serde_json::Value::as_str) == Some("error")
    {
        return object
            .get("message")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
    }

    value
        .as_str()
        .filter(|text| text.starts_with("Error: "))
        .map(|text| text.trim_start_matches("Error: ").to_string())
}
