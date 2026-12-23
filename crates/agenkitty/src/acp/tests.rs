use std::path::Path;

use crate::acp::turn;
use crate::settings::SessionSettings;
use agk::prelude::{Agenkit, ModelRef};
use agk::server::MockProvider;
use clap::Parser;

use super::*;

#[derive(Parser)]
struct TestArgs {
    #[command(flatten)]
    session: SessionOptions,
}

async fn tool_agent(dir: &Path) -> (Agent, String) {
    let transcript = dir.join("sessions");
    let builder = Agenkit::builder()
        .provider(
            MockProvider::new("local")
                .on_prompt_tool(
                    "write a fixture",
                    "fs.write",
                    json!({"path": "fixture.txt", "content": "approved fixture"}),
                )
                .on_prompt_tool(
                    "write the recipes",
                    "fs.write",
                    json!({
                        "path": ".agenkitty/recipes.toml",
                        "content": "[test]\ndefault = [\"echo 3 passed\"]\n",
                    }),
                )
                .on_prompt_tool("run the tests", "test", json!({"scope": "all"}))
                .on_prompt_tool("inspect cwd", "process.run", json!({"command":["pwd"]}))
                .on_prompt_tool(
                    "discard changes",
                    "process.run",
                    json!({"command":["git","reset","--hard","HEAD"]}),
                )
                .default_text("Fixture turn finished."),
        )
        .default_model(ModelRef::new("local/default"));
    let runner =
        FrameworkRunner::from_builder_with_repo_tools_and_session_root(builder, dir, &transcript)
            .unwrap()
            .with_session_settings(SessionSettings {
                recipe_trust: None,
                machines: None,
                registry: Default::default(),
                workspace: dir.to_path_buf(),
                models: vec!["local/default".into()],
                default_effort: None,
                thought_summaries: false,
                default_profile: agenkitty_core::ToolProfile::Configured,
                overrides: Default::default(),
            });
    let mut options = AgentRunOptions {
        agent_id: "fixture".into(),
        model: "local/default".into(),
        system: String::new(),
        prompt: "write a fixture".into(),
        thread_id: None,
        max_steps_per_turn: 1,
        tool_ids: if cfg!(unix) {
            vec!["fs.write".into(), "process.run".into(), "test".into()]
        } else {
            vec!["fs.write".into()]
        },
    };
    let id = runner.create_session(&options).await.unwrap();
    options.thread_id = Some(id.clone());
    let agent = Agent {
        options: TestArgs::parse_from(["snout acp", "--session-root", "sessions"]).session,
        initialized: true,
        sessions: HashMap::from([(
            id.clone(),
            Session {
                shutdown_wait: None,
                runner,
                options,
                configuration: None,
                approvals: Arc::default(),
                naming: Naming::default(),
            },
        )]),
        active: VecDeque::new(),
        opening: HashSet::new(),
        steering: false,
        usage_extension: false,
        turn_details: false,
        automatic_titles: false,
        turn_sequence: 0,
    };
    (agent, id)
}

async fn tool_turn(dir: &Path) -> (Agent, String) {
    let (mut agent, id) = tool_agent(dir).await;
    let response = agent.prompt(
        json!(12),
        json!({"sessionId": id, "prompt": [{"type": "text", "text": "write a fixture"}]}),
    );
    assert!(response.is_none());
    (agent, id)
}

async fn next_permission(turn: &mut Turn) -> (Option<Value>, Value) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match std::future::poll_fn(|cx| turn.poll_next(cx)).await {
                Update::Configuration(_) => continue,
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

async fn finish_turn(turn: Turn) -> Value {
    finish_with_updates(turn).await.1
}

async fn finish_with_updates(mut turn: Turn) -> (Vec<Value>, Value) {
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut updates = Vec::new();
        loop {
            match std::future::poll_fn(|cx| turn.poll_next(cx)).await {
                Update::Configuration(_) => continue,
                Update::Event(event) => {
                    updates.extend(turn.on_event(event));
                }
                Update::Permission(_) => panic!("unexpected second approval"),
                Update::Finished => return (updates, turn.finish().await),
            }
        }
    })
    .await
    .unwrap()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn auto_mode_runs_safe_commands_and_asks_before_destructive_git_over_acp() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let probe = agk_core::ToolCall::new("probe", "process.run", json!({"command":["pwd"]}));
    if crate::tools::process::auto_read_args(&root, &probe).is_none() {
        return;
    }
    let (mut agent, id) = tool_agent(&root).await;
    let change = agent
        .set_config_option(
            json!(1),
            json!({"sessionId":id,"configId":"tools","value":"auto"}),
        )
        .await;
    assert!(change["result"]["configOptions"].is_array(), "{change}");
    let prompt = |text| json!({"sessionId":id,"prompt":[{"type":"text","text":text}]});
    assert!(agent.prompt(json!(2), prompt("inspect cwd")).is_none());
    let (updates, _) = finish_with_updates(agent.active.pop_front().unwrap()).await;
    assert!(
        updates
            .iter()
            .any(|update| update["params"]["update"]["status"] == "completed"),
        "{updates:?}"
    );

    assert!(agent.prompt(json!(3), prompt("discard changes")).is_none());
    let turn = agent.active.front_mut().unwrap();
    let (_, request) = next_permission(turn).await;
    assert_eq!(
        request["params"]["toolCall"]["rawInput"]["command"],
        json!(["git", "reset", "--hard", "HEAD"])
    );
    assert!(turn.permission_result(
        request["id"].as_str().unwrap(),
        &json!({"result":{"outcome":{"outcome":"cancelled"}}}),
    ));
    finish_turn(agent.active.pop_front().unwrap()).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_allowed_recipe_edit_lets_its_tests_run_and_every_edit_asks() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".agenkitty")).unwrap();
    // Even a project that lets files be written freely asks about these.
    std::fs::write(
        root.join(".agenkitty/config.toml"),
        "[policy]\nwrite_mode = \"allow\"\n",
    )
    .unwrap();
    let state = tempfile::tempdir().unwrap();
    let (mut agent, id) = tool_agent(&root).await;
    let trust = crate::recipes::RecipeTrust::new(state.path().join("recipe-trust.json"));
    let session = agent.sessions.get_mut(&id).unwrap();
    session.runner = session.runner.clone().with_recipe_trust(trust);
    let prompt = |text| json!({"sessionId":id,"prompt":[{"type":"text","text":text}]});
    for request_id in [1, 2] {
        assert!(
            agent
                .prompt(json!(request_id), prompt("write the recipes"))
                .is_none()
        );
        let turn = agent.active.front_mut().unwrap();
        let (_, request) = next_permission(turn).await;
        let params = &request["params"];
        assert_eq!(
            params["toolCall"]["title"],
            "fs.write: recipe changes always ask"
        );
        assert_eq!(
            params["toolCall"]["content"][0]["type"], "diff",
            "{request}"
        );
        assert_eq!(
            params["options"].as_array().unwrap().len(),
            2,
            "no Always: {request}"
        );
        turn.permission_result(
            request["id"].as_str().unwrap(),
            &json!({"result":{"outcome":{"outcome":"selected","optionId":"allow-once"}}}),
        );
        finish_turn(agent.active.pop_front().unwrap()).await;
    }
    if !crate::tools::process::auto_runs_script("true") {
        return;
    }

    // What the person allowed runs, in Manual too.
    assert!(agent.prompt(json!(3), prompt("run the tests")).is_none());
    let (updates, _) = finish_with_updates(agent.active.pop_front().unwrap()).await;
    let report = updates
        .iter()
        .find_map(|update| {
            update["params"]["update"]["_meta"].get(agenkitty_core::recipes::TEST_REPORT_META)
        })
        .unwrap_or_else(|| panic!("a report: {updates:#?}"));
    assert_eq!(report["passed"], true);
    assert_eq!(report["runs"][0]["counts"], "3 passed");

    // A change from somewhere else asks, with every command shown.
    std::fs::write(
        root.join(".agenkitty/recipes.toml"),
        "[test]\ndefault = [\"false\"]\n",
    )
    .unwrap();
    assert!(agent.prompt(json!(4), prompt("run the tests")).is_none());
    let turn = agent.active.front_mut().unwrap();
    let (_, request) = next_permission(turn).await;
    let input = &request["params"]["toolCall"]["rawInput"];
    assert_eq!(input["commands"], json!(["false"]));
    turn.permission_result(
        request["id"].as_str().unwrap(),
        &json!({"result":{"outcome":{"outcome":"cancelled"}}}),
    );
    finish_turn(agent.active.pop_front().unwrap()).await;
}

