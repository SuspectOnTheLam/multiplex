//! M4 shell wire types (protocols.md §6.4.8): feedback. Owner: shell.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FeedbackKind {
    #[default]
    Feedback,
    Prompt,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackSendParams {
    pub kind: FeedbackKind,
    /// 1–10,000 chars.
    pub body: String,
    pub include_diagnostics: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackSendResult {
    pub id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackPreviewParams {
    pub include_diagnostics: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackPreviewResult {
    /// Exactly the `meta` `feedback.send` would upload.
    pub meta: Value,
}

/// Max feedback body length.
pub const MAX_FEEDBACK_CHARS: usize = 10_000;

pub const METHODS: &[&str] = &["feedback.send", "feedback.preview"];

pub mod methods {
    use super::*;
    use crate::rpc::rpc_method;

    rpc_method!(
        FeedbackSend,
        "feedback.send",
        FeedbackSendParams,
        FeedbackSendResult
    );
    rpc_method!(
        FeedbackPreview,
        "feedback.preview",
        FeedbackPreviewParams,
        FeedbackPreviewResult
    );
}
