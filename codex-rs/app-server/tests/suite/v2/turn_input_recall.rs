//! Exercise recall while a real turn is blocked on a client-owned tool, not a timer.

use anyhow::Result;
use app_test_support::MockResponsesConfig;
use app_test_support::TestAppServer;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::DynamicToolCallResponse;
use codex_app_server_protocol::DynamicToolFunctionSpec;
use codex_app_server_protocol::DynamicToolSpec;
use codex_app_server_protocol::ServerRequest;
use codex_app_server_protocol::ThreadHistoryMode;
use codex_app_server_protocol::ThreadStartParams;
use codex_app_server_protocol::TurnCompletedNotification;
use codex_app_server_protocol::TurnRecallInputParams;
use codex_app_server_protocol::TurnRecallInputResponse;
use codex_app_server_protocol::TurnStartParams;
use codex_app_server_protocol::TurnStartResponse;
use codex_app_server_protocol::TurnStatus;
use codex_app_server_protocol::TurnSteerParams;
use codex_app_server_protocol::TurnSteerResponse;
use codex_app_server_protocol::UserInput;
use core_test_support::responses;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::timeout;

#[test_case::test_case(ThreadHistoryMode::Legacy; "legacy")]
#[test_case::test_case(ThreadHistoryMode::Paginated; "paginated")]
#[tokio::test]
async fn recall_removes_only_pending_input_without_interrupting_the_turn(
    history_mode: ThreadHistoryMode,
) -> Result<()> {
    let server = responses::start_mock_server().await;
    let first = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_response_created("response-1"),
            responses::ev_function_call("barrier-call", "barrier", "{}"),
            responses::ev_completed("response-1"),
        ]),
    )
    .await;
    let home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri()).write(home.path())?;
    let mut app = TestAppServer::builder()
        .with_codex_home(home.path())
        .build()
        .await?;
    app.initialize().await?;
    let thread = app.start_thread(ThreadStartParams {
        history_mode: Some(history_mode),
        dynamic_tools: Some(vec![DynamicToolSpec::Function(DynamicToolFunctionSpec {
            name: "barrier".to_string(),
            description: "Wait until the test releases this call".to_string(),
            input_schema: json!({"type":"object", "properties":{}, "additionalProperties":false}),
            output_schema: None,
            defer_loading: false,
        })]),
        ..Default::default()
    }).await?.thread;
    let TurnStartResponse { turn } = app
        .request(|request_id| ClientRequest::TurnStart {
            request_id,
            params: TurnStartParams {
                thread_id: thread.id.clone(),
                input: vec![UserInput::Text {
                    text: "original request".to_string(),
                    text_elements: vec![],
                }],
                ..Default::default()
            },
        })
        .await?;
    let request = timeout(
        Duration::from_secs(/*secs*/ 60),
        app.read_stream_until_request_message(),
    )
    .await??;
    let ServerRequest::DynamicToolCall {
        request_id: tool_request_id,
        ..
    } = request
    else {
        panic!("expected the barrier tool request");
    };

    for client_id in ["keep-input", "recall-input"] {
        let _: TurnSteerResponse = app
            .request(|request_id| ClientRequest::TurnSteer {
                request_id,
                params: TurnSteerParams {
                    thread_id: thread.id.clone(),
                    expected_turn_id: turn.id.clone(),
                    client_user_message_id: Some(client_id.to_string()),
                    input: vec![UserInput::Text {
                        text: client_id.to_string(),
                        text_elements: vec![],
                    }],
                    responsesapi_client_metadata: None,
                    responsesapi_client_metadata_patch: None,
                    additional_context: None,
                },
            })
            .await?;
    }
    for (expected_turn_id, client_id, recalled) in [
        ("wrong-turn", "recall-input", false),
        (turn.id.as_str(), "missing-input", false),
        (turn.id.as_str(), "recall-input", true),
        (turn.id.as_str(), "recall-input", false),
    ] {
        let response: TurnRecallInputResponse = app
            .request(|request_id| ClientRequest::TurnRecallInput {
                request_id,
                params: TurnRecallInputParams {
                    thread_id: thread.id.clone(),
                    expected_turn_id: expected_turn_id.to_string(),
                    client_user_message_id: client_id.to_string(),
                },
            })
            .await?;
        assert_eq!(response, TurnRecallInputResponse { recalled });
    }
    let next = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_response_created("response-2"),
            responses::ev_assistant_message("answer", "Finished the original task"),
            responses::ev_completed("response-2"),
        ]),
    )
    .await;
    app.send_response(
        tool_request_id,
        serde_json::to_value(DynamicToolCallResponse {
            content_items: vec![],
            success: true,
        })?,
    )
    .await?;
    let completed = timeout(
        Duration::from_secs(/*secs*/ 60),
        app.read_stream_until_notification_message("turn/completed"),
    )
    .await??;
    let completed: TurnCompletedNotification = serde_json::from_value(
        completed
            .params
            .expect("turn/completed notification has params"),
    )?;
    assert_eq!(
        (completed.turn.id, completed.turn.status),
        (turn.id.clone(), TurnStatus::Completed)
    );
    first.single_request();
    let input = next.single_request().input();
    let text: Vec<&str> = input
        .iter()
        .filter(|item| item["role"] == "user")
        .filter_map(|item| item["content"].as_array())
        .flatten()
        .filter_map(|item| item["text"].as_str())
        .filter(|text| !text.starts_with("<environment_context>"))
        .collect();
    assert_eq!(text, vec!["original request", "keep-input"]);

    // Already consumed or completed input cannot be removed or replayed.
    let response: TurnRecallInputResponse = app
        .request(|request_id| ClientRequest::TurnRecallInput {
            request_id,
            params: TurnRecallInputParams {
                thread_id: thread.id,
                expected_turn_id: turn.id,
                client_user_message_id: "keep-input".to_string(),
            },
        })
        .await?;
    assert_eq!(response, TurnRecallInputResponse { recalled: false });
    Ok(())
}