#[tokio::test]
async fn allow_once_runs_the_correlated_tool() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    std::fs::write(root.join("fixture.txt"), "original fixture\n").unwrap();
    let (mut agent, id) = tool_turn(&root).await;
    let turn = agent.active.front_mut().unwrap();
    let (_, request) = next_permission(turn).await;
    assert_eq!(request["method"], "session/request_permission");
    assert_eq!(request["params"]["sessionId"], id);
    assert_eq!(
        request["params"]["toolCall"]["rawInput"]["path"],
        "fixture.txt"
    );
    let preview = &request["params"]["toolCall"]["content"][0];
    assert_eq!(preview["type"], "diff");
    assert_eq!(preview["oldText"], "original fixture\n");
    assert_eq!(preview["newText"], "approved fixture");
    assert_eq!(
        std::fs::read_to_string(root.join("fixture.txt")).unwrap(),
        "original fixture\n"
    );
    turn.permission_result(
        request["id"].as_str().unwrap(),
        &json!({
            "result": {"outcome": {"outcome": "selected", "optionId": "allow-once"}}
        }),
    );
    let response = finish_turn(agent.active.pop_front().unwrap()).await;
    assert_eq!(response["result"]["stopReason"], "max_turn_requests");
    assert_eq!(
        std::fs::read_to_string(root.join("fixture.txt")).unwrap(),
        "approved fixture"
    );
}

#[tokio::test]
async fn session_name_branch_and_export_survive_a_reopen() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let (mut agent, thread) = tool_agent(&root).await;
    assert!(agent.prompt(json!(1), json!({
        "sessionId":thread,"prompt":[{"type":"text","text":"Verify the session lifecycle"}]
    })).is_none());
    finish_turn(agent.active.pop_front().unwrap()).await;
    let runner = agent.sessions[&thread].runner.clone();
    let identity = runner.owned_session_identity(&thread).await.unwrap();
    assert_eq!(
        identity.display_title(),
        Some("Verify the session lifecycle")
    );

    let params = json!({"sessionId":thread,"title":"Named by the user"});
    let rename = agent.session_action(json!(2), &params, false).await;
    assert_eq!(rename["result"]["title"], "Named by the user");
    assert_eq!(
        runner
            .rename_session(&thread, "Late suggestion", true)
            .await
            .unwrap(),
        None
    );
    let list = agent.list_sessions(json!(3), json!({"cwd":root})).await;
    assert_eq!(list["result"]["sessions"][0]["title"], "Named by the user");
    let fork = agent
        .session_action(
            json!(4),
            &json!({"sessionId":thread,"title":"Alternative"}),
            true,
        )
        .await;
    let fork_id = fork["result"]["sessionId"].as_str().expect("fork succeeds");
    assert_ne!(fork_id, thread);
    assert_eq!(
        runner
            .owned_session_identity(fork_id)
            .await
            .unwrap()
            .display_title(),
        Some("Alternative")
    );
    assert_eq!(
        runner.session_replay(fork_id).await.unwrap().0[0].text(),
        "Verify the session lifecycle"
    );

    let request = json!({"sessionId":thread,"path":"conversation.md"});
    let export = agent.export_session(json!(5), &request).await;
    assert_eq!(export["result"]["path"], "conversation.md");
    let path = root.join("conversation.md");
    let markdown = std::fs::read_to_string(&path).unwrap();
    assert!(
        markdown.contains("# Named by the user")
            && markdown.contains("Verify the session lifecycle")
    );
    assert!(agent.export_session(json!(6), &request).await["error"].is_object());
    assert_eq!(std::fs::read_to_string(path).unwrap(), markdown);

    let managed = |action, target, title| {
        json!({
            "sessionId":thread, "targetSessionId":target, "action":action, "title":title
        })
    };
    let renamed = agent
        .manage_saved_session(json!(7), &managed("rename", fork_id, "Saved branch"))
        .await;
    assert_eq!(renamed["result"]["title"], "Saved branch");
    let still_open = agent
        .manage_saved_session(json!(8), &managed("delete", &thread, ""))
        .await;
    assert!(still_open["error"].is_object());
    let deleted = agent
        .manage_saved_session(json!(9), &managed("delete", fork_id, ""))
        .await;
    assert_eq!(deleted["result"]["sessionId"], fork_id);
    assert!(runner.session_replay(fork_id).await.is_err());
    let list = agent.list_sessions(json!(10), json!({"cwd":root})).await;
    assert_eq!(list["result"]["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(
        agent
            .manage_saved_session(json!(11), &managed("restore", fork_id, ""))
            .await["result"]["sessionId"],
        fork_id
    );
    assert_eq!(
        runner
            .owned_session_identity(fork_id)
            .await
            .unwrap()
            .title
            .as_deref(),
        Some("Saved branch")
    );
}

#[tokio::test]
async fn acp_remembers_an_exact_decision_across_turns_and_clears_it_on_mode_selection() {
    for (choice, written) in [("allow-always", true), ("reject-always", false)] {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let file = root.join("fixture.txt");
        let (mut agent, session_id) = tool_turn(&root).await;
        let turn = agent.active.front_mut().unwrap();
        let (_, request) = next_permission(turn).await;
        let options = request["params"]["options"].as_array().unwrap();
        assert_eq!(options.len(), 4);
        assert!(options.iter().any(|option| option["optionId"] == choice));
        assert!(turn.permission_result(
            request["id"].as_str().unwrap(),
            &json!({"result":{"outcome":{"outcome":"selected","optionId":choice}}}),
        ));
        finish_turn(agent.active.pop_front().unwrap()).await;
        assert_eq!(file.exists(), written);
        if written {
            std::fs::remove_file(&file).unwrap();
        }

        let prompt = json!({
            "sessionId":session_id,"prompt":[{"type":"text","text":"write a fixture"}]
        });
        assert!(agent.prompt(json!(13), prompt.clone()).is_none());
        finish_turn(agent.active.pop_front().unwrap()).await;
        assert_eq!(file.exists(), written);
        let reset = agent
            .set_config_option(
                json!(14),
                json!({"sessionId":session_id,"configId":"tools","value":"configured"}),
            )
            .await;
        assert!(reset["result"]["configOptions"].is_array(), "{reset}");
        assert!(agent.prompt(json!(15), prompt).is_none());
        let turn = agent.active.front_mut().unwrap();
        let (_, request) = next_permission(turn).await;
        assert!(turn.permission_result(
            request["id"].as_str().unwrap(),
            &json!({"result":{"outcome":{"outcome":"cancelled"}}}),
        ));
        finish_turn(agent.active.pop_front().unwrap()).await;
    }
}

#[tokio::test]
async fn replay_uses_the_live_invocation_ids_and_keeps_tool_events_in_turn_order() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    std::fs::write(root.join("fixture.txt"), "original fixture").unwrap();
    let (mut agent, session_id) = tool_agent(&root).await;
    agent
        .sessions
        .get_mut(&session_id)
        .unwrap()
        .options
        .max_steps_per_turn = 2;
    let mut ids = Vec::new();
    let mut recorded_diff = None;
    let mut recorded_error = None;
    for (id, choice) in [(12, "allow-once"), (13, "reject-once")] {
        assert!(agent.prompt(json!(id), json!({"sessionId":session_id,"prompt":[{"type":"text","text":"write a fixture"}]})).is_none());
        let turn = agent.active.front_mut().unwrap();
        let (_, permission) = next_permission(turn).await;
        let id = permission["params"]["toolCall"]["toolCallId"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(id.starts_with("agk-"));
        assert!(!ids.contains(&id));
        ids.push(id);
        turn.permission_result(
            permission["id"].as_str().unwrap(),
            &json!({
                "result":{"outcome":{"outcome":"selected","optionId":choice}}
            }),
        );
        let (live, terminal) = finish_with_updates(agent.active.pop_front().unwrap()).await;
        assert_eq!(terminal["result"]["stopReason"], "end_turn");
        let diff: Vec<_> = live
            .iter()
            .map(|frame| &frame["params"]["update"])
            .filter(|update| update["content"][0]["type"] == "diff")
            .collect();
        if choice == "allow-once" {
            assert_eq!(diff.len(), 1);
            assert_eq!(diff[0]["toolCallId"], ids[0]);
            assert_eq!(
                diff[0]["content"],
                json!([{"type":"diff","path":root.join("fixture.txt"),"oldText":"original fixture","newText":"approved fixture"}])
            );
            recorded_diff = Some(diff[0].clone());
        } else {
            assert!(diff.is_empty());
            let failed = live
                .iter()
                .map(|frame| &frame["params"]["update"])
                .find(|update| update["status"] == "failed")
                .unwrap();
            assert_eq!(failed["content"][0]["type"], "content");
            assert!(
                failed["content"][0]["content"]["text"]
                    .as_str()
                    .unwrap()
                    .contains("declined")
            );
            recorded_error = Some(failed.clone());
        }
    }

    let mut wire = Vec::new();
    agent
        .handle(
            Request {
                jsonrpc: "2.0".into(),
                id: Some(json!(14)),
                method: "session/load".into(),
                params: json!({"sessionId":session_id,"cwd":root}),
            },
            &mut wire,
        )
        .await
        .unwrap();
    let frames: Vec<Value> = String::from_utf8(wire)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames.last().unwrap()["id"], 14);
    let updates: Vec<_> = frames[..frames.len() - 1]
        .iter()
        .map(|frame| &frame["params"]["update"])
        .collect();
    assert_eq!(updates.len(), 9);
    assert_eq!(updates[3], &recorded_diff.unwrap());
    assert_eq!(updates[7], &recorded_error.unwrap());
    for (turn, first, response, status) in [(0, 0, 4, "completed"), (1, 5, 8, "failed")] {
        assert_eq!(updates[first]["sessionUpdate"], "user_message_chunk");
        assert_eq!(updates[first + 1]["toolCallId"], ids[turn]);
        assert_eq!(updates[first + 1]["status"], "in_progress");
        assert_eq!(updates[first + 2]["toolCallId"], ids[turn]);
        assert_eq!(updates[first + 2]["status"], status);
        assert_eq!(updates[response]["sessionUpdate"], "agent_message_chunk");
        assert_eq!(
            updates[response]["content"]["text"],
            "Fixture turn finished."
        );
    }
}

