mod common;

use std::{
    io,
    net::Shutdown,
    net::TcpListener,
    process::Command,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use mcp_compressor_core::client_gen::cli::CliGenerator;
use mcp_compressor_core::client_gen::python::PythonGenerator;
use mcp_compressor_core::client_gen::typescript::TypeScriptGenerator;
use mcp_compressor_core::client_gen::{ClientGenerator, GeneratorConfig};
use mcp_compressor_core::proxy::{BeforeExecHook, RunningToolProxy, ToolProxyServer};
use mcp_compressor_core::server::CompressedServer;

async fn real_backend_tools() -> Vec<mcp_compressor_core::compression::engine::Tool> {
    let compressed = CompressedServer::connect_stdio(
        common::max_config(Some("alpha")),
        common::backend("alpha", "alpha_server.py"),
    )
    .await
    .unwrap();
    compressed.backend_tools()
}

async fn running_proxy_config(output_dir: &std::path::Path) -> (GeneratorConfig, RunningToolProxy) {
    let compressed = CompressedServer::connect_stdio(
        common::max_config(Some("alpha")),
        common::backend("alpha", "alpha_server.py"),
    )
    .await
    .unwrap();
    let proxy = ToolProxyServer::start(compressed).await.unwrap();

    let config = GeneratorConfig {
        cli_name: "alpha".to_string(),
        bridge_url: proxy.bridge_url().to_string(),
        token: proxy.token_value().to_string(),
        tools: vec![mcp_compressor_core::compression::engine::Tool::new(
            "echo",
            Some("Echo a message from alpha.".to_string()),
            serde_json::json!({
                "type": "object",
                "properties": { "message": { "type": "string" } },
                "required": ["message"]
            }),
        )],
        session_pid: std::process::id(),
        output_dir: output_dir.to_path_buf(),
        extra_cli_bridges: Vec::new(),
    };
    (config, proxy)
}

fn generated_script_output(script: &std::path::Path, args: &[&str]) -> std::process::Output {
    let program = std::path::PathBuf::from(generated_script_command(script).get_program());
    retry_text_file_busy(
        || Command::new(&program).args(args).output(),
        Duration::from_secs(5),
    )
    .unwrap_or_else(|error| panic!("failed to execute {}: {error}", program.display()))
}

fn retry_text_file_busy<T>(
    mut operation: impl FnMut() -> io::Result<T>,
    timeout: Duration,
) -> io::Result<T> {
    let started = Instant::now();
    loop {
        match operation() {
            Err(error) if error.raw_os_error() == Some(26) => {
                let remaining = timeout.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    return Err(error);
                }
                thread::sleep(Duration::from_millis(25).min(remaining));
            }
            result => return result,
        }
    }
}

#[test]
fn text_file_busy_retry_recovers_after_more_than_five_launch_attempts() {
    let mut attempts = 0;
    let result = retry_text_file_busy(
        || {
            attempts += 1;
            if attempts <= 6 {
                Err(io::Error::from_raw_os_error(26))
            } else {
                Ok("launched")
            }
        },
        Duration::from_secs(5),
    );

    assert_eq!(result.unwrap(), "launched");
    assert_eq!(attempts, 7);
}

#[test]
fn text_file_busy_retry_stops_when_the_deadline_is_exhausted() {
    let mut attempts = 0;
    let result = retry_text_file_busy(
        || {
            attempts += 1;
            Err::<(), _>(io::Error::from_raw_os_error(26))
        },
        Duration::ZERO,
    );

    assert_eq!(result.unwrap_err().raw_os_error(), Some(26));
    assert_eq!(attempts, 1);
}

#[test]
fn text_file_busy_retry_does_not_retry_other_launch_errors() {
    let mut attempts = 0;
    let result = retry_text_file_busy(
        || {
            attempts += 1;
            Err::<(), _>(io::Error::from(io::ErrorKind::PermissionDenied))
        },
        Duration::from_secs(5),
    );

    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(attempts, 1);
}

fn generated_script_command(script: &std::path::Path) -> Command {
    #[cfg(windows)]
    let script = script.with_extension("cmd");
    Command::new(script)
}

