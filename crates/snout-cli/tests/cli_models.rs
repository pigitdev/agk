#![cfg(not(target_arch = "wasm32"))]

use std::fs::{self, File, FileTimes};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use snout_primitives::{SecretString, sha256_hex};
use tokio::process::Command;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct Cli {
    root: tempfile::TempDir,
    credential: SecretString,
}

impl Cli {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
            credential: SecretString::new(format!("fixture-{:032x}", rand::random::<u128>())),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn command(&self, provider: &str, endpoint: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_snout"));
        command
            .env_clear()
            .current_dir(self.root.path())
            .args(["models", "--provider", provider]);
        for (variable, directory) in [
            ("HOME", "home"),
            ("USERPROFILE", "home"),
            ("XDG_CONFIG_HOME", "xdg-config"),
            ("XDG_CACHE_HOME", "xdg-cache"),
            ("XDG_DATA_HOME", "xdg-data"),
            ("XDG_RUNTIME_DIR", "xdg-runtime"),
            ("APPDATA", "appdata"),
            ("LOCALAPPDATA", "localappdata"),
            ("SNOUT_CONFIG_DIR", "config"),
            ("SNOUT_CACHE_DIR", "cache"),
        ] {
            command.env(variable, self.path(directory));
        }
        command.env("SNOUT_MODELS_DEV", "0");
        let prefix = provider.to_ascii_uppercase();
        command.env(format!("{prefix}_BASE_URL"), endpoint);
        command.env(format!("{prefix}_API_KEY"), self.credential.expose());
        command
    }

    fn cache(&self, provider: &str, endpoint: &str) -> PathBuf {
        let hash = sha256_hex(endpoint.as_bytes());
        self.path("cache/models")
            .join(format!("{provider}-{}.json", &hash[..12]))
    }

    fn assert_private_cache(&self, provider: &str, endpoint: &str) {
        let cache = self.cache(provider, endpoint);
        assert!(cache.is_file());
        assert!(!cache.to_string_lossy().contains(self.credential.expose()));
        assert!(
            !fs::read_to_string(&cache)
                .unwrap()
                .contains(self.credential.expose())
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(cache).unwrap().permissions().mode() & 0o777,
                0o600
            );
            for name in ["cache", "cache/models"] {
                assert_eq!(
                    fs::metadata(self.path(name)).unwrap().permissions().mode() & 0o777,
                    0o700
                );
            }
        }
    }
}

async fn server() -> MockServer {
    MockServer::builder()
        .disable_request_recording()
        .start()
        .await
}

async fn mount(server: &MockServer, route: &str, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(response)
        .mount(server)
        .await;
}

async fn success(command: &mut Command) -> Output {
    let output = command.output().await.unwrap();
    assert!(output.status.success(), "models command failed");
    output
}

fn json_output(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).expect("models command should print JSON")
}

fn router_models(include_new: bool) -> Value {
    let mut rows = vec![json!({
        "id": "vendor/chat-1", "created": 1_700_000_000, "context_length": 100_000,
        "top_provider": {"max_completion_tokens": 8192},
        "architecture": {"input_modalities": ["text", "image", "pdf"], "output_modalities": ["text"]},
        "supported_parameters": ["reasoning.max_tokens"],
        "pricing": {"prompt": "0.000002", "completion": "0.000005"}
    })];
    if include_new {
        rows.push(json!({"id": "vendor/image-1", "created": 1_710_000_000,
            "architecture": {"output_modalities": ["image"]}}));
        rows.push(json!({"id": "vendor/chat-2", "created": 1_720_000_000}));
    }
    json!({"data": rows})
}