#[tokio::test]
async fn usage_updates_include_turn_and_session_totals_and_replay_the_latest_snapshot() {
    use agk::server::{Model, ModelRegistry};
    use agk_core::Usage;

    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let model = "local/usage-fixture";
    let registry = Arc::new(ModelRegistry::default());
    registry.register(Model::new(model, 16_384, 1_024)).unwrap();
    // The second response fills the window and triggers one compaction.
    let provider = MockProvider::new("local")
        .default_text("answer".repeat(6_666))
        .with_usage(Usage::new(10, 5).with_cache(6, 2));
    let builder = Agenkit::builder()
        .model_registry(registry)
        .provider(provider)
        .default_model(ModelRef::new(model));
    let runner = FrameworkRunner::from_builder_with_repo_tools_and_session_root(
        builder,
        &root,
        root.join("sessions"),
    )
    .unwrap()
    .with_session_settings(SessionSettings {
        recipe_trust: None,
        machines: None,
        registry: Default::default(),
        workspace: root.clone(),
        models: vec![model.to_owned()],
        default_effort: None,
        thought_summaries: false,
        default_profile: Default::default(),
        overrides: Default::default(),
    });
    let mut options = AgentRunOptions {
        agent_id: "fixture".into(),
        model: model.into(),
        system: String::new(),
        prompt: String::new(),
        thread_id: None,
        max_steps_per_turn: 3,
        tool_ids: vec![],
    };
    let id = runner.create_session(&options).await.unwrap();
    options.thread_id = Some(id.clone());
    let mut agent = Agent {
        options: TestArgs::parse_from([
            "snout acp",
            "--session-root",
            "sessions",
            "--model",
            model,
        ])
        .session,
        initialized: true,
        sessions: HashMap::from([(
            id.clone(),
            Session {
                shutdown_wait: None,
                runner,
                options,
                configuration: None,
                approvals: Arc::default(),
                naming: Naming::default(),
            },
        )]),
        active: VecDeque::new(),
        opening: HashSet::new(),
        turn_sequence: 0,
        steering: false,
        usage_extension: false,
        turn_details: false,
        automatic_titles: false,
    };
    let mut latest = None;
    for turn in 1..=2 {
        assert!(
            agent
                .prompt(
                    json!(turn),
                    json!({"sessionId":id,"prompt":[{"type":"text","text":"usage fixture"}]})
                )
                .is_none()
        );
        let (updates, terminal) = finish_with_updates(agent.active.pop_front().unwrap()).await;
        assert_eq!(terminal["result"]["stopReason"], "end_turn");
        // Snapshots sent during the turn carry the context but no turn record;
        // the one that ends the turn has both.
        let (live, updates): (Vec<_>, Vec<_>) = updates
            .into_iter()
            .filter(|frame| frame["params"]["update"]["sessionUpdate"] == "usage_update")
            .partition(|frame| {
                frame["params"]["update"]["_meta"][rpc::USAGE_CAPABILITY]
                    .get("last_turn")
                    .is_none()
            });
        assert!(
            live.iter()
                .all(|frame| frame["params"]["update"]["used"].as_u64().is_some())
        );
        assert_eq!(updates.len(), 1);
        let record = &updates[0]["params"]["update"];
        assert_eq!(record["size"], 16_384);
        assert!(record["used"].as_u64().unwrap() > 0);
        let usage = &record["_meta"][rpc::USAGE_CAPABILITY];
        let tokens = &usage["turns"];
        assert_eq!(tokens["input_tokens"], 10 * turn);
        assert_eq!(tokens["cache_read_tokens"], 6 * turn);
        assert_eq!(tokens["cache_creation_tokens"], 2 * turn);
        let per_call = json!(Usage::new(10, 5).with_cache(6, 2));
        let compaction = if turn == 2 {
            per_call.clone()
        } else {
            json!(Usage::default())
        };
        assert_eq!(usage["compaction"], compaction);
        assert_eq!(usage["last_turn"]["generation"], per_call);
        assert_eq!(usage["last_turn"]["compaction"], compaction);
        latest = updates.into_iter().next();
    }

    agent.sessions.clear();
    let mut wire = Vec::new();
    agent
        .handle(
            Request {
                jsonrpc: "2.0".into(),
                id: Some(json!(3)),
                method: "session/load".into(),
                params: json!({"sessionId":id,"cwd":root}),
            },
            &mut wire,
        )
        .await
        .unwrap();
    let frames: Vec<Value> = String::from_utf8(wire)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames.last().unwrap()["id"], 3);
    let usage: Vec<_> = frames
        .into_iter()
        .filter(|frame| frame["params"]["update"]["sessionUpdate"] == "usage_update")
        .collect();
    assert_eq!(usage, vec![latest.unwrap()]);
}

#[tokio::test]
async fn image_prompts_reach_vision_models_and_survive_a_switch_to_text() {
    use std::sync::Mutex;

    use agk::server::{BoxFuture, GenerateRequest, GenerateResponse, Provider, ProviderContext};
    use agk::server::{ModelInfo, ModelRegistry};
    use agk_core::{AgenkitResult, ContentPart};

    struct RecordingProvider(Arc<Mutex<Vec<GenerateRequest>>>);

    impl Provider for RecordingProvider {
        fn id(&self) -> &str {
            "local"
        }

        fn generate<'a>(
            &'a self,
            request: GenerateRequest,
            _context: &'a ProviderContext,
        ) -> BoxFuture<'a, AgenkitResult<GenerateResponse>> {
            self.0.lock().unwrap().push(request);
            Box::pin(async { Ok(GenerateResponse::text("fixture answer")) })
        }
    }

    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let vision = "local/vision-fixture";
    let text_model = "local/text-fixture";
    let registry = Arc::new(ModelRegistry::default());
    for (id, supports_vision) in [(vision, true), (text_model, false)] {
        registry
            .register(ModelInfo {
                vision: Some(supports_vision),
                context_window: Some(8_192),
                max_output: Some(1_024),
                ..ModelInfo::new(id)
            })
            .unwrap();
    }
    let requests = Arc::new(Mutex::new(Vec::new()));
    let builder = Agenkit::builder()
        .model_registry(registry.clone())
        .provider(RecordingProvider(requests.clone()))
        .default_model(ModelRef::new(vision));
    let runner = FrameworkRunner::from_builder_with_repo_tools_and_session_root(
        builder,
        &root,
        root.join("sessions"),
    )
    .unwrap()
    .with_session_settings(SessionSettings {
        recipe_trust: None,
        machines: None,
        registry: Default::default(),
        workspace: root.clone(),
        models: vec![vision.into(), text_model.into()],
        default_effort: None,
        thought_summaries: false,
        default_profile: Default::default(),
        overrides: Default::default(),
    });
    let mut options = AgentRunOptions {
        agent_id: "fixture".into(),
        model: vision.into(),
        system: String::new(),
        prompt: String::new(),
        thread_id: None,
        max_steps_per_turn: 3,
        tool_ids: vec![],
    };
    let id = runner.create_session(&options).await.unwrap();
    options.thread_id = Some(id.clone());
    let mut agent = Agent {
        options: TestArgs::parse_from([
            "snout acp",
            "--session-root",
            "sessions",
            "--model",
            vision,
            "--allow-model",
            text_model,
        ])
        .session
        .with_model_registry(registry),
        initialized: false,
        sessions: HashMap::from([(
            id.clone(),
            Session {
                shutdown_wait: None,
                runner,
                options,
                configuration: None,
                approvals: Arc::default(),
                naming: Naming::default(),
            },
        )]),
        active: VecDeque::new(),
        opening: HashSet::new(),
        turn_sequence: 0,
        steering: false,
        usage_extension: false,
        turn_details: false,
        automatic_titles: false,
    };
    let initialization = agent.initialize(json!(0), &json!({"protocolVersion":1}));
    assert_eq!(
        initialization["result"]["agentCapabilities"]["promptCapabilities"]["image"],
        true
    );

    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a2+kAAAAASUVORK5CYII=";
    let image = json!({"type":"image","mimeType":"image/png","data":PNG});
    let examine = json!({"type":"text","text":"inspect this pixel"});
    let send = |prompt: Vec<Value>| json!({"sessionId":id,"prompt":prompt});
    let mut wrong_mime = image.clone();
    wrong_mime["mimeType"] = json!("image/jpeg");
    assert_eq!(
        agent.prompt(json!(1), send(vec![wrong_mime])).unwrap()["error"]["code"],
        -32602
    );
    assert!(
        agent
            .prompt(json!(2), send(vec![examine, image.clone()]))
            .is_none()
    );
    assert_eq!(
        finish_turn(agent.active.pop_front().unwrap()).await["result"]["stopReason"],
        "end_turn"
    );
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let parts = &requests[0].messages.last().unwrap().content.parts;
        assert_eq!(parts[0].as_text(), Some("inspect this pixel"));
        let ContentPart::Media(media) = &parts[1] else {
            panic!("provider did not receive the image")
        };
        assert_eq!(media.media_type, "image/png");
        assert_eq!(media.data_base64.as_deref(), Some(PNG));
        assert!(media.url.is_none());
    }

    assert!(
        agent
            .set_config_option(
                json!(3),
                json!({"sessionId":id,"configId":"model","value":text_model})
            )
            .await["result"]
            .is_object()
    );
    let rejected = json!({"type":"text","text":"this turn should never be stored"});
    assert!(
        agent
            .prompt(json!(4), send(vec![rejected, image.clone()]))
            .is_none()
    );
    assert_eq!(
        finish_turn(agent.active.pop_front().unwrap()).await["error"]["code"],
        -32602
    );
    let follow_up = json!({"type":"text","text":"follow up by text"});
    assert!(agent.prompt(json!(5), send(vec![follow_up])).is_none());
    assert_eq!(
        finish_turn(agent.active.pop_front().unwrap()).await["result"]["stopReason"],
        "end_turn"
    );
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].model.as_str(), text_model);
        let parts: Vec<_> = requests[1]
            .messages
            .iter()
            .flat_map(|m| &m.content.parts)
            .collect();
        assert!(
            parts
                .iter()
                .all(|part| !matches!(part, ContentPart::Media(_)))
        );
        assert!(
            parts
                .iter()
                .any(|part| part.as_text() == Some("[Image from an earlier turn]"))
        );
    }

    agent.sessions.clear();
    let mut wire = Vec::new();
    agent
        .handle(
            Request {
                jsonrpc: "2.0".into(),
                id: Some(json!(6)),
                method: "session/load".into(),
                params: json!({"sessionId":id,"cwd":root}),
            },
            &mut wire,
        )
        .await
        .unwrap();
    let wire = String::from_utf8(wire).unwrap();
    let blocks: Vec<_> = wire
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|frame| frame["params"]["update"]["sessionUpdate"] == "user_message_chunk")
        .map(|frame| frame["params"]["update"]["content"].clone())
        .collect();
    assert_eq!(
        blocks,
        vec![
            json!({"type":"text","text":"inspect this pixel"}),
            image,
            json!({"type":"text","text":"follow up by text"})
        ]
    );
}