#[test]
fn generated_cli_emits_utf8_help_and_errors_under_legacy_python_encoding() {
    let tempdir = tempfile::tempdir().unwrap();
    let config = GeneratorConfig {
        cli_name: "unicode".to_string(),
        bridge_url: "http://127.0.0.1:1".to_string(),
        token: "token".to_string(),
        tools: vec![mcp_compressor_core::compression::engine::Tool::new(
            "echo",
            Some("Résumé … 漢字 😀".to_string()),
            serde_json::json!({"type":"object", "properties": {"mode":{"type":"string", "enum":["…"]}}}),
        )],
        session_pid: std::process::id(),
        output_dir: tempdir.path().to_path_buf(),
        extra_cli_bridges: Vec::new(),
    };
    CliGenerator.generate(&config).unwrap();
    let script = tempdir.path().join("unicode");
    for encoding in ["cp1252", "ascii"] {
        let output = generated_script_command(&script)
            .env("PYTHONIOENCODING", encoding)
            .args(["echo", "--help"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.contains("Résumé … 漢字 😀"));
        // The schema contributes Unicode to stderr; argv stays ASCII on Windows.
        let output = generated_script_command(&script)
            .env("PYTHONIOENCODING", encoding)
            .args(["echo", "--mode", "invalid"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("…"), "{stderr}");
        assert!(!stderr.contains("UnicodeEncodeError"));
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn generated_cli_help_renders_camel_case_properties_as_kebab_case_flags() {
    let tempdir = tempfile::tempdir().unwrap();
    let config = GeneratorConfig {
        cli_name: "atlassian".to_string(),
        bridge_url: "http://127.0.0.1:1".to_string(),
        token: "token".to_string(),
        tools: vec![mcp_compressor_core::compression::engine::Tool::new(
            "searchJiraIssuesUsingJql",
            Some("Search issues with JQL".to_string()),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "cloudId": { "type": "string", "description": "Cloud ID" },
                    "jql": { "type": "string", "description": "JQL query" },
                    "maxResults": { "type": "number", "description": "Max results" },
                    "nextPageToken": { "type": "string", "description": "Page token" }
                },
                "required": ["cloudId", "jql"]
            }),
        )],
        session_pid: std::process::id(),
        output_dir: tempdir.path().to_path_buf(),
        extra_cli_bridges: Vec::new(),
    };
    CliGenerator.generate(&config).unwrap();
    let script = tempdir.path().join("atlassian");
    let output = generated_script_output(&script, &["search-jira-issues-using-jql", "--help"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("--cloud-id <string>"), "stdout: {stdout}");
    assert!(stdout.contains("--jql <string>"), "stdout: {stdout}");
    assert!(
        stdout.contains("--max-results <number>"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("--next-page-token <string>"),
        "stdout: {stdout}"
    );
    assert!(!stdout.contains("--cloudId"), "stdout: {stdout}");
    assert!(!stdout.contains("--maxResults"), "stdout: {stdout}");
}

#[test]
fn generated_cli_schema_blob_allows_literal_backslash_unicode_fragments() {
    let tempdir = tempfile::tempdir().unwrap();
    let config = GeneratorConfig {
        cli_name: "slack".to_string(),
        bridge_url: "http://127.0.0.1:1".to_string(),
        token: "token".to_string(),
        tools: vec![mcp_compressor_core::compression::engine::Tool::new(
            "slackmcp_slack_search_public",
            Some("Searches public channels. Example malformed user text can include literal \\u fragments.".to_string()),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "A query string. Literal text may contain C:\\users\\tesler or incomplete \\u escape fragments from docs."
                    }
                },
                "required": ["query"]
            }),
        )],
        session_pid: std::process::id(),
        output_dir: tempdir.path().to_path_buf(),
        extra_cli_bridges: Vec::new(),
    };
    CliGenerator.generate(&config).unwrap();
    let script = tempdir.path().join("slack");

    let output = generated_script_output(
        &script,
        &["slackmcp-slack-search-public", "--query", "hello"],
    );

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("mcp-compressor proxy is not running"),
        "stderr: {stderr}"
    );
    assert!(!stderr.contains("SyntaxError"), "stderr: {stderr}");
    assert!(!stderr.contains("unicodeescape"), "stderr: {stderr}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generated_typescript_module_reports_stopped_proxy_without_fetch_noise() {
    let tempdir = tempfile::tempdir().unwrap();
    let (config, proxy) = running_proxy_config(tempdir.path()).await;
    let mut config = config;
    config.tools = real_backend_tools().await;
    let paths = TypeScriptGenerator.generate(&config).unwrap();
    let module = paths
        .iter()
        .find(|path| path.file_name().unwrap() == "alpha.ts")
        .unwrap();

    proxy.shutdown().await.unwrap();

    let output = Command::new("bun")
        .arg("--eval")
        .arg(format!(
            "import {{ echo }} from {module:?}; await echo('hello')",
            module = module.display().to_string()
        ))
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("mcp-compressor proxy is not running"),
        "stderr: {stderr}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generated_cli_script_handles_structured_json_arguments() {
    let tempdir = tempfile::tempdir().unwrap();
    let (config, _proxy) = running_proxy_config(tempdir.path()).await;
    let mut config = config;
    config.tools = real_backend_tools().await;

    CliGenerator.generate(&config).unwrap();
    let script = tempdir.path().join("alpha");

    let output = generated_script_command(&script)
        .args([
            "summarize-payload",
            "--items",
            "[\"one\",\"two\"]",
            "--metadata",
            "{\"source\":\"generated-cli\",\"ok\":true}",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("item_count"));
    assert!(stdout.contains("generated-cli"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generated_cli_script_matches_legacy_argument_parser_features() {
    let tempdir = tempfile::tempdir().unwrap();
    let (config, _proxy) = running_proxy_config(tempdir.path()).await;
    let mut config = config;
    config.tools = real_backend_tools().await;

    CliGenerator.generate(&config).unwrap();
    let script = tempdir.path().join("alpha");

    let repeated = generated_script_command(&script)
        .args([
            "summarize-payload",
            "--items",
            "one",
            "--items",
            "two",
            "--metadata",
            "{\"source\":\"repeat\"}",
        ])
        .output()
        .unwrap();
    assert!(
        repeated.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&repeated.stderr)
    );
    let stdout = String::from_utf8_lossy(&repeated.stdout);
    assert!(stdout.contains("repeat"));
    assert!(stdout.contains("one"));
    assert!(stdout.contains("two"));

    let json_escape = generated_script_command(&script)
        .args([
            "summarize-payload",
            "--json",
            "{\"items\":[\"json\"],\"metadata\":{\"source\":\"escape\"}}",
        ])
        .output()
        .unwrap();
    assert!(
        json_escape.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&json_escape.stderr)
    );
    let stdout = String::from_utf8_lossy(&json_escape.stdout);
    assert!(stdout.contains("escape"));
    assert!(stdout.contains("json"));

    let unknown = generated_script_output(&script, &["echo", "--unknown", "value"]);
    assert!(!unknown.status.success());
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("unknown flag"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generated_cli_script_invokes_real_proxy_and_backend() {
    let tempdir = tempfile::tempdir().unwrap();
    let (config, _proxy) = running_proxy_config(tempdir.path()).await;
    let mut config = config;
    config.tools = real_backend_tools().await;
    let paths = CliGenerator.generate(&config).unwrap();
    let script = paths
        .iter()
        .find(|path| path.file_name().unwrap() == "alpha")
        .unwrap();

    let output = generated_script_output(script, &["echo", "--message", "hello"]);

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "alpha:hello"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generated_cli_reports_auth_refresh_failure_without_details() {
    let tempdir = tempfile::tempdir().unwrap();
    let compressed = CompressedServer::connect_stdio(
        common::max_config(Some("alpha")),
        common::backend("alpha", "alpha_server.py"),
    )
    .await
    .unwrap();
    let before_exec: BeforeExecHook = Arc::new(|| {
        Box::pin(async {
            Err(mcp_compressor_core::Error::Auth(
                "secret-token-should-not-leak".to_string(),
            ))
        })
    });
    let proxy = ToolProxyServer::start_with_before_exec(compressed, before_exec)
        .await
        .unwrap();
    let config = GeneratorConfig {
        cli_name: "alpha".to_string(),
        bridge_url: proxy.bridge_url().to_string(),
        token: proxy.token_value().to_string(),
        tools: real_backend_tools().await,
        session_pid: std::process::id(),
        output_dir: tempdir.path().to_path_buf(),
        extra_cli_bridges: Vec::new(),
    };
    CliGenerator.generate(&config).unwrap();

    let output =
        generated_script_output(&tempdir.path().join("alpha"), &["echo", "--message", "x"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        normalize_cli_text(&String::from_utf8_lossy(&output.stderr)),
        "auth error: auth provider refresh failed"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generated_cli_request_runs_before_exec_hook_once() {
    let tempdir = tempfile::tempdir().unwrap();
    let compressed = CompressedServer::connect_stdio(
        common::max_config(Some("alpha")),
        common::backend("alpha", "alpha_server.py"),
    )
    .await
    .unwrap();
    let hook_calls = Arc::new(AtomicUsize::new(0));
    let hook_calls_for_request = Arc::clone(&hook_calls);
    let before_exec: BeforeExecHook = Arc::new(move || {
        let hook_calls = Arc::clone(&hook_calls_for_request);
        Box::pin(async move {
            hook_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    });
    let proxy = ToolProxyServer::start_with_before_exec(compressed, before_exec)
        .await
        .unwrap();
    let config = GeneratorConfig {
        cli_name: "alpha".to_string(),
        bridge_url: proxy.bridge_url().to_string(),
        token: proxy.token_value().to_string(),
        tools: real_backend_tools().await,
        session_pid: std::process::id(),
        output_dir: tempdir.path().to_path_buf(),
        extra_cli_bridges: Vec::new(),
    };
    let paths = CliGenerator.generate(&config).unwrap();
    let artifact_name = if cfg!(windows) { "alpha.cmd" } else { "alpha" };
    let script = paths
        .iter()
        .find(|path| path.file_name().unwrap() == artifact_name)
        .unwrap();

    let output = generated_script_output(script, &["echo", "--message", "hooked"]);

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(hook_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generated_cli_script_reports_stopped_proxy_without_traceback() {
    let tempdir = tempfile::tempdir().unwrap();
    let (config, proxy) = running_proxy_config(tempdir.path()).await;
    let mut config = config;
    config.tools = real_backend_tools().await;
    let paths = CliGenerator.generate(&config).unwrap();
    let script = paths
        .iter()
        .find(|path| path.file_name().unwrap() == "alpha")
        .unwrap();

    proxy.shutdown().await.unwrap();

    let output = generated_script_output(script, &["echo", "--message", "hello"]);

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("mcp-compressor proxy is not running"),
        "stderr: {stderr}"
    );
    assert!(!stderr.contains("Traceback"), "stderr: {stderr}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generated_python_module_invokes_real_proxy_and_backend() {
    let tempdir = tempfile::tempdir().unwrap();
    let (config, _proxy) = running_proxy_config(tempdir.path()).await;
    PythonGenerator.generate(&config).unwrap();

    let code = "import alpha; print(alpha.echo('hello'))";
    let output = Command::new(common::python_command())
        .env("PYTHONPATH", tempdir.path())
        .args(["-c", code])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "alpha:hello"
    );
}

#[tokio::test]
async fn generated_python_module_reports_stopped_proxy_without_urllib_traceback() {
    let tempdir = tempfile::tempdir().unwrap();
    let (config, proxy) = running_proxy_config(tempdir.path()).await;
    let another_backend = CompressedServer::connect_stdio(
        common::max_config(Some("alpha")),
        common::backend("alpha", "alpha_server.py"),
    )
    .await
    .unwrap();
    let mut config = config;
    config.tools = another_backend.backend_tools();
    let paths = PythonGenerator.generate(&config).unwrap();
    let module = paths
        .iter()
        .find(|path| path.file_name().unwrap() == "alpha.py")
        .unwrap();

    proxy.shutdown().await.unwrap();

    assert!(
        tokio::net::TcpStream::connect(config.bridge_url.trim_start_matches("http://"))
            .await
            .is_err(),
        "the stopped proxy must release its listener before launching the generated client"
    );

    let mut command = tokio::process::Command::new(common::python_command());
    command.kill_on_drop(true).arg("-c").arg(format!(
        "import sys; sys.path.insert(0, {dir:?}); import alpha; alpha.echo('hello')",
        dir = module.parent().unwrap().display().to_string()
    ));
    let output = tokio::time::timeout(Duration::from_secs(30), command.output())
        .await
        .expect("the generated Python client must exit when its proxy is stopped")
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("mcp-compressor proxy is not running"),
        "stderr: {stderr}"
    );
    assert!(!stderr.contains("urllib.request"), "stderr: {stderr}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generated_typescript_module_invokes_real_proxy_and_backend() {
    let tempdir = tempfile::tempdir().unwrap();
    let (config, _proxy) = running_proxy_config(tempdir.path()).await;
    TypeScriptGenerator.generate(&config).unwrap();

    let module_path = tempdir.path().join("alpha.ts");
    let output = Command::new("bun")
        .arg("--eval")
        .arg(format!(
            "import {{ echo }} from {module:?}; console.log(await echo('hello'));",
            module = module_path.display().to_string()
        ))
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "alpha:hello"
    );
}

fn golden(relative_path: &str) -> String {
    normalize_cli_text(
        &std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join("testdata/golden")
                .join(relative_path),
        )
        .unwrap(),
    )
}

fn normalize_cli_text(text: &str) -> String {
    text.replace("\r\n", "\n").trim_end().to_string()
}

#[test]
fn golden_text_normalizes_crlf_without_changing_content() {
    for text in ["alpha  \n  echo\n\n", "alpha  \r\n  echo\r\n\r\n"] {
        assert_eq!(normalize_cli_text(text), "alpha  \n  echo");
    }
}

#[test]
fn generated_cli_help_documents_and_validates_schema_enums() {
    let bridge = start_json_result_bridge("unused");
    let tempdir = tempfile::tempdir().unwrap();
    let config = GeneratorConfig {
        cli_name: "slack".to_string(),
        bridge_url: bridge.url.clone(),
        token: "token".to_string(),
        tools: vec![mcp_compressor_core::compression::engine::Tool::new(
            "slackmcp_slack_search_public_and_private",
            Some("Search Slack.".to_string()),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query" },
                    "sort": { "type": "string", "enum": ["score", "timestamp"], "description": "Sort by relevance or date." }
                },
                "required": ["query"]
            }),
        )],
        session_pid: std::process::id(),
        output_dir: tempdir.path().to_path_buf(),
        extra_cli_bridges: Vec::new(),
    };
    CliGenerator.generate(&config).unwrap();
    let script = tempdir.path().join("slack");

    let help = run_generated_script(
        &script,
        &["slackmcp-slack-search-public-and-private", "--help"],
    );
    assert!(help.contains("--sort"), "help: {help}");
    assert!(help.contains("<score|timestamp>"), "help: {help}");
    assert!(help.contains("values: score, timestamp"), "help: {help}");

    let output = generated_script_output(
        &script,
        &[
            "slackmcp-slack-search-public-and-private",
            "--query",
            "hello",
            "--sort",
            "date",
        ],
    );
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("invalid value for --sort: date (expected one of: score, timestamp)"),
        "stderr: {stderr}"
    );
}

#[test]
fn generated_cli_prints_raw_host_bridge_result() {
    let bridge = start_json_result_bridge("{\"results\":\"ok\"}");
    let tempdir = tempfile::tempdir().unwrap();
    let config = GeneratorConfig {
        cli_name: "alpha".to_string(),
        bridge_url: bridge.url.clone(),
        token: "token".to_string(),
        tools: vec![mcp_compressor_core::compression::engine::Tool::new(
            "echo",
            Some("Echo.".to_string()),
            serde_json::json!({"type":"object","properties":{"message":{"type":"string"}}}),
        )],
        session_pid: std::process::id(),
        output_dir: tempdir.path().to_path_buf(),
        extra_cli_bridges: Vec::new(),
    };
    CliGenerator.generate(&config).unwrap();
    let script = tempdir.path().join("alpha");

    assert_eq!(
        run_generated_script(&script, &["echo", "--message", "hello"]),
        "{\"results\":\"ok\"}"
    );
}

/// The generated CLI client must route to the bridge owned by its own session --
/// the entry keyed under an ancestor PID -- even when another live bridge exists.
/// This is the multi-session disambiguation the process-tree walk provides; on
/// Windows it depends on the snapshot-based parent lookup climbing past `cmd.exe`.
///
/// The decoy bridge is keyed under a non-ancestor PID (`u32::MAX`) and inserted
/// first, so it is the fallback's pick. A walk that fails to reach the session PID
/// would fall back and return `wrong-session`. Both bridges are live, so the
/// fallback cannot skip the decoy and pass by accident.
#[test]
fn generated_cli_routes_to_ancestor_session_bridge_over_live_decoy() {
    let correct = start_json_result_bridge("correct-session");
    let decoy = start_json_result_bridge("wrong-session");
    let tempdir = tempfile::tempdir().unwrap();
    let config = GeneratorConfig {
        cli_name: "alpha".to_string(),
        bridge_url: correct.url.clone(),
        token: "token".to_string(),
        tools: vec![mcp_compressor_core::compression::engine::Tool::new(
            "echo",
            Some("Echo.".to_string()),
            serde_json::json!({"type":"object","properties":{"message":{"type":"string"}}}),
        )],
        session_pid: std::process::id(),
        output_dir: tempdir.path().to_path_buf(),
        extra_cli_bridges: vec![mcp_compressor_core::client_gen::generator::CliBridgeEntry {
            session_pid: u32::MAX,
            bridge_url: decoy.url.clone(),
            token: "token".to_string(),
        }],
    };
    CliGenerator.generate(&config).unwrap();
    // The walk only matters where the client runs as a real child of this test
    // process: the Unix `sh` script (no extension) or, on Windows, the `.cmd`
    // launched through cmd.exe -- which is the path that exercises the ctypes walk.
    let script_name = if cfg!(windows) { "alpha.cmd" } else { "alpha" };
    let script = tempdir.path().join(script_name);

    assert_eq!(
        run_generated_script(&script, &["echo", "--message", "hello"]),
        "correct-session"
    );
}

#[test]
fn generated_python_module_returns_raw_host_bridge_result() {
    let bridge = start_json_result_bridge("python-ok");
    let tempdir = tempfile::tempdir().unwrap();
    let config = simple_generator_config("alpha", &bridge.url, tempdir.path());
    PythonGenerator.generate(&config).unwrap();

    let output = Command::new(common::python_command())
        .env("PYTHONPATH", tempdir.path())
        .args(["-c", "import alpha; print(alpha.echo('hello'))"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "python-ok");
}

#[test]
fn generated_typescript_module_returns_raw_host_bridge_result() {
    let bridge = start_json_result_bridge("typescript-ok");
    let tempdir = tempfile::tempdir().unwrap();
    let config = simple_generator_config("alpha", &bridge.url, tempdir.path());
    TypeScriptGenerator.generate(&config).unwrap();

    let code = format!(
        "import * as alpha from {module:?}; console.log(await alpha.echo('hello'));",
        module = tempdir.path().join("alpha.ts").display().to_string()
    );
    let output = Command::new("bun")
        .arg("--eval")
        .arg(&code)
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "typescript-ok"
    );
}

/// Tool and parameter names that are reserved words, shadow names the generated
/// module defines, or are not identifiers at all. Modelled on the live Atlassian
/// catalog (`getJsmOpsAlerts` takes a `from` parameter). Every generated client
/// must still import, and must send the original names on the wire.
fn hostile_names_config(bridge_url: &str, output_dir: &std::path::Path) -> GeneratorConfig {
    let tool = |name: &str, description: &str, schema: serde_json::Value| {
        mcp_compressor_core::compression::engine::Tool::new(
            name,
            Some(description.to_string()),
            schema,
        )
    };
    GeneratorConfig {
        cli_name: "alpha".to_string(),
        bridge_url: bridge_url.to_string(),
        token: "token".to_string(),
        tools: vec![
            tool(
                "import",
                r#"Match \N{BULLET} or \u2022 under C:\new\table; say "hi""#,
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "from": { "type": "string" },
                        "class": { "type": "string" },
                        "default": { "type": "string" },
                        "my-param": { "type": "string" },
                        "2fa": { "type": "string" },
                        "_exec": { "type": "string" },
                        "execTool": { "type": "string" },
                        "unused": { "type": "string" }
                    },
                    "required": ["from"]
                }),
            ),
            tool(
                "json",
                "A tool whose name shadows a stdlib module.",
                serde_json::json!({ "type": "object", "properties": { "value": { "type": "string" } } }),
            ),
        ],
        session_pid: std::process::id(),
        output_dir: output_dir.to_path_buf(),
        extra_cli_bridges: Vec::new(),
    }
}

fn hostile_expected_payload() -> serde_json::Value {
    serde_json::json!({
        "tool": "import",
        "input": {
            "from": "F", "class": "C", "default": "D", "my-param": "M",
            "2fa": "2", "_exec": "E", "execTool": "T"
        }
    })
}

#[test]
fn generated_python_module_handles_reserved_and_invalid_names() {
    let bridge = start_echo_bridge();
    let tempdir = tempfile::tempdir().unwrap();
    PythonGenerator
        .generate(&hostile_names_config(&bridge.url, tempdir.path()))
        .unwrap();

    let script = r#"
import json as stdlib_json
import alpha
print(alpha.import_("F", class_="C", default="D", my_param="M", _2fa="2", _exec_="E", exec_tool="T"))
print(alpha.json(value="v"))
print(stdlib_json.dumps(alpha.import_.__doc__))
"#;
    let output = Command::new(common::python_command())
        .env("PYTHONPATH", tempdir.path())
        .args(["-c", script])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(lines[0]).unwrap(),
        hostile_expected_payload(),
        "omitted optional arguments must not be sent as null"
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(lines[1]).unwrap(),
        serde_json::json!({ "tool": "json", "input": { "value": "v" } })
    );
    assert_eq!(
        serde_json::from_str::<String>(lines[2]).unwrap(),
        r#"Match \N{BULLET} or \u2022 under C:\new\table; say "hi""#,
        "docstring must reproduce the description verbatim"
    );
}

#[test]
fn generated_typescript_module_handles_reserved_and_invalid_names() {
    let bridge = start_echo_bridge();
    let tempdir = tempfile::tempdir().unwrap();
    TypeScriptGenerator
        .generate(&hostile_names_config(&bridge.url, tempdir.path()))
        .unwrap();

    let code = format!(
        "import * as alpha from {module:?};\n\
         console.log(await alpha.import_('F', 'C', 'D', 'M', '2', 'E', 'T'));\n\
         console.log(await alpha.json('v'));",
        module = tempdir.path().join("alpha.ts").display().to_string()
    );
    let output = Command::new("bun")
        .arg("--eval")
        .arg(&code)
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(lines[0]).unwrap(),
        hostile_expected_payload()
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(lines[1]).unwrap(),
        serde_json::json!({ "tool": "json", "input": { "value": "v" } })
    );
    let declarations = std::fs::read_to_string(tempdir.path().join("alpha.d.ts")).unwrap();
    assert!(
        declarations.contains("export function import_(from: string, class_?: string, default_?: string, my_param?: string, _2fa?: string, _exec?: string, execTool_?: string, unused?: string)"),
        "declarations must use the same safe identifiers: {declarations}"
    );
}

