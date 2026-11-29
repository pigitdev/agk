use std::path::Path;

use agk::prelude::{Agenkit, ModelRef};
use agk::server::MockProvider;
use clap::Parser;

use super::*;

#[derive(Parser)]
struct TestArgs {
    #[command(flatten)]
    session: SessionOptions,
}

async fn tool_turn(dir: &Path) -> (Agent, String) {
    let transcript = dir.join("sessions");
    let builder = Agenkit::builder()
        .provider(MockProvider::new("local").on_prompt_tool(
            "write a fixture",
            "fs.write",
            json!({"path": "fixture.txt", "content": "approved fixture"}),
        ))
        .default_model(ModelRef::new("local/default"));
    let runner =
        FrameworkRunner::from_builder_with_repo_tools_and_session_root(builder, dir, &transcript)
            .unwrap();
    let mut options = AgentRunOptions {
        agent_id: "fixture".into(),
        model: "local/default".into(),
        system: String::new(),
        prompt: "write a fixture".into(),
        thread_id: None,
        max_steps_per_turn: 1,
        tool_ids: vec!["fs.write".into()],
    };
    let id = runner.create_session(&options).await.unwrap();
    options.thread_id = Some(id.clone());
    let mut agent = Agent {
        options: TestArgs::parse_from(["agk acp"]).session,
        initialized: true,
        sessions: HashMap::from([(
            id.clone(),
            Session {
                runner: runner.clone(),
                options: options.clone(),
            },
        )]),
        active: None,
        turn_sequence: 0,
    };
    let response = agent.prompt(
        json!(12),
        json!({"sessionId": id, "prompt": [{"type": "text", "text": options.prompt}]}),
    );
    assert!(response.is_none());
    (agent, id)
}

async fn next_permission(turn: &mut Turn) -> (Option<Value>, Value) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match turn.next().await {
                Update::Event(event) => {
                    turn.on_event(event);
                }
                Update::Permission(approval) => return turn.permission(approval),
                Update::Finished => panic!("turn ended before asking for permission"),
            }
        }
    })
    .await
    .unwrap()
}

async fn finish_turn(mut turn: Turn) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match turn.next().await {
                Update::Event(event) => {
                    turn.on_event(event);
                }
                Update::Permission(_) => panic!("unexpected second approval"),
                Update::Finished => return turn.finish().await,
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn allow_once_runs_the_correlated_tool() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let (mut agent, id) = tool_turn(&root).await;
    let turn = agent.active.as_mut().unwrap();
    let (_, request) = next_permission(turn).await;
    assert_eq!(request["method"], "session/request_permission");
    assert_eq!(request["params"]["sessionId"], id);
    assert_eq!(
        request["params"]["toolCall"]["rawInput"]["path"],
        "fixture.txt"
    );
    assert!(!root.join("fixture.txt").exists());
    turn.permission_result(
        request["id"].as_str().unwrap(),
        &json!({
            "result": {"outcome": {"outcome": "selected", "optionId": "allow-once"}}
        }),
    );
    let response = finish_turn(agent.active.take().unwrap()).await;
    assert_eq!(response["result"]["stopReason"], "max_turn_requests");
    assert_eq!(
        std::fs::read_to_string(root.join("fixture.txt")).unwrap(),
        "approved fixture"
    );
}

#[tokio::test]
async fn cancel_releases_the_writer_and_rejects_late_approval() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let (mut agent, id) = tool_turn(&root).await;
    let (_, permission) = next_permission(agent.active.as_mut().unwrap()).await;

    let other =
        FrameworkRunner::mock_for_project_with_session_root(&root, root.join("sessions")).unwrap();
    let mut other_turn = agent.sessions[&id].options.clone();
    other_turn.prompt = "another driver".into();
    let err = other.run_prompt(other_turn.clone()).await.unwrap_err();
    assert!(
        err.to_string().contains("already has an active turn"),
        "{err}"
    );

    agent
        .handle(
            Request {
                jsonrpc: "2.0".into(),
                id: None,
                method: "session/cancel".into(),
                params: json!({"sessionId": id}),
            },
            &mut tokio::io::sink(),
        )
        .await
        .unwrap();
    agent.active.as_mut().unwrap().permission_result(
        permission["id"].as_str().unwrap(),
        &json!({
            "result": {"outcome": {"outcome": "selected", "optionId": "allow-once"}}
        }),
    );
    let response = finish_turn(agent.active.take().unwrap()).await;
    assert_eq!(response["id"], 12);
    assert_eq!(response["result"]["stopReason"], "cancelled");
    assert!(!root.join("fixture.txt").exists());
    assert_eq!(other.run_prompt(other_turn).await.unwrap().thread_id, id);
}

#[tokio::test]
async fn closing_a_session_cancels_pending_approval_and_preserves_the_thread() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let (mut agent, session_id) = tool_turn(&root).await;
    let (_, permission) = next_permission(agent.active.as_mut().unwrap()).await;
    let session = agent.sessions[&session_id].runner.clone();

    assert!(
        agent
            .close_session(json!(31), &json!({"sessionId":session_id}))
            .is_none()
    );
    assert!(!agent.sessions.contains_key(&session_id));
    let mut turn = agent.active.take().unwrap();
    turn.permission_result(
        permission["id"].as_str().unwrap(),
        &json!({"result":{"outcome":{"outcome":"selected","optionId":"allow-once"}}}),
    );
    assert_eq!(turn.close_requests, vec![json!(31)]);
    assert_eq!(finish_turn(turn).await["result"]["stopReason"], "cancelled");
    assert!(!root.join("fixture.txt").exists());
    session.resume_session(&session_id).await.unwrap();
}