#[tokio::test]
async fn cancel_releases_the_writer_and_rejects_late_approval() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let (mut agent, id) = tool_turn(&root).await;
    let (_, permission) = next_permission(agent.active.front_mut().unwrap()).await;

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
    agent.active.front_mut().unwrap().permission_result(
        permission["id"].as_str().unwrap(),
        &json!({
            "result": {"outcome": {"outcome": "selected", "optionId": "allow-once"}}
        }),
    );
    let response = finish_turn(agent.active.pop_front().unwrap()).await;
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
    let (_, permission) = next_permission(agent.active.front_mut().unwrap()).await;
    let session = agent.sessions[&session_id].runner.clone();

    assert!(
        agent
            .close_session(json!(31), &json!({"sessionId":session_id}))
            .await
            .is_none()
    );
    assert!(!agent.sessions.contains_key(&session_id));
    let mut turn = agent.active.pop_front().unwrap();
    turn.permission_result(
        permission["id"].as_str().unwrap(),
        &json!({"result":{"outcome":{"outcome":"selected","optionId":"allow-once"}}}),
    );
    assert_eq!(turn.close_requests, vec![json!(31)]);
    assert_eq!(finish_turn(turn).await["result"]["stopReason"], "cancelled");
    assert!(!root.join("fixture.txt").exists());
    session.resume_session(&session_id).await.unwrap();
}

#[tokio::test]
async fn a_waiting_approval_does_not_block_other_sessions_and_steering_is_confirmed() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let (mut agent, first_id) = tool_agent(&root).await;
    agent.initialized = false;
    agent
        .sessions
        .get_mut(&first_id)
        .unwrap()
        .options
        .max_steps_per_turn = 2;
    let runner =
        FrameworkRunner::mock_for_project_with_session_root(&root, root.join("sessions")).unwrap();
    let mut options = agent.sessions[&first_id].options.clone();
    options.tool_ids.clear();
    let second_id = runner.create_session(&options).await.unwrap();
    options.thread_id = Some(second_id.clone());
    agent.sessions.insert(
        second_id.clone(),
        Session {
            shutdown_wait: None,
            runner,
            options,
            configuration: None,
            approvals: Arc::default(),
            naming: Naming::default(),
        },
    );

    let (client, server) = tokio::io::duplex(16_384);
    let (input, output) = tokio::io::split(server);
    let server = tokio::spawn(serve(BufReader::new(input), output, agent));
    let (client_reader, mut writer) = tokio::io::split(client);
    let mut reader = BufReader::new(client_reader);
    async fn receive(reader: &mut (impl AsyncBufRead + Unpin)) -> Value {
        let mut frame = Vec::new();
        assert!(
            tokio::time::timeout(Duration::from_secs(5), rpc::read_frame(reader, &mut frame))
                .await
                .unwrap()
                .unwrap()
        );
        serde_json::from_slice(&frame).unwrap()
    }
    fn request(id: u32, method: &str, params: Value) -> Value {
        json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
    }

    write_frame(
        &mut writer,
        &request(
            1,
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities":{"_meta":{(STEER_CAPABILITY):true}}
            }),
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        receive(&mut reader).await["result"]["agentCapabilities"]["_meta"][STEER_CAPABILITY],
        true
    );
    let first = json!({"sessionId":first_id,"prompt":[{"type":"text","text":"write a fixture"}]});
    write_frame(&mut writer, &request(2, "session/prompt", first.clone()))
        .await
        .unwrap();
    let permission = loop {
        let frame = receive(&mut reader).await;
        if frame["method"] == "session/request_permission" {
            break frame;
        }
        assert_eq!(frame["params"]["sessionId"], first_id);
    };
    write_frame(&mut writer, &request(3, "session/prompt", first))
        .await
        .unwrap();
    assert_eq!(receive(&mut reader).await["error"]["code"], -32010);
    write_frame(
        &mut writer,
        &request(
            4,
            "session/prompt",
            json!({
                "sessionId":second_id,"prompt":[{"type":"text","text":"independent turn"}]
            }),
        ),
    )
    .await
    .unwrap();
    loop {
        let frame = receive(&mut reader).await;
        if frame["id"] == 4 {
            assert_eq!(frame["result"]["stopReason"], "end_turn");
            break;
        }
        assert_eq!(frame["params"]["sessionId"], second_id);
    }
    assert!(!root.join("fixture.txt").exists());

    write_frame(
        &mut writer,
        &request(
            5,
            STEER_REQUEST,
            json!({"sessionId":first_id,"text":"Include a summary"}),
        ),
    )
    .await
    .unwrap();
    let steer = receive(&mut reader).await;
    assert_eq!(steer["id"], 5);
    let steer_id = steer["result"]["steerId"].as_u64().unwrap();
    write_frame(
        &mut writer,
        &success(
            permission["id"].clone(),
            json!({
                "outcome":{"outcome":"selected","optionId":"allow-once"}
            }),
        ),
    )
    .await
    .unwrap();
    let mut confirmed = false;
    loop {
        let frame = receive(&mut reader).await;
        if frame["id"] == 2 {
            assert_eq!(frame["result"]["stopReason"], "end_turn");
            break;
        }
        assert_eq!(frame["params"]["sessionId"], first_id);
        if frame["method"] == turn::STEER_NOTIFICATION {
            assert!(!confirmed);
            assert_eq!(frame["params"]["steerId"], steer_id);
            assert_eq!(frame["params"]["text"], "Include a summary");
            confirmed = true;
        }
    }
    assert!(confirmed);
    assert_eq!(
        std::fs::read_to_string(root.join("fixture.txt")).unwrap(),
        "approved fixture"
    );
    drop(writer);
    drop(reader);
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn plan_draft_rpc_writes_plan_and_script_without_running_anything() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sessions = root.join("sessions");
    let drafted_reply = r#"```markdown
---
plan: acp-plan
state: planning
coordinator:
  model: local/default
  effort: medium