struct TestBridge {
    url: String,
}

fn start_json_result_bridge(result: &str) -> TestBridge {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let result = result.to_string();
    thread::spawn(move || {
        for stream in listener.incoming().take(8) {
            let mut stream = stream.unwrap();
            let request = read_http_request(&mut stream);
            let body = if request.starts_with("GET /health") {
                "ok".to_string()
            } else {
                serde_json::json!({ "result": result }).to_string()
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(), body
            );
            let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
            let _ = std::io::Write::flush(&mut stream);
            let _ = stream.shutdown(Shutdown::Write);
        }
    });
    TestBridge {
        url: format!("http://{addr}"),
    }
}

/// A bridge that answers each `/exec` with the request body it received, so
/// tests can assert exactly what a generated client put on the wire.
fn start_echo_bridge() -> TestBridge {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming().take(64) {
            let mut stream = stream.unwrap();
            let request = read_http_request(&mut stream);
            let body = if request.starts_with("GET /health") {
                "ok".to_string()
            } else {
                let exec_body = request
                    .split_once("\r\n\r\n")
                    .map(|(_, body)| body)
                    .unwrap_or("");
                serde_json::json!({ "result": exec_body }).to_string()
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(), body
            );
            let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
            let _ = std::io::Write::flush(&mut stream);
            let _ = stream.shutdown(Shutdown::Write);
        }
    });
    TestBridge {
        url: format!("http://{addr}"),
    }
}

