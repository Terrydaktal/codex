use crate::JsonSchema;
use crate::TS;
use serde::Deserialize;
use serde::Serialize;

/// Remove a client-identified steer only while it is still pending in this turn.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct TurnRecallInputParams {
    pub thread_id: String,
    pub expected_turn_id: String,
    pub client_user_message_id: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct TurnRecallInputResponse {
    /// False means the message was not pending; no committed input is undone.
    pub recalled: bool,
}