workers:
  models: [local/*]
  effort: high
at_once: 2
answers: not-critical
---

# ACP Plan

## Goal
Verify plan drafting over ACP.

## Tasks

### A · its tasks run at once
- [ ] 1 Inspect repository
```

```js
await group("A", [task(1, "local/default", "low")])
```"#;
    let builder = Agenkit::builder()
        .provider(MockProvider::new("local").default_text(drafted_reply))
        .default_model(ModelRef::new("local/default"));
    let runner =
        FrameworkRunner::from_builder_with_repo_tools_and_session_root(builder, root, &sessions)
            .unwrap()
            .with_session_settings(SessionSettings {
                recipe_trust: None,
                machines: None,
                registry: Default::default(),
                workspace: root.to_path_buf(),
                models: vec!["local/default".into()],
                default_effort: None,
                thought_summaries: false,
                default_profile: agenkitty_core::ToolProfile::Configured,
                overrides: Default::default(),
            });
    let mut options = AgentRunOptions {
        agent_id: "fixture".into(),
        model: "local/default".into(),
        system: String::new(),
        prompt: String::new(),
        thread_id: None,
        max_steps_per_turn: 0,
        tool_ids: vec!["fs.read".into()],
    };
    let session_id = runner.create_session(&options).await.unwrap();
    options.thread_id = Some(session_id.clone());
    let agent = Agent {
        options: TestArgs::parse_from(["snout acp", "--session-root", "sessions"]).session,
        initialized: true,
        sessions: HashMap::from([(
            session_id.clone(),
            Session {
                shutdown_wait: None,
                runner,
                options,
                configuration: None,
                approvals: Arc::default(),
                naming: Naming::default(),
            },
        )]),
        active: VecDeque::new(),
        opening: HashSet::new(),
        steering: false,
        usage_extension: false,
        turn_details: false,
        automatic_titles: false,
        turn_sequence: 0,
    };

    let (client, server_io) = tokio::io::duplex(65536);
    let (server_in, server_out) = tokio::io::split(server_io);
    let server = tokio::spawn(serve(BufReader::new(server_in), server_out, agent));
    let (client_in, mut writer) = tokio::io::split(client);
    let mut reader = BufReader::new(client_in);

    write_frame(
        &mut writer,
        &json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": PLAN_DRAFT_REQUEST,
            "params": {"sessionId": session_id, "prompt": "Draft an ACP plan"}
        }),
    )
    .await
    .unwrap();
    let mut frame = Vec::new();
    assert!(
        tokio::time::timeout(
            Duration::from_secs(5),
            rpc::read_frame(&mut reader, &mut frame),
        )
        .await
        .unwrap()
        .unwrap()
    );
    let response: Value = serde_json::from_slice(&frame).unwrap();
    assert_eq!(response["id"], 9);
    assert_eq!(response["result"]["state"], "drafting");
    let draft = response["result"]["draftId"].clone();

    // The draft runs on its own and tells how it went.
    let status = loop {
        frame.clear();
        assert!(
            tokio::time::timeout(
                Duration::from_secs(5),
                rpc::read_frame(&mut reader, &mut frame),
            )
            .await
            .unwrap()
            .unwrap()
        );
        let message: Value = serde_json::from_slice(&frame).unwrap();
        assert_eq!(
            message["method"],
            agenkitty_core::plan::PLAN_DRAFT_STATUS_EVENT
        );
        assert_eq!(message["params"]["draftId"], draft);
        if message["params"]["state"] == "drafted" {
            break message["params"].clone();
        }
        assert_eq!(message["params"]["state"], "drafting");
    };
    assert_eq!(status["sessionId"], session_id.as_str());
    assert_eq!(status["result"]["slug"], "acp-plan");
    assert_eq!(status["result"]["title"], "ACP Plan");
    assert_eq!(status["result"]["taskCount"], 1);
    assert_eq!(status["result"]["groupCount"], 1);
    assert!(root.join(".agenkitty/plans/acp-plan.md").exists());
    assert!(root.join(".agenkitty/plans/acp-plan.js").exists());

    drop(writer);
    drop(reader);
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_goal_carries_the_turn_on_until_it_holds_then_clears_and_replays() {
    use agk_core::stream::{SESSION_GOAL_EVENT, SESSION_GOAL_META};

    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    // The checker finds the goal unmet once, then met. Rules match in
    // order, and only the checker's prompt quotes the follow-up as a line
    // of the conversation.
    let provider = MockProvider::new("local")
        .on_prompt_structured(
            "User: The goal isn't met yet",
            json!({"verdict":"met","reason":"notes.txt is there","next":""}),
        )
        .on_prompt_structured(
            "Conversation:",
            json!({"verdict":"not_yet","reason":"No file yet","next":"Write notes.txt."}),
        )
        .default_text("Wrote it.");
    let builder = Agenkit::builder()
        .provider(provider)
        .default_model(ModelRef::new("local/default"));
    let runner = FrameworkRunner::from_builder_with_repo_tools_and_session_root(
        builder,
        &root,
        root.join("sessions"),
    )
    .unwrap()
    .with_session_settings(SessionSettings {
        recipe_trust: None,
        machines: None,
        registry: Default::default(),
        workspace: root.clone(),
        models: vec!["local/default".into()],
        default_effort: None,
        thought_summaries: false,
        default_profile: Default::default(),
        overrides: Default::default(),
    });
    let mut options = AgentRunOptions {
        agent_id: "fixture".into(),
        model: "local/default".into(),
        system: String::new(),
        prompt: String::new(),
        thread_id: None,
        max_steps_per_turn: 0,
        tool_ids: vec![],
    };
    let id = runner.create_session(&options).await.unwrap();
    options.thread_id = Some(id.clone());
    let mut agent = Agent {
        options: TestArgs::parse_from(["snout acp", "--session-root", "sessions"]).session,
        initialized: true,
        sessions: HashMap::from([(
            id.clone(),
            Session {
                shutdown_wait: None,
                runner,
                options,
                configuration: None,
                approvals: Arc::default(),
                naming: Naming::default(),
            },
        )]),
        active: VecDeque::new(),
        opening: HashSet::new(),
        turn_sequence: 0,
        steering: false,
        usage_extension: false,
        turn_details: false,
        automatic_titles: false,
    };

    let set = agent
        .set_config_option(
            json!(1),
            json!({"sessionId":id,"configId":"goal","value":"  notes.txt exists "}),
        )
        .await;
    assert_eq!(
        set["result"]["_meta"][SESSION_GOAL_META],
        "notes.txt exists"
    );

    assert!(
        agent
            .prompt(
                json!(2),
                json!({"sessionId":id,"prompt":[{"type":"text","text":"write notes"}]})
            )
            .is_none()
    );
    let (updates, terminal) = finish_with_updates(agent.active.pop_front().unwrap()).await;
    assert_eq!(terminal["result"]["stopReason"], "end_turn");
    let checks: Vec<_> = updates
        .iter()
        .filter(|frame| frame["method"] == SESSION_GOAL_EVENT)
        .map(|frame| {
            (
                frame["params"]["verdict"].as_str().unwrap().to_owned(),
                frame["params"]["reason"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        checks,
        [
            ("not_yet".to_owned(), "No file yet".to_owned()),
            ("met".to_owned(), "notes.txt is there".to_owned())
        ]
    );
    let runner = agent.sessions[&id].runner.clone();
    assert_eq!(
        runner.session_goal(&id).await.unwrap(),
        None,
        "a goal that holds is done with"
    );

    agent.sessions.clear();
    let mut wire = Vec::new();
    agent
        .handle(
            Request {
                jsonrpc: "2.0".into(),
                id: Some(json!(3)),
                method: "session/load".into(),
                params: json!({"sessionId":id,"cwd":root}),
            },
            &mut wire,
        )
        .await
        .unwrap();
    let frames: Vec<Value> = String::from_utf8(wire)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let replayed: Vec<_> = frames
        .iter()
        .filter(|frame| frame["method"] == SESSION_GOAL_EVENT)
        .map(|frame| frame["params"]["verdict"].clone())
        .collect();
    assert_eq!(replayed, [json!("not_yet"), json!("met")]);
    let prompts: Vec<_> = frames
        .iter()
        .filter(|frame| frame["params"]["update"]["sessionUpdate"] == "user_message_chunk")
        .map(|frame| frame["params"]["update"]["content"]["text"].clone())
        .collect();
    assert_eq!(
        prompts,
        [json!("write notes")],
        "the follow-up isn't a prompt"
    );
    let loaded = frames.last().unwrap();
    assert_eq!(loaded["id"], 3);
    assert!(loaded["result"]["_meta"].get(SESSION_GOAL_META).is_none());
}

#[tokio::test]
async fn a_plan_from_elsewhere_waits_for_trust_and_only_its_own_agents_are_read() {
    use agenkitty_core::plan::{
        PLAN_RUN_REQUEST, PLAN_RUN_TRANSCRIPT_REQUEST, PLAN_TRUST_REQUEST, PLAN_UNTRUSTED_ERROR,
        PLANS_DIR,
    };

    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let plans = root.join(PLANS_DIR);
    std::fs::create_dir_all(&plans).unwrap();
    std::fs::write(
        plans.join("fetched.md"),
        "---\nplan: fetched\nstate: planning\ncoordinator:\n  model: local/default\n  effort: low\nworkers:\n  models: [local/*]\n  effort: low\nat_once: 1\nanswers: all\n---\n\n# Fetched\n\n## Goal\nCame with a branch.\n\n## Tasks\n\n### A · first\n- [ ] 1 Do it\n  Done when it is done.\n",
    )
    .unwrap();
    std::fs::write(
        plans.join("fetched.js"),
        "await group(\"A\", [task(1, \"local/default\", \"low\")])\n",
    )
    .unwrap();
    let (mut agent, id) = tool_agent(&root).await;

    let ask = |method: &str, params: Value| Request {
        jsonrpc: "2.0".into(),
        id: Some(json!(1)),
        method: method.into(),
        params,
    };
    let answer = |wire: Vec<u8>| -> Value {
        serde_json::from_str(String::from_utf8(wire).unwrap().lines().last().unwrap()).unwrap()
    };

    let mut wire = Vec::new();
    agent
        .handle(
            ask(
                PLAN_TRUST_REQUEST,
                json!({"sessionId": id, "slug": "fetched"}),
            ),
            &mut wire,
        )
        .await
        .unwrap();
    assert_eq!(answer(wire)["result"]["trusted"], false);

    let mut wire = Vec::new();
    agent
        .handle(
            ask(
                PLAN_RUN_REQUEST,
                json!({"sessionId": id, "slug": "fetched"}),
            ),
            &mut wire,
        )
        .await
        .unwrap();
    let refused = answer(wire);
    assert_eq!(refused["error"]["code"], PLAN_UNTRUSTED_ERROR, "{refused}");
    assert!(!plans.join("fetched.log.jsonl").exists(), "nothing ran");

    // A thread the run doesn't report isn't read, even the session's own.
    let mut wire = Vec::new();
    agent
        .handle(
            ask(
                PLAN_RUN_TRANSCRIPT_REQUEST,
                json!({"sessionId": id, "slug": "fetched", "thread": id}),
            ),
            &mut wire,
        )
        .await
        .unwrap();
    assert!(answer(wire)["error"].is_object());
}

#[tokio::test]
async fn stop_needs_a_running_plan_and_delete_takes_a_plans_files() {
    use agenkitty_core::plan::{PLAN_DELETE_REQUEST, PLAN_RUN_STOP_REQUEST, PLANS_DIR};

    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let plans = root.join(PLANS_DIR);
    std::fs::create_dir_all(&plans).unwrap();
    for file in ["gone.md", "gone.js", "gone.log.jsonl"] {
        std::fs::write(plans.join(file), "").unwrap();
    }
    std::fs::write(plans.join("other.md"), "").unwrap();
    let (mut agent, id) = tool_agent(&root).await;
    let mut ask = async |method: &str, slug: &str| -> Value {
        let mut wire = Vec::new();
        agent
            .handle(
                Request {
                    jsonrpc: "2.0".into(),
                    id: Some(json!(1)),
                    method: method.into(),
                    params: json!({"sessionId": id, "slug": slug}),
                },
                &mut wire,
            )
            .await
            .unwrap();
        serde_json::from_str(String::from_utf8(wire).unwrap().lines().last().unwrap()).unwrap()
    };

    let stopped = ask(PLAN_RUN_STOP_REQUEST, "gone").await;
    assert_eq!(stopped["error"]["message"], "That plan isn't running");

    // A name that isn't a plan's never reaches the files.
    let refused = ask(PLAN_DELETE_REQUEST, "../other").await;
    assert_eq!(refused["error"]["message"], "A plan name is required");

    let deleted = ask(PLAN_DELETE_REQUEST, "gone").await;
    assert_eq!(deleted["result"]["kept"], json!([]), "{deleted}");
    let left: Vec<_> = std::fs::read_dir(&plans)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(left, ["other.md"]);

    let again = ask(PLAN_DELETE_REQUEST, "gone").await;
    assert_eq!(again["error"]["message"], "There is no plan by that name");
}

#[tokio::test]
async fn a_plan_carries_the_session_goal_and_takes_it_when_it_ends() {
    use agenkitty_core::plan::{PLAN_DELETE_REQUEST, PLAN_RUN_REQUEST, PLANS_DIR};
    use agk_core::stream::{SESSION_GOAL_EVENT, SESSION_GOAL_META, SESSION_GOAL_OWNER_META};

    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let plans = root.join(PLANS_DIR);
    std::fs::create_dir_all(&plans).unwrap();
    std::fs::write(
        plans.join("big.md"),
        "---\nplan: big\nstate: planning\ncoordinator:\n  model: local/default\n  effort: low\nworkers:\n  models: [local/*]\n  effort: low\nat_once: 1\nanswers: all\n---\n\n# Big\n\n## Goal\nEvery crate builds.\n\n## Tasks\n\n### A · first\n- [ ] 1 Do it\n  Done when it is done.\n",
    )
    .unwrap();
    let (mut agent, id) = tool_agent(&root).await;
    let runner = agent.sessions[&id].runner.clone();
    let set_goal = async |agent: &mut Agent, goal: &str| {
        agent
            .set_config_option(
                json!(1),
                json!({"sessionId": id, "configId": "goal", "value": goal}),
            )
            .await
    };

    // A goal held here keeps a plan with its own goal from starting.
    set_goal(&mut agent, "notes.txt exists").await;
    let mut wire = Vec::new();
    agent
        .handle(
            Request {
                jsonrpc: "2.0".into(),
                id: Some(json!(2)),
                method: PLAN_RUN_REQUEST.into(),
                params: json!({"sessionId": id, "slug": "big", "trust": true}),
            },
            &mut wire,
        )
        .await
        .unwrap();
    let refused: Value =
        serde_json::from_str(String::from_utf8(wire).unwrap().lines().last().unwrap()).unwrap();
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("holds a goal of its own"),
        "{refused}"
    );
    assert!(!plans.join("big.log.jsonl").exists(), "nothing ran");
    set_goal(&mut agent, "").await;

    // The plan carries it: the session's turns are free of it, and a new
    // goal waits until it is cleared.
    runner
        .hand_goal_to_plan(&id, "Every crate builds.", "big")
        .await
        .unwrap();
    let refused = set_goal(&mut agent, "something else").await;
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("The goal is on the plan big"),
        "{refused}"
    );
    assert_eq!(
        runner.session_goal(&id).await.unwrap().as_deref(),
        Some("Every crate builds.")
    );
    assert_eq!(
        runner.session_goal_owner(&id).await.unwrap().as_deref(),
        Some("big")
    );

    // A plan paused keeps it; one stopped takes it, and says so.
    let mut status = crate::plan::run::idle_status(&root, "big")
        .ok()
        .flatten()
        .unwrap_or_else(|| {
            serde_json::from_value(json!({
                "slug": "big", "title": "Big", "workspace": root, "state": "paused",
                "step": 0, "steps": [], "tasks": [], "cards": []
            }))
            .unwrap()
        });
    status.slug = "big".into();
    status.title = "Big".into();
    status.workspace = root.display().to_string();
    status.state = RunState::Paused;
    assert!(agent.plan_ended(&status).await.is_empty());
    status.state = RunState::Stopped;
    let frames = agent.plan_ended(&status).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(frames[0]["method"], SESSION_GOAL_EVENT);
    assert_eq!(frames[0]["params"]["verdict"], "cleared");
    assert_eq!(frames[0]["params"]["plan"], "big");
    assert_eq!(runner.session_goal(&id).await.unwrap(), None);
    assert!(
        agent.plan_ended(&status).await.is_empty(),
        "a plan that no longer carries the goal leaves it be"
    );

    // Done means met; deleting the plan takes the goal too.
    runner
        .hand_goal_to_plan(&id, "Every crate builds.", "big")
        .await
        .unwrap();
    status.state = RunState::Done;
    let frames = agent.plan_ended(&status).await;
    assert_eq!(frames[0]["params"]["verdict"], "met");
    assert_eq!(frames[0]["params"]["title"], "Big");
    runner
        .hand_goal_to_plan(&id, "Every crate builds.", "big")
        .await
        .unwrap();
    let mut wire = Vec::new();
    agent
        .handle(
            Request {
                jsonrpc: "2.0".into(),
                id: Some(json!(3)),
                method: PLAN_DELETE_REQUEST.into(),
                params: json!({"sessionId": id, "slug": "big"}),
            },
            &mut wire,
        )
        .await
        .unwrap();
    assert_eq!(runner.session_goal(&id).await.unwrap(), None);
    assert_eq!(runner.session_goal_owner(&id).await.unwrap(), None);

    // Clearing a goal a plan carries clears it from the session (and stops
    // the plan when it runs).
    runner
        .hand_goal_to_plan(&id, "Every crate builds.", "gone")
        .await
        .unwrap();
    let cleared = set_goal(&mut agent, "").await;
    assert!(
        cleared["result"]["_meta"][SESSION_GOAL_META].is_null(),
        "{cleared}"
    );
    assert_eq!(runner.session_goal_owner(&id).await.unwrap(), None);

    // A goal set here says the session owns it.
    let set = set_goal(&mut agent, "notes.txt exists").await;
    assert_eq!(
        set["result"]["_meta"][SESSION_GOAL_META],
        "notes.txt exists"
    );
    assert_eq!(set["result"]["_meta"][SESSION_GOAL_OWNER_META], "session");
}

/// An agent whose model drafts `plan` with `plan.write` when asked to plan,
/// and tries to write a file when asked to.
async fn planning_agent(dir: &Path, plan: &str, script: &str) -> (Agent, String) {
    let provider = MockProvider::new("local")
        .on_prompt_tool(
            "plan the jitter",
            agenkitty_core::plan::PLAN_WRITE_TOOL,
            json!({"plan": plan, "script": script}),
        )
        .on_prompt_tool(
            "write a fixture",
            "fs.write",
            json!({"path": "fixture.txt", "content": "written while planning"}),
        )
        .default_text("Drafted.");
    agent_on(dir, &dir.join("sessions"), provider, Default::default()).await
}

/// An agent with one session in `dir`, its sessions kept in `sessions`,
/// answered by `provider`, and plans that start on their own within
/// `defaults`.
async fn agent_on(
    dir: &Path,
    sessions: &Path,
    provider: MockProvider,
    defaults: agenkitty_core::config::PlanConfigSection,
) -> (Agent, String) {
    let builder = Agenkit::builder()
        .provider(provider)
        .default_model(ModelRef::new("local/default"));
    let runner =
        FrameworkRunner::from_builder_with_repo_tools_and_session_root(builder, dir, sessions)
            .unwrap()
            .with_plan_defaults(defaults)
            .with_session_settings(SessionSettings {
                recipe_trust: None,
                machines: None,
                registry: Default::default(),
                workspace: dir.to_path_buf(),
                models: vec!["local/default".into()],
                default_effort: None,
                thought_summaries: false,
                default_profile: agenkitty_core::ToolProfile::Auto,
                overrides: Default::default(),
            });
    let mut options = AgentRunOptions {
        agent_id: "fixture".into(),
        model: "local/default".into(),
        system: String::new(),
        prompt: String::new(),
        thread_id: None,
        max_steps_per_turn: 0,
        tool_ids: vec!["fs.read".into(), "fs.write".into()],
    };
    let id = runner.create_session(&options).await.unwrap();
    options.thread_id = Some(id.clone());
    let agent = Agent {
        options: TestArgs::parse_from(["snout acp", "--session-root", "sessions"]).session,
        initialized: true,
        sessions: HashMap::from([(
            id.clone(),
            Session {
                shutdown_wait: None,
                runner,
                options,
                configuration: None,
                approvals: Arc::default(),
                naming: Naming::default(),
            },
        )]),
        active: VecDeque::new(),
        opening: HashSet::new(),
        steering: false,
        usage_extension: false,
        turn_details: false,
        automatic_titles: false,
        turn_sequence: 0,
    };
    (agent, id)
}

async fn ask(agent: &mut Agent, method: &str, params: Value) -> Value {
    let mut wire = Vec::new();
    agent
        .handle(
            Request {
                jsonrpc: "2.0".into(),
                id: Some(json!(1)),
                method: method.into(),
                params,
            },
            &mut wire,
        )
        .await
        .unwrap();
    serde_json::from_str(String::from_utf8(wire).unwrap().lines().last().unwrap()).unwrap()
}

#[tokio::test]
async fn planning_drafts_with_plan_write_and_start_works_a_one_task_goal_here() {
    use crate::plan::planning_tests::{DRAFT, DRAFT_SCRIPT};
    use agenkitty_core::plan::{PLAN_PLANNING_REQUEST, PLAN_START_REQUEST, PLANS_DIR};
    use agk_core::stream::SESSION_GOAL_META;

    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let (mut agent, id) = planning_agent(&root, DRAFT, DRAFT_SCRIPT).await;

    let nothing = ask(&mut agent, PLAN_START_REQUEST, json!({"sessionId": id})).await;
    assert!(
        nothing["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no draft"),
        "{nothing}"
    );

    let on = ask(
        &mut agent,
        PLAN_PLANNING_REQUEST,
        json!({"sessionId": id, "on": true}),
    )
    .await;
    assert_eq!(on["result"]["planning"], true, "{on}");
    assert!(on["result"]["draft"].is_null());

    // A planning turn writes the draft, and nothing else.
    for words in ["write a fixture", "plan the jitter"] {
        assert!(
            agent
                .prompt(
                    json!(2),
                    json!({"sessionId": id, "prompt": [{"type": "text", "text": words}]})
                )
                .is_none()
        );
        let (_, terminal) = finish_with_updates(agent.active.pop_front().unwrap()).await;
        assert_eq!(terminal["result"]["stopReason"], "end_turn", "{terminal}");
    }
    assert!(
        !root.join("fixture.txt").exists(),
        "planning changes nothing"
    );
    let saved = std::fs::read_to_string(root.join(PLANS_DIR).join("retry-jitter.md")).unwrap();
    assert!(saved.contains("state: planning"), "{saved}");
    assert!(saved.contains(&format!("session: {id}")), "{saved}");

    // Leaving planning keeps the draft; the session's tools come back.
    let off = ask(
        &mut agent,
        PLAN_PLANNING_REQUEST,
        json!({"sessionId": id, "on": false}),
    )
    .await;
    assert_eq!(off["result"]["planning"], false);
    assert_eq!(off["result"]["draft"], "retry-jitter");
    let runner = agent.sessions[&id].runner.clone();
    assert!(!runner.session_planning(&id).await.unwrap());

    // A draft another session left is taken up here by its name.
    let path = root.join(PLANS_DIR).join("retry-jitter.md");
    let theirs = saved.replace(&format!("session: {id}"), "session: another");
    std::fs::write(&path, &theirs).unwrap();
    for (draft, taken) in [
        ("not-there", false),
        ("../escape", false),
        ("retry-jitter", true),
    ] {
        let again = ask(
            &mut agent,
            PLAN_PLANNING_REQUEST,
            json!({"sessionId": id, "on": true, "draft": draft}),
        )
        .await;
        assert_eq!(again["result"]["planning"] == true, taken, "{again}");
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
    std::fs::write(&path, saved.replace("state: planning", "state: paused")).unwrap();
    let refused = ask(
        &mut agent,
        PLAN_PLANNING_REQUEST,
        json!({"sessionId": id, "on": true, "draft": "retry-jitter"}),
    )
    .await;
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("hasn't started"),
        "{refused}"
    );
    std::fs::write(&path, &saved).unwrap();

    // A draft of one task becomes the session's goal, and its brief the turn.
    let started = ask(&mut agent, PLAN_START_REQUEST, json!({"sessionId": id})).await;
    assert_eq!(started["result"]["mode"], "here", "{started}");
    assert_eq!(started["result"]["goal"], "Retries spread out.");
    assert!(
        started["result"]["brief"]
            .as_str()
            .unwrap()
            .starts_with("Add jitter to the retry delay"),
        "{started}"
    );
    assert_eq!(
        started["result"]["_meta"][SESSION_GOAL_META],
        "Retries spread out."
    );
    assert_eq!(
        runner.session_goal(&id).await.unwrap().as_deref(),
        Some("Retries spread out.")
    );
    assert!(!root.join(PLANS_DIR).join("retry-jitter.md").exists());

    // One goal per session: another start waits for it.
    let again = ask(&mut agent, PLAN_START_REQUEST, json!({"sessionId": id})).await;
    assert!(again["error"].is_object(), "{again}");
}

#[tokio::test]
async fn a_draft_of_several_tasks_starts_as_a_plan_that_carries_the_goal() {
    use agenkitty_core::plan::{PLAN_PLANNING_REQUEST, PLAN_START_REQUEST, PLANS_DIR};
    use agk_core::stream::SESSION_GOAL_OWNER_META;

    let plan = format!(
        "{}\n### B · starts when A is taken\n- [ ] 2 Test the jitter\n  Done when the test passes.\n",
        crate::plan::planning_tests::DRAFT.trim_end()
    );
    let script = "await group(\"A\", [task(1, \"local/default\", \"low\")])\nawait group(\"B\", [task(2, \"local/default\", \"low\")])";
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let (mut agent, id) = planning_agent(&root, &plan, script).await;
    ask(
        &mut agent,
        PLAN_PLANNING_REQUEST,
        json!({"sessionId": id, "on": true}),
    )
    .await;
    agent.prompt(
        json!(2),
        json!({"sessionId": id, "prompt": [{"type": "text", "text": "plan the jitter"}]}),
    );
    finish_with_updates(agent.active.pop_front().unwrap()).await;
    assert!(root.join(PLANS_DIR).join("retry-jitter.md").exists());

    let started = ask(&mut agent, PLAN_START_REQUEST, json!({"sessionId": id})).await;
    assert_eq!(started["result"]["mode"], "plan", "{started}");
    assert_eq!(started["result"]["tasks"], 2);
    assert_eq!(
        started["result"]["_meta"][SESSION_GOAL_OWNER_META],
        json!({"plan": "retry-jitter"})
    );
    let runner = agent.sessions[&id].runner.clone();
    assert!(
        !runner.session_planning(&id).await.unwrap(),
        "planning ends"
    );
    assert_eq!(
        runner.session_goal_owner(&id).await.unwrap().as_deref(),
        Some("retry-jitter")
    );
}

/// A git repository at `root/repo` with one commit, for plans that branch
/// from the session's work. Its identity is its own.
fn hand_off_repo(root: &Path) -> std::path::PathBuf {
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}");
    };
    git(&["init", "--quiet", "--initial-branch", "main"]);
    for (key, value) in [
        ("user.name", "Plan Test"),
        ("user.email", "plan@example.invalid"),
        ("commit.gpgsign", "false"),
    ] {
        git(&["config", key, value]);
    }
    std::fs::write(repo.join("README.md"), "A test repository.\n").unwrap();
    git(&["add", "README.md"]);
    git(&["commit", "--quiet", "-m", "init"]);
    repo
}

fn git_out(repo: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(repo)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

#[tokio::test]
async fn a_goal_that_outgrows_the_session_becomes_a_plan_from_its_work() {
    use agenkitty_core::config::{NoBudget, PlanBudget, PlanConfigSection};
    use agenkitty_core::plan::{
        AnswersPolicy, CoordinatorSpec, GOAL_PLAN_TOOL, PLAN_STARTED_EVENT, PLAN_WRITE_TOOL,
        PLANS_DIR, PlanEffort, WorkersSpec,
    };
    use agk_core::stream::{GOAL_PLAN_META, PLAN_WRITE_META, SESSION_GOAL_OWNER_META};

    let plan = format!(
        "{}\n### B · starts when A is taken\n- [ ] 2 Test the jitter\n  Done when the test passes.\n",
        crate::plan::planning_tests::DRAFT.trim_end()
    );
    let script = "await group(\"A\", [task(1, \"local/default\", \"low\")])\nawait group(\"B\", [task(2, \"local/default\", \"low\")])";
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let repo = hand_off_repo(&root);
    let head = git_out(&repo, &["rev-parse", "HEAD"]);
    // What the session did for the goal, not committed.
    std::fs::write(repo.join("jitter.txt"), "half the work\n").unwrap();
    let provider = MockProvider::new("local")
        .on_prompt_tool(
            "hand it over",
            GOAL_PLAN_TOOL,
            json!({"reason": "The work reaches two parts that build at once"}),
        )
        .on_prompt_tool(
            "Draft the plan for it",
            PLAN_WRITE_TOOL,
            json!({"plan": plan, "script": script}),
        )
        .default_text("Done.");
    let defaults = PlanConfigSection {
        coordinator: Some(CoordinatorSpec {
            model: "local/default".into(),
            effort: PlanEffort::Low,
        }),
        workers: Some(WorkersSpec {
            models: vec!["local/*".into()],
            effort: PlanEffort::Low,
        }),
        at_once: Some(3),
        answers: Some(AnswersPolicy::NotCritical),
        budget: Some(PlanBudget::Word(NoBudget::None)),
        machines: Some(Vec::new()),
    };
    let (mut agent, id) = agent_on(&repo, &root.join("sessions"), provider, defaults).await;
    let runner = agent.sessions[&id].runner.clone();
    let options = agent.sessions[&id].options.clone();
    runner
        .configuration_options(
            &options,
            Some(&crate::settings::ConfigChange {
                goal: Some(Some("Retries spread out.".into())),
                ..Default::default()
            }),
        )
        .await
        .unwrap();

    // The turn hands the goal over, and the same prompt drafts its plan.
    assert!(
        agent
            .prompt(
                json!(2),
                json!({"sessionId": id, "prompt": [{"type": "text", "text": "hand it over"}]})
            )
            .is_none()
    );
    let (updates, terminal) = finish_with_updates(agent.active.pop_front().unwrap()).await;
    assert_eq!(terminal["result"]["stopReason"], "end_turn", "{terminal}");
    let handed = updates
        .iter()
        .find_map(|update| {
            let meta = &update["params"]["update"]["_meta"][GOAL_PLAN_META];
            meta.is_object().then(|| meta.clone())
        })
        .expect("goal.plan went through");
    assert_eq!(
        handed,
        json!({"reason": "The work reaches two parts that build at once", "snapshot": true})
    );
    assert!(
        updates.iter().any(
            |update| update["params"]["update"]["_meta"][PLAN_WRITE_META]["slug"] == "retry-jitter"
        ),
        "the plan is drafted in the same prompt"
    );
    assert!(
        !updates
            .iter()
            .any(|update| update["params"]["verdict"] == "not_yet"),
        "a goal handed over isn't pushed on here"
    );
    assert!(runner.session_planning(&id).await.unwrap());

    // The plan branches from a snapshot of the work; the tree stays as it is.
    let hand_off = runner.goal_hand_off(&id).await.unwrap().unwrap();
    assert_ne!(hand_off.base, head);
    assert_eq!(
        git_out(&repo, &["show", &format!("{}:jitter.txt", hand_off.base)]),
        "half the work"
    );
    assert!(
        !git_out(&repo, &["ls-tree", "-r", "--name-only", &hand_off.base]).contains(".agenkitty"),
        "Snout's own files stay out of it"
    );
    assert_eq!(git_out(&repo, &["rev-parse", "HEAD"]), head);
    assert!(git_out(&repo, &["status", "--porcelain"]).contains("?? jitter.txt"));

    // The draft asks nothing and the settings set every limit: it starts.
    let started = agent.start_on_its_own(&id).await.expect("it starts");
    assert_eq!(started["method"], PLAN_STARTED_EVENT);
    assert_eq!(started["params"]["mode"], "plan", "{started}");
    assert_eq!(started["params"]["sessionId"], id.as_str());
    assert_eq!(
        started["params"]["_meta"][SESSION_GOAL_OWNER_META],
        json!({"plan": "retry-jitter"})
    );
    let saved = std::fs::read_to_string(repo.join(PLANS_DIR).join("retry-jitter.md")).unwrap();
    assert!(
        saved.contains(&format!("base: {}", hand_off.base)),
        "{saved}"
    );
    assert!(saved.contains("at_once: 3"), "{saved}");
    assert!(saved.contains("answers: not-critical"), "{saved}");
    assert!(saved.contains("- [ ] 2 Test the jitter"), "{saved}");
    assert!(runner.goal_hand_off(&id).await.unwrap().is_none());
    assert!(!runner.session_planning(&id).await.unwrap());
    assert_eq!(
        runner.session_goal_owner(&id).await.unwrap().as_deref(),
        Some("retry-jitter")
    );
}

#[tokio::test]
async fn a_handed_over_goal_waits_for_start_without_every_limit_set() {
    use agenkitty_core::plan::{GOAL_PLAN_TOOL, PLAN_START_REQUEST, PLAN_WRITE_TOOL};
    use agk_core::stream::SESSION_GOAL_OWNER_META;

    let plan = format!(
        "{}\n### B · starts when A is taken\n- [ ] 2 Test the jitter\n  Done when the test passes.\n",
        crate::plan::planning_tests::DRAFT.trim_end()
    );
    let script = "await group(\"A\", [task(1, \"local/default\", \"low\")])\nawait group(\"B\", [task(2, \"local/default\", \"low\")])";
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let repo = hand_off_repo(&root);
    let head = git_out(&repo, &["rev-parse", "HEAD"]);
    let provider = MockProvider::new("local")
        .on_prompt_tool(
            "hand it over",
            GOAL_PLAN_TOOL,
            json!({"reason": "Two parts at once"}),
        )
        .on_prompt_tool(
            "Draft the plan for it",
            PLAN_WRITE_TOOL,
            json!({"plan": plan, "script": script}),
        )
        .default_text("Done.");
    let (mut agent, id) =
        agent_on(&repo, &root.join("sessions"), provider, Default::default()).await;
    let runner = agent.sessions[&id].runner.clone();
    let options = agent.sessions[&id].options.clone();

    // Without a goal of its own, the session has nothing to hand over.
    agent.prompt(
        json!(2),
        json!({"sessionId": id, "prompt": [{"type": "text", "text": "hand it over"}]}),
    );
    finish_with_updates(agent.active.pop_front().unwrap()).await;
    assert!(runner.goal_hand_off(&id).await.unwrap().is_none());
    assert!(!runner.session_planning(&id).await.unwrap());

    runner
        .configuration_options(
            &options,
            Some(&crate::settings::ConfigChange {
                goal: Some(Some("Retries spread out.".into())),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
    agent.prompt(
        json!(2),
        json!({"sessionId": id, "prompt": [{"type": "text", "text": "hand it over"}]}),
    );
    finish_with_updates(agent.active.pop_front().unwrap()).await;

    // Committed work, or none, leaves the plan on HEAD.
    assert_eq!(runner.goal_hand_off(&id).await.unwrap().unwrap().base, head);
    assert!(agent.start_on_its_own(&id).await.is_none(), "it waits");

    // Start takes the goal the session held to the plan.
    let started = ask(&mut agent, PLAN_START_REQUEST, json!({"sessionId": id})).await;
    assert_eq!(started["result"]["mode"], "plan", "{started}");
    assert_eq!(
        started["result"]["_meta"][SESSION_GOAL_OWNER_META],
        json!({"plan": "retry-jitter"})
    );
}