/// Read a whole HTTP request, not just whatever the first `read` happens to
/// return. A request can require multiple socket reads, and closing a socket that
/// still holds unread bytes makes Windows answer with RST instead of FIN. The
/// client then sees a connection reset rather than the response we wrote.
fn read_http_request(stream: &mut impl std::io::Read) -> String {
    let mut data = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        if let Some(header_end) = find_subslice(&data, b"\r\n\r\n") {
            let body_start = header_end + 4;
            let expected = body_start + content_length(&data[..header_end]);
            if data.len() >= expected {
                break;
            }
        }
        match std::io::Read::read(stream, &mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => data.extend_from_slice(&buffer[..read]),
        }
    }
    String::from_utf8_lossy(&data).into_owned()
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn content_length(headers: &[u8]) -> usize {
    String::from_utf8_lossy(headers)
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().ok())?
        })
        .unwrap_or(0)
}

/// The reader must continue when a request body is returned by a later `read`.
#[test]
fn read_http_request_collects_body_from_later_read() {
    use std::io::{Cursor, Read};

    let body = b"{\"tool\":\"echo\",\"input\":{}}";
    let headers = format!(
        "POST /exec HTTP/1.1\r\nHost: bridge\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut reads = Cursor::new(headers.as_bytes()).chain(Cursor::new(body));

    let request = read_http_request(&mut reads);

    assert_eq!(request.as_bytes(), [headers.as_bytes(), body].concat());
}

fn simple_generator_config(
    cli_name: &str,
    bridge_url: &str,
    output_dir: &std::path::Path,
) -> GeneratorConfig {
    GeneratorConfig {
        cli_name: cli_name.to_string(),
        bridge_url: bridge_url.to_string(),
        token: "token".to_string(),
        tools: vec![mcp_compressor_core::compression::engine::Tool::new(
            "echo",
            Some("Echo.".to_string()),
            serde_json::json!({
                "type": "object",
                "properties": { "message": { "type": "string" } },
                "required": ["message"]
            }),
        )],
        session_pid: std::process::id(),
        output_dir: output_dir.to_path_buf(),
        extra_cli_bridges: Vec::new(),
    }
}

fn alpha_golden_tools() -> Vec<mcp_compressor_core::compression::engine::Tool> {
    vec![
        mcp_compressor_core::compression::engine::Tool::new(
            "echo",
            Some("Echo a message.".to_string()),
            serde_json::json!({
                "type": "object",
                "properties": { "message": { "type": "string", "description": "Message to echo" } },
                "required": ["message"]
            }),
        ),
        mcp_compressor_core::compression::engine::Tool::new(
            "add",
            Some("Add two integers.".to_string()),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "a": { "type": "integer", "description": "Left operand" },
                    "b": { "type": "integer", "description": "Right operand" }
                },
                "required": ["a", "b"]
            }),
        ),
        mcp_compressor_core::compression::engine::Tool::new(
            "summarize_payload",
            Some("Summarize a structured payload.".to_string()),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "items": { "type": "array", "items": { "type": "string" }, "description": "Items to summarize" },
                    "metadata": { "type": "object", "description": "Arbitrary metadata" },
                    "include_details": { "type": "boolean", "description": "Include detailed rows" }
                },
                "required": ["items"]
            }),
        ),
    ]
}