#[tokio::test]
async fn refresh_saves_reports_changes_and_serves_newest_first_offline() {
    let cli = Cli::new();
    let server = server().await;
    let endpoint = server.uri();
    mount(
        &server,
        "/models",
        ResponseTemplate::new(200).set_body_json(router_models(false)),
    )
    .await;
    let first = success(
        cli.command("openrouter", &endpoint)
            .args(["--refresh", "--all"]),
    )
    .await;
    let report = String::from_utf8_lossy(&first.stderr);
    assert!(report.contains("1 models, 1 priced"));
    assert!(report.contains("openrouter/vendor/chat-1"));
    cli.assert_private_cache("openrouter", &endpoint);

    server.reset().await;
    mount(
        &server,
        "/models",
        ResponseTemplate::new(200)
            .set_body_json(router_models(true))
            .set_delay(Duration::from_millis(2200)),
    )
    .await;
    let second = success(
        cli.command("openrouter", &endpoint)
            .args(["--refresh", "--all"]),
    )
    .await;
    let entries = json_output(&second);
    assert_eq!(entries[0]["id"], "openrouter/vendor/chat-2");
    assert_eq!(entries[1]["id"], "openrouter/vendor/image-1");
    assert_eq!(entries[2]["id"], "openrouter/vendor/chat-1");
    assert_eq!(entries[2]["newer"], json!(["openrouter/vendor/chat-2"]));
    let report = String::from_utf8_lossy(&second.stderr);
    assert!(report.contains("2 new since the saved list"));
    assert!(report.contains("openrouter/vendor/chat-2"));
    assert!(!report.contains("openrouter/vendor/chat-1"));

    let wide = success(
        cli.command("openrouter", &endpoint)
            .env("COLUMNS", "150")
            .args(["--table", "--model", "vendor/chat-1"]),
    )
    .await;
    let wide = String::from_utf8(wide.stdout).unwrap();
    assert!(wide.lines().next().unwrap().contains("Output $/M"));
    assert!(wide.contains("2023-11-14") && wide.contains("budget") && wide.contains("8192"));
    let narrow = success(
        cli.command("openrouter", &endpoint)
            .env("COLUMNS", "37")
            .args(["--table", "--model", "vendor/chat-1"]),
    )
    .await;
    let narrow = String::from_utf8(narrow.stdout).unwrap();
    assert!(narrow.contains("Context") && !narrow.contains("Created"));
    assert!(narrow.lines().all(|line| line.len() <= 37));

    server.reset().await;
    mount(&server, "/models", ResponseTemplate::new(503)).await;
    let failed = success(
        cli.command("openrouter", &endpoint)
            .args(["--refresh", "--all"]),
    )
    .await;
    assert!(
        String::from_utf8_lossy(&failed.stderr)
            .contains("Couldn't reach OpenRouter: request failed")
    );
    assert_eq!(json_output(&failed), entries);
    server.reset().await;
    mount(&server, "/models", ResponseTemplate::new(504)).await;
    let timed_out = success(
        cli.command("openrouter", &endpoint)
            .args(["--refresh", "--all"]),
    )
    .await;
    assert!(
        String::from_utf8_lossy(&timed_out.stderr).contains("Couldn't reach OpenRouter: timed out")
    );
    drop(server);
    let offline = success(cli.command("openrouter", &endpoint).arg("--all")).await;
    assert_eq!(json_output(&offline), entries);
}

#[tokio::test]
async fn a_saved_list_never_waits_however_old_and_refreshes_in_the_background() {
    let cli = Cli::new();
    let server = server().await;
    let endpoint = server.uri();
    mount(
        &server,
        "/models",
        ResponseTemplate::new(200).set_body_json(router_models(false)),
    )
    .await;
    success(cli.command("openrouter", &endpoint).arg("--refresh")).await;
    server.reset().await;
    mount(
        &server,
        "/models",
        ResponseTemplate::new(200)
            .set_body_json(router_models(true))
            .set_delay(Duration::from_secs(4)),
    )
    .await;
    let start = Instant::now();
    let fresh = success(cli.command("openrouter", &endpoint).arg("--all")).await;
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(json_output(&fresh).as_array().unwrap().len(), 1);
    let cache = cli.cache("openrouter", &endpoint);
    File::options()
        .write(true)
        .open(cache)
        .unwrap()
        .set_times(FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(7 * 3600)))
        .unwrap();
    let start = Instant::now();
    let aged = success(cli.command("openrouter", &endpoint).arg("--all")).await;
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(json_output(&aged), json_output(&fresh));
    // The short-lived CLI exits with the saved data while the worker still fetches.
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let contents = fs::read_to_string(cli.cache("openrouter", &endpoint)).unwrap();
            if contents.contains("openrouter/vendor/chat-2") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("background refresh should save after the command exits");
}

#[tokio::test]
async fn cache_separates_providers_and_endpoints_and_refresh_requires_a_key() {
    let cli = Cli::new();
    let server = server().await;
    for route in ["/models", "/v1/models"] {
        mount(
            &server,
            route,
            ResponseTemplate::new(200)
                .set_body_json(json!({"data": [{"id": "coder-1", "created": 40}]})),
        )
        .await;
    }
    let endpoint = server.uri();
    for (provider, suffix) in [("openai", ""), ("openai", "/v1"), ("qwen", "")] {
        let base = format!("{endpoint}{suffix}");
        success(cli.command(provider, &base).arg("--refresh")).await;
        cli.assert_private_cache(provider, &base);
    }
    let output = cli
        .command("openai", &endpoint)
        .env_remove("OPENAI_API_KEY")
        .arg("--refresh")
        .output()
        .await
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("No API key for OpenAI. Run `snout auth set openai`")
    );
}