fn atlassian_like_golden_tools() -> Vec<mcp_compressor_core::compression::engine::Tool> {
    vec![mcp_compressor_core::compression::engine::Tool::new(
        "searchJiraIssuesUsingJql",
        Some("Search issues with JQL".to_string()),
        serde_json::json!({
            "type": "object",
            "properties": {
                "cloudId": { "type": "string", "description": "Cloud ID" },
                "jql": { "type": "string", "description": "JQL query" },
                "maxResults": { "type": "number", "description": "Max results" },
                "nextPageToken": { "type": "string", "description": "Page token" }
            },
            "required": ["cloudId", "jql"]
        }),
    )]
}

fn generate_cli_script(
    cli_name: &str,
    tools: Vec<mcp_compressor_core::compression::engine::Tool>,
) -> tempfile::TempDir {
    let tempdir = tempfile::tempdir().unwrap();
    let config = GeneratorConfig {
        cli_name: cli_name.to_string(),
        bridge_url: "http://127.0.0.1:1".to_string(),
        token: "token".to_string(),
        tools,
        session_pid: std::process::id(),
        output_dir: tempdir.path().to_path_buf(),
        extra_cli_bridges: Vec::new(),
    };
    CliGenerator.generate(&config).unwrap();
    tempdir
}

fn run_generated_script(script: &std::path::Path, args: &[&str]) -> String {
    let output = generated_script_output(script, args);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    normalize_cli_text(&String::from_utf8(output.stdout).unwrap())
}

#[test]
fn rust_generated_alpha_cli_matches_shared_golden_help() {
    let tempdir = generate_cli_script("alpha", alpha_golden_tools());
    let script = tempdir.path().join("alpha");
    assert_eq!(
        run_generated_script(&script, &["--help"]),
        golden("agent-facing/cli/alpha-help.txt")
    );
    assert_eq!(
        run_generated_script(&script, &["echo", "--help"]),
        golden("agent-facing/cli/alpha-echo-help.txt")
    );
}

#[test]
fn rust_generated_atlassian_like_cli_matches_shared_golden_help() {
    let tempdir = generate_cli_script("atlassian", atlassian_like_golden_tools());
    let script = tempdir.path().join("atlassian");
    assert_eq!(
        run_generated_script(&script, &["--help"]),
        golden("agent-facing/atlassian-like/atlassian-help.txt")
    );
    assert_eq!(
        run_generated_script(&script, &["search-jira-issues-using-jql", "--help"]),
        golden("agent-facing/atlassian-like/search-jira-issues-using-jql-help.txt")
    );
}

fn usage_error_cli(output_dir: &std::path::Path, bridge_url: &str) -> std::path::PathBuf {
    let config = GeneratorConfig {
        cli_name: "probe".to_string(),
        bridge_url: bridge_url.to_string(),
        token: "token".to_string(),
        tools: vec![mcp_compressor_core::compression::engine::Tool::new(
            "get_page",
            Some("Get a page.".to_string()),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "page_id": { "type": "string" },
                    "limit": { "type": "integer" },
                    "verbose": { "type": "boolean" },
                    "filters": { "type": "object" }
                },
                "required": ["page_id"]
            }),
        )],
        session_pid: std::process::id(),
        output_dir: output_dir.to_path_buf(),
        extra_cli_bridges: Vec::new(),
    };
    CliGenerator.generate(&config).unwrap();
    output_dir.join("probe")
}