fn write_json_price(path: &Path, rate: u32) {
    fs::write(
        path,
        json!({"models": {"openai/coder-1": {
            "tiers": [{"input": rate, "output": rate}]
        }}})
        .to_string(),
    )
    .unwrap();
}

#[tokio::test]
async fn prices_follow_flag_environment_toml_json_order_even_with_a_fresh_cache() {
    let cli = Cli::new();
    let server = server().await;
    let endpoint = server.uri();
    mount(
        &server,
        "/models",
        ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "coder-1"}]})),
    )
    .await;
    success(cli.command("openai", &endpoint).arg("--refresh")).await;
    fs::create_dir(cli.path("config")).unwrap();
    write_json_price(&cli.path("config/prices.json"), 4);
    let toml = cli.path("config/prices.toml");
    fs::write(
        &toml,
        "[[models.\"openai/coder-1\".tiers]]\ninput = 3.0\noutput = 3.0\n",
    )
    .unwrap();
    write_json_price(&cli.path("env.json"), 2);
    write_json_price(&cli.path("flag.json"), 1);
    for expected in [1, 2, 3, 4] {
        let mut command = cli.command("openai", &endpoint);
        command.arg("--all");
        if expected <= 2 {
            command.env("SNOUT_MODEL_PRICES", cli.path("env.json"));
        }
        if expected == 1 {
            command.arg("--model-prices").arg(cli.path("flag.json"));
        }
        if expected == 4 {
            fs::remove_file(&toml).unwrap();
        }
        assert_eq!(
            json_output(&success(&mut command).await)[0]["metadata"]["pricing"]["tiers"][0]["input"].as_f64(),
            Some(f64::from(expected))
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cache_uses_absolute_xdg_then_home() {
    let cli = Cli::new();
    let server = server().await;
    let endpoint = server.uri();
    mount(
        &server,
        "/models",
        ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "coder-1"}]})),
    )
    .await;
    let hash = sha256_hex(endpoint.as_bytes());
    let filename = format!("openai-{}.json", &hash[..12]);
    success(
        cli.command("openai", &endpoint)
            .env_remove("SNOUT_CACHE_DIR")
            .arg("--refresh"),
    )
    .await;
    assert!(cli.path("xdg-cache/snout/models").join(&filename).is_file());

    success(
        cli.command("openai", &endpoint)
            .env_remove("SNOUT_CACHE_DIR")
            .env("XDG_CACHE_HOME", "relative-cache")
            .arg("--refresh"),
    )
    .await;
    assert!(
        cli.path("home/.cache/snout/models")
            .join(filename)
            .is_file()
    );
    assert!(!cli.path("relative-cache").exists());
}

#[tokio::test]
async fn the_default_model_is_the_last_used_else_the_newest_listed() {
    let cli = Cli::new();
    let server = server().await;
    let endpoint = server.uri();
    mount(
        &server,
        "/models",
        ResponseTemplate::new(200).set_body_json(router_models(true)),
    )
    .await;
    success(cli.command("openrouter", &endpoint).arg("--refresh")).await;
    let default = |output: &Output| {
        json_output(output)
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["default"] == true)
            .map(|entry| entry["id"].as_str().unwrap().to_owned())
    };
    // Nothing used yet: the newest chat model, never the image model.
    let newest = success(&mut cli.command("openrouter", &endpoint)).await;
    assert_eq!(
        default(&newest).as_deref(),
        Some("openrouter/vendor/chat-2")
    );

    fs::create_dir_all(cli.path("config")).unwrap();
    fs::write(
        cli.path("config/model-history.json"),
        json!([
            {"model": "openai/elsewhere", "turns": 9},
            {"model": "openrouter/vendor/retired", "turns": 5},
            {"model": "openrouter/vendor/chat-1", "turns": 1}
        ])
        .to_string(),
    )
    .unwrap();
    // The last model used with this provider that it still lists.
    let used = success(&mut cli.command("openrouter", &endpoint)).await;
    assert_eq!(default(&used).as_deref(), Some("openrouter/vendor/chat-1"));
}