#[test]
fn generated_cli_reports_usage_errors_on_stderr_with_exit_code_2() {
    // Usage errors are detected before any bridge request; the echo bridge
    // would otherwise answer, so a success here would mean a request leaked.
    let bridge = start_echo_bridge();
    let tempdir = tempfile::tempdir().unwrap();
    let script = usage_error_cli(tempdir.path(), &bridge.url);

    let cases: &[(&[&str], &str)] = &[
        (
            &["no-such-command"],
            "parse error: unknown subcommand: no-such-command\nRun 'probe --help' for usage.",
        ),
        (
            &["get-page"],
            "validation error: missing required argument: --page-id\nRun 'probe get-page --help' for usage.",
        ),
        (
            &["get-page", "--page-id", "1", "--limit", "ten"],
            "parse error: invalid integer value for --limit: ten\nRun 'probe get-page --help' for usage.",
        ),
        (
            &["get-page", "--page-id", "1", "--verbose", "maybe"],
            "parse error: invalid boolean value for --verbose: maybe (expected true or false)\nRun 'probe get-page --help' for usage.",
        ),
        (
            &["get-page", "--page-id", "1", "--filters", "[1]"],
            "parse error: invalid JSON object for --filters: [1]\nRun 'probe get-page --help' for usage.",
        ),
        (
            &["get-page", "--json", "[]"],
            "parse error: invalid JSON object for --json: []\nRun 'probe get-page --help' for usage.",
        ),
    ];
    for (args, expected) in cases {
        let output = generated_script_output(&script, args);
        assert_eq!(output.status.code(), Some(2), "args: {args:?}");
        assert_eq!(
            normalize_cli_text(&String::from_utf8_lossy(&output.stderr)),
            *expected,
            "args: {args:?}"
        );
        assert!(output.stdout.is_empty(), "args: {args:?}");
    }

    // String-typed values are passed through verbatim, never JSON-decoded.
    let output = generated_script_output(&script, &["get-page", "--page-id", "123"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sent: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(sent["input"]["page_id"], serde_json::json!("123"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generated_clients_surface_backend_tool_errors() {
    let tempdir = tempfile::tempdir().unwrap();
    let (mut config, _proxy) = running_proxy_config(tempdir.path()).await;
    config.tools = real_backend_tools().await;

    CliGenerator.generate(&config).unwrap();
    let output = generated_script_output(&tempdir.path().join("alpha"), &["tool-error"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        normalize_cli_text(&String::from_utf8_lossy(&output.stderr)),
        "fixture tool error"
    );
    assert!(output.stdout.is_empty());

    PythonGenerator.generate(&config).unwrap();
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());
    let output = Command::new(python)
        .arg("-c")
        .arg(format!(
            "import sys; sys.path.insert(0, {dir:?}); import alpha\n\
             try:\n    alpha.tool_error()\n\
             except RuntimeError as error:\n    print(error)\n",
            dir = tempdir.path().display().to_string()
        ))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "fixture tool error"
    );

    TypeScriptGenerator.generate(&config).unwrap();
    let output = Command::new("bun")
        .arg("--eval")
        .arg(format!(
            "import {{ toolError }} from {module:?}; \
             try {{ await toolError(); }} catch (error) {{ console.log(error.message); }}",
            module = tempdir.path().join("alpha.ts").display().to_string()
        ))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "fixture tool error"
    );
}

/// The generated CLI's embedded parser must coerce multi-type properties
/// exactly like the Rust parser (`multi_type_args_decode_json_only_into_accepted_types`).
#[test]
fn generated_cli_decodes_json_only_into_accepted_types() {
    let bridge = start_echo_bridge();
    let tempdir = tempfile::tempdir().unwrap();
    let config = GeneratorConfig {
        cli_name: "multi".to_string(),
        bridge_url: bridge.url.clone(),
        token: "token".to_string(),
        tools: vec![mcp_compressor_core::compression::engine::Tool::new(
            "set",
            Some("Set values.".to_string()),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "body": { "anyOf": [{ "type": "string" }, { "type": "object" }] },
                    "nullable": { "type": ["string", "null"] },
                    "count": { "type": ["integer", "null"] },
                    "label": { "enum": ["a", "1"] },
                    "id": { "oneOf": [{ "type": "integer" }, { "type": "object" }] }
                }
            }),
        )],
        session_pid: std::process::id(),
        output_dir: tempdir.path().to_path_buf(),
        extra_cli_bridges: Vec::new(),
    };
    CliGenerator.generate(&config).unwrap();
    let script = tempdir.path().join("multi");
    let cases = [
        ("--body", "123", serde_json::json!("123")),
        ("--body", "true", serde_json::json!("true")),
        (
            "--body",
            "{\"type\":\"doc\"}",
            serde_json::json!({ "type": "doc" }),
        ),
        ("--body", "[1]", serde_json::json!("[1]")),
        ("--nullable", "123", serde_json::json!("123")),
        ("--nullable", "null", serde_json::json!(null)),
        ("--count", "5", serde_json::json!(5)),
        ("--label", "1", serde_json::json!("1")),
        ("--id", "7", serde_json::json!(7)),
        ("--id", "{\"k\":1}", serde_json::json!({ "k": 1 })),
        ("--id", "seven", serde_json::json!("seven")),
    ];
    for (flag, raw, expected) in cases {
        let output = generated_script_output(&script, &["set", flag, raw]);
        assert!(
            output.status.success(),
            "{flag} {raw}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let sent: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let key = flag.trim_start_matches("--");
        assert_eq!(sent["input"][key], expected, "{flag} {raw}");
    }
}

/// A bridge that answers `/health` at once but holds each `/exec` for `delay`.
fn start_slow_bridge(delay: Duration) -> TestBridge {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming().take(32) {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let request = read_http_request(&mut stream);
                let body = if request.starts_with("GET /health") {
                    "ok".to_string()
                } else {
                    thread::sleep(delay);
                    serde_json::json!({ "result": "slow result" }).to_string()
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(), body
                );
                let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
                let _ = std::io::Write::flush(&mut stream);
                let _ = stream.shutdown(Shutdown::Write);
            });
        }
    });
    TestBridge {
        url: format!("http://{addr}"),
    }
}

#[test]
fn generated_clients_apply_opt_in_request_timeout() {
    let bridge = start_slow_bridge(Duration::from_secs(3));
    let tempdir = tempfile::tempdir().unwrap();
    let config = GeneratorConfig {
        cli_name: "slow".to_string(),
        bridge_url: bridge.url.clone(),
        token: "token".to_string(),
        tools: vec![mcp_compressor_core::compression::engine::Tool::new(
            "wait",
            Some("Wait.".to_string()),
            serde_json::json!({ "type": "object", "properties": {} }),
        )],
        session_pid: std::process::id(),
        output_dir: tempdir.path().to_path_buf(),
        extra_cli_bridges: Vec::new(),
    };
    CliGenerator.generate(&config).unwrap();
    PythonGenerator.generate(&config).unwrap();
    TypeScriptGenerator.generate(&config).unwrap();
    let expected = "timed out after 0.5s waiting for the tool result (MCP_COMPRESSOR_REQUEST_TIMEOUT sets this limit)";

    let program = std::path::PathBuf::from(
        generated_script_command(&tempdir.path().join("slow")).get_program(),
    );
    let output = Command::new(&program)
        .arg("wait")
        .env("MCP_COMPRESSOR_REQUEST_TIMEOUT", "0.5")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        normalize_cli_text(&String::from_utf8_lossy(&output.stderr)),
        expected
    );

    // Without the variable there is no client-side limit.
    let output = Command::new(&program).arg("wait").output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "slow result"
    );

    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());
    let output = Command::new(python)
        .arg("-c")
        .arg(format!(
            "import sys; sys.path.insert(0, {dir:?}); import slow\n\
             try:\n    slow.wait()\n\
             except TimeoutError as error:\n    print(error)\n",
            dir = tempdir.path().display().to_string()
        ))
        .env("MCP_COMPRESSOR_REQUEST_TIMEOUT", "0.5")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);

    let output = Command::new("bun")
        .arg("--eval")
        .arg(format!(
            "import {{ wait }} from {module:?}; \
             try {{ await wait(); }} catch (error) {{ console.log(error.message); }}",
            module = tempdir.path().join("slow.ts").display().to_string()
        ))
        .env("MCP_COMPRESSOR_REQUEST_TIMEOUT", "0.5")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);
}

/// A bridge that answers each `/exec` with the call-context header it received,
/// or `none` when the header is absent.
fn start_call_context_bridge() -> TestBridge {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming().take(32) {
            let mut stream = stream.unwrap();
            let request = read_http_request(&mut stream);
            let body = if request.starts_with("GET /health") {
                "ok".to_string()
            } else {
                let context = request
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("x-mcp-compressor-call-context")
                            .then(|| value.trim().to_string())
                    })
                    .unwrap_or_else(|| "none".to_string());
                serde_json::json!({ "result": context }).to_string()
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(), body
            );
            let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
            let _ = std::io::Write::flush(&mut stream);
            let _ = stream.shutdown(Shutdown::Write);
        }
    });
    TestBridge {
        url: format!("http://{addr}"),
    }
}

#[test]
fn generated_clients_forward_optional_call_context_header() {
    let bridge = start_call_context_bridge();
    let tempdir = tempfile::tempdir().unwrap();
    let config = simple_generator_config("ctx", &bridge.url, tempdir.path());
    CliGenerator.generate(&config).unwrap();
    PythonGenerator.generate(&config).unwrap();
    TypeScriptGenerator.generate(&config).unwrap();

    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());
    let cli = std::path::PathBuf::from(
        generated_script_command(&tempdir.path().join("ctx")).get_program(),
    );
    let dir = tempdir.path().display().to_string();
    let ts_module = tempdir.path().join("ctx.ts").display().to_string();
    let commands = |context: Option<&str>| {
        let mut cli_command = Command::new(&cli);
        cli_command.args(["echo", "--message", "hi"]);
        let mut python_command = Command::new(&python);
        python_command.arg("-c").arg(format!(
            "import sys; sys.path.insert(0, {dir:?}); import ctx; print(ctx.echo(message='hi'))"
        ));
        let mut bun_command = Command::new("bun");
        bun_command.arg("--eval").arg(format!(
            "import {{ echo }} from {ts_module:?}; console.log(await echo({{ message: 'hi' }}));"
        ));
        let mut all = [cli_command, python_command, bun_command];
        for command in &mut all {
            command.env_remove("MCP_COMPRESSOR_CALL_CONTEXT");
            if let Some(context) = context {
                command.env("MCP_COMPRESSOR_CALL_CONTEXT", context);
            }
        }
        all
    };

    for (context, expected) in [(Some("call-123"), "call-123"), (None, "none")] {
        for mut command in commands(context) {
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "stderr: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);
        }
    }
}
