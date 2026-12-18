mod common;

use common::romcp_command;
use std::collections::HashSet;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::timeout;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

struct McpStdioClient {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    stderr_buf: Arc<Mutex<String>>,
    stderr_task: Option<JoinHandle<()>>,
    next_id: u64,
    stdout_line_count: usize,
}

impl McpStdioClient {
    async fn spawn() -> Self {
        let mut child = romcp_command()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("failed to spawn romcp binary: {e}"));

        let stdin = child.stdin.take().expect("child stdin piped");
        let stdout = child.stdout.take().expect("child stdout piped");
        let stderr = child.stderr.take().expect("child stderr piped");

        let stderr_buf = Arc::new(Mutex::new(String::new()));
        let stderr_buf_clone = Arc::clone(&stderr_buf);
        let stderr_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) => break,
                    Ok(_) => {
                        let mut guard = stderr_buf_clone.lock().await;
                        guard.push_str(&line);
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            child,
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            stderr_buf,
            stderr_task: Some(stderr_task),
            next_id: 1,
            stdout_line_count: 0,
        }
    }

    async fn spawn_and_initialize() -> (Self, Value) {
        let mut client = Self::spawn().await;
        let init_result = client.initialize().await;
        (client, init_result)
    }

    async fn send_raw(&mut self, msg: &Value) {
        let serialized = serde_json::to_string(msg).expect("serialize JSON-RPC message");
        assert!(
            !serialized.contains('\n'),
            "outgoing JSON-RPC line must not contain embedded newlines"
        );
        let stdin = self.stdin.as_mut().expect("stdin already closed");
        stdin
            .write_all(serialized.as_bytes())
            .await
            .expect("write JSON-RPC line to child stdin");
        stdin
            .write_all(b"\n")
            .await
            .expect("write newline to child stdin");
        stdin.flush().await.expect("flush child stdin");
    }

    /// Reads the next non-empty line from stdout and asserts it is valid JSON-RPC 2.0.
    async fn read_jsonrpc_message(&mut self) -> Value {
        let mut line = String::new();
        loop {
            line.clear();
            let n = timeout(REQUEST_TIMEOUT, self.stdout.read_line(&mut line))
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for JSON-RPC response on stdout"))
                .expect("read line from child stdout");

            if n == 0 {
                let stderr = self.stderr_buf.lock().await.clone();
                panic!("romcp stdout closed unexpectedly (EOF). stderr:\n{stderr}");
            }

            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            self.stdout_line_count += 1;
            let parsed: Value = serde_json::from_str(trimmed).unwrap_or_else(|e| {
                panic!("non-JSON stray output detected on stdout: {e}\nline: {trimmed:?}")
            });

            assert_eq!(
                parsed.get("jsonrpc").and_then(Value::as_str),
                Some("2.0"),
                "every stdout JSON line must be a valid JSON-RPC 2.0 message, got: {parsed}"
            );

            let has_response_fields = parsed.get("result").is_some()
                || parsed.get("error").is_some()
                || parsed.get("method").is_some();
            assert!(
                has_response_fields,
                "stdout JSON-RPC message missing result/error/method: {parsed}"
            );

            return parsed;
        }
    }

    /// Sends a JSON-RPC request and returns the matching raw JSON-RPC response envelope.
    async fn request_raw(&mut self, method: &str, params: Option<Value>) -> Value {
        let id = self.next_id;
        self.next_id += 1;

        let mut payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
        });
        if let Some(p) = params {
            payload["params"] = p;
        }

        self.send_raw(&payload).await;

        loop {
            let msg = self.read_jsonrpc_message().await;
            if let Some(resp_id) = msg.get("id") {
                assert_eq!(
                    resp_id.as_u64(),
                    Some(id),
                    "expected response id {id} for {method}, got: {msg}"
                );
                return msg;
            }
            // Server-initiated notification (still validated as valid JSON-RPC 2.0 above); keep reading.
        }
    }

    async fn request(&mut self, method: &str, params: Option<Value>) -> Value {
        let resp = self.request_raw(method, params).await;
        if let Some(err) = resp.get("error") {
            let stderr = self.stderr_buf.lock().await.clone();
            panic!("JSON-RPC request '{method}' returned error: {err}\nstderr:\n{stderr}");
        }
        resp.get("result")
            .cloned()
            .unwrap_or_else(|| panic!("JSON-RPC response for '{method}' missing 'result': {resp}"))
    }

    async fn notify(&mut self, method: &str, params: Option<Value>) {
        let mut payload = json!({
            "jsonrpc": "2.0",
            "method": method,
        });
        if let Some(p) = params {
            payload["params"] = p;
        }
        self.send_raw(&payload).await;
    }

    async fn initialize(&mut self) -> Value {
        let result = self
            .request(
                "initialize",
                Some(json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {
                        "name": "romcp-integration-live",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                })),
            )
            .await;
        self.notify("notifications/initialized", None).await;
        result
    }

    async fn list_tools(&mut self) -> Value {
        self.request("tools/list", Some(json!({}))).await
    }

    async fn list_resources(&mut self) -> Value {
        self.request("resources/list", Some(json!({}))).await
    }

    async fn list_resource_templates(&mut self) -> Value {
        self.request("resources/templates/list", Some(json!({})))
            .await
    }

    async fn read_resource(&mut self, uri: &str) -> Value {
        self.request("resources/read", Some(json!({ "uri": uri })))
            .await
    }

    async fn call_tool_raw(&mut self, name: &str, arguments: Value) -> Value {
        self.request_raw(
            "tools/call",
            Some(json!({
                "name": name,
                "arguments": arguments,
            })),
        )
        .await
    }

    /// Calls a tool, asserts success, and extracts its structured JSON output.
    async fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        let resp = self.call_tool_raw(name, arguments.clone()).await;
        if let Some(err) = resp.get("error") {
            let stderr = self.stderr_buf.lock().await.clone();
            panic!(
                "tool '{name}' with args {arguments} returned JSON-RPC error: {err}\nstderr:\n{stderr}"
            );
        }
        let result = resp
            .get("result")
            .unwrap_or_else(|| panic!("tool '{name}' response missing result: {resp}"));

        assert_ne!(
            result.get("isError").and_then(Value::as_bool),
            Some(true),
            "tool '{name}' returned isError=true: {result}"
        );

        if let Some(structured) = result.get("structuredContent") {
            assert!(
                structured.is_object(),
                "tool '{name}' structuredContent should be an object: {structured}"
            );
            return structured.clone();
        }

        // Fallback if a tool returns JSON text in content[0].text
        let text = result
            .get("content")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|item| item.get("text"))
            .and_then(Value::as_str)
            .unwrap_or_else(|| {
                panic!(
                    "tool '{name}' returned neither structuredContent nor text content: {result}"
                )
            });

        serde_json::from_str(text).unwrap_or_else(|e| {
            panic!("tool '{name}' text content was not valid JSON ({e}): {text}")
        })
    }

    /// Calls a tool and asserts it fails either with a JSON-RPC error or `isError: true`,
    /// returning the error message text.
    async fn call_tool_expect_err(&mut self, name: &str, arguments: Value) -> String {
        let resp = self.call_tool_raw(name, arguments.clone()).await;
        if let Some(err) = resp.get("error") {
            return err.to_string();
        }
        if let Some(result) = resp.get("result")
            && result.get("isError").and_then(Value::as_bool) == Some(true)
        {
            return result.to_string();
        }
        panic!("expected tool '{name}' with args {arguments} to fail, but it succeeded: {resp}");
    }

    async fn shutdown(mut self) {
        // Close stdin so the server exits cleanly on EOF.
        self.stdin.take();

        // Drain any remaining stdout lines and assert they are still valid JSON-RPC (no shutdown logs on stdout!).
        let mut line = String::new();
        loop {
            line.clear();
            let read_res = timeout(Duration::from_secs(5), self.stdout.read_line(&mut line)).await;
            match read_res {
                Ok(Ok(0)) => break,
                Ok(Ok(_)) => {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        let parsed: Value = serde_json::from_str(trimmed).unwrap_or_else(|e| {
                            panic!(
                                "non-JSON stray output on stdout during shutdown: {e}\nline: {trimmed:?}"
                            )
                        });
                        assert_eq!(
                            parsed.get("jsonrpc").and_then(Value::as_str),
                            Some("2.0"),
                            "stray non-JSON-RPC line during shutdown: {parsed}"
                        );
                    }
                }
                Ok(Err(e)) => panic!("error reading stdout during shutdown: {e}"),
                Err(_) => break,
            }
        }

        let status = timeout(Duration::from_secs(10), self.child.wait())
            .await
            .expect("timed out waiting for romcp child to exit cleanly")
            .expect("wait on romcp child");
        assert!(
            status.success(),
            "romcp exited with non-zero status: {status}"
        );

        if let Some(task) = self.stderr_task.take() {
            let _ = timeout(Duration::from_secs(2), task).await;
        }
    }
}

fn first_resource_content(read_res: &Value) -> &Value {
    let contents = read_res
        .get("contents")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("resources/read missing contents array: {read_res}"));
    assert!(
        !contents.is_empty(),
        "resources/read returned empty contents: {read_res}"
    );
    &contents[0]
}

fn populated_feature_entries<'a>(feed: &'a Value, context: &str) -> &'a [Value] {
    let features = feed["features"]
        .as_array()
        .unwrap_or_else(|| panic!("{context} features must be an array: {feed}"));
    assert!(
        features.iter().any(|feature| {
            ["id", "name", "summary"].into_iter().all(|field| {
                feature[field]
                    .as_str()
                    .is_some_and(|value| !value.trim().is_empty())
            })
        }),
        "{context} must contain a feature with an id, name, and summary: {feed}"
    );
    features
}

// =============================================================================
// 1. Handshake & Catalog
// =============================================================================

#[tokio::test]
async fn mcp_handshake_and_catalog() {
    let (mut client, init) = McpStdioClient::spawn_and_initialize().await;

    assert_eq!(
        init["serverInfo"]["name"].as_str(),
        Some("romcp"),
        "unexpected serverInfo: {init}"
    );
    assert_eq!(
        init["serverInfo"]["version"].as_str(),
        Some(env!("CARGO_PKG_VERSION")),
        "serverInfo.version must match the running binary"
    );
    assert!(
        init["capabilities"]["tools"].is_object(),
        "tools capability must be advertised: {init}"
    );
    assert!(
        init["capabilities"]["resources"].is_object(),
        "resources capability must be advertised: {init}"
    );
    assert!(
        init["instructions"]
            .as_str()
            .is_some_and(|s| s.contains("roblox_lookup")),
        "instructions should mention roblox_lookup"
    );

    // tools/list: all 15 tools with inputSchema + outputSchema
    let tools_res = client.list_tools().await;
    let tools = tools_res["tools"]
        .as_array()
        .expect("tools/list must return tools array");
    assert_eq!(
        tools.len(),
        15,
        "expected exactly 15 tools, got {}",
        tools.len()
    );

    let expected_tools: HashSet<&str> = [
        "roblox_lookup",
        "roblox_fetch_url",
        "docs_search",
        "docs_get_page",
        "docs_list_index",
        "docs_latest_features",
        "docs_get_navigation",
        "docs_get_structured",
        "ref_search",
        "ref_get_class",
        "ref_get_enum",
        "ref_get_type_usage",
        "ref_get_hierarchy",
        "ref_get_updates",
        "ref_stats",
    ]
    .into_iter()
    .collect();

    let mut actual_tools = HashSet::new();
    for tool in tools {
        let name = tool["name"].as_str().expect("tool missing name");
        actual_tools.insert(name);
        assert!(
            tool["inputSchema"].is_object(),
            "tool '{name}' missing inputSchema: {tool}"
        );
        assert!(
            tool["outputSchema"].is_object(),
            "tool '{name}' missing outputSchema: {tool}"
        );
        assert_eq!(
            tool["annotations"]["readOnlyHint"].as_bool(),
            Some(true),
            "tool '{name}' should declare readOnlyHint=true"
        );
    }
    assert_eq!(actual_tools, expected_tools);

    // resources/list: 6 static resources
    let resources_res = client.list_resources().await;
    let resources = resources_res["resources"]
        .as_array()
        .expect("resources/list must return resources array");
    assert_eq!(
        resources.len(),
        6,
        "expected exactly 6 static resources, got {}",
        resources.len()
    );
    let expected_uris: HashSet<&str> = [
        "roblox://docs/llms.txt",
        "roblox://docs/reference/engine/llms.txt",
        "roblox://docs/cloud/llms.txt",
        "roblox://docs/reference/engine/deprecated.md",
        "roblox://docs/latest-features.json",
        "roblox://ref/stats",
    ]
    .into_iter()
    .collect();
    let actual_uris: HashSet<&str> = resources
        .iter()
        .map(|r| r["uri"].as_str().expect("resource missing uri"))
        .collect();
    assert_eq!(actual_uris, expected_uris);

    // resources/templates/list: 4 templates
    let templates_res = client.list_resource_templates().await;
    let templates = templates_res["resourceTemplates"]
        .as_array()
        .expect("resources/templates/list must return resourceTemplates array");
    assert_eq!(
        templates.len(),
        4,
        "expected exactly 4 resource templates, got {}",
        templates.len()
    );
    let expected_templates: HashSet<&str> = [
        "roblox://docs/{path}",
        "roblox://ref/class/{name}",
        "roblox://ref/enum/{name}",
        "roblox://ref/updates/{year}",
    ]
    .into_iter()
    .collect();
    let actual_templates: HashSet<&str> = templates
        .iter()
        .map(|t| {
            t["uriTemplate"]
                .as_str()
                .expect("resourceTemplate missing uriTemplate")
        })
        .collect();
    assert_eq!(actual_templates, expected_templates);

    assert!(client.stdout_line_count >= 4);
    client.shutdown().await;
}

/// A client making a bad request should receive a useful error and be able to
/// continue using the same session. Neither request needs upstream data.
#[tokio::test]
async fn stdio_reports_input_errors_without_dropping_session() {
    let (mut client, _) = McpStdioClient::spawn_and_initialize().await;
    let err = client
        .call_tool_expect_err("roblox_lookup", json!({ "symbol": "  " }))
        .await;
    assert!(
        err.contains("symbol must not be empty"),
        "missing diagnostic for an empty lookup: {err}"
    );

    let uri = "roblox://unknown";
    let response = client
        .request_raw("resources/read", Some(json!({ "uri": uri })))
        .await;
    let error = &response["error"];
    assert_eq!(error["code"].as_i64(), Some(-32002), "{response}");
    assert!(
        error["message"].as_str().is_some_and(|m| m.contains(uri)),
        "resource error did not identify the requested URI: {response}"
    );

    let catalog = client.list_tools().await;
    assert!(
        catalog["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == "roblox_lookup")),
        "session should still support catalog discovery"
    );
    client.shutdown().await;
}

// =============================================================================
// 2. Live Creator Docs Tools
// =============================================================================

#[tokio::test]
#[ignore = "requires live Roblox documentation services"]
async fn live_creator_docs_tools() {
    let (mut client, _) = McpStdioClient::spawn_and_initialize().await;

    // docs_search
    let search = client
        .call_tool(
            "docs_search",
            json!({
                "query": "RemoteEvent",
                "limit": 5
            }),
        )
        .await;
    assert_eq!(search["query"].as_str(), Some("RemoteEvent"));
    let search_results = search["results"]
        .as_array()
        .expect("docs_search.results must be array");
    assert!(
        !search_results.is_empty(),
        "docs_search for RemoteEvent returned no results: {search}"
    );
    assert!(search["total_results"].as_u64().unwrap_or(0) > 0);
    assert!(
        search_results[0]["title"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "first docs_search hit missing title"
    );
    assert!(
        search_results[0]["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("https://")),
        "first docs_search hit missing https url"
    );

    // docs_get_page: Humanoid with section "TakeDamage"
    let humanoid_section = client
        .call_tool(
            "docs_get_page",
            json!({
                "path_or_url": "reference/engine/classes/Humanoid",
                "section": "TakeDamage"
            }),
        )
        .await;
    assert_eq!(
        humanoid_section["path"].as_str(),
        Some("reference/engine/classes/Humanoid")
    );
    assert!(
        humanoid_section["section_matched"]
            .as_str()
            .is_some_and(|s| s.to_ascii_lowercase().contains("takedamage")),
        "expected section_matched containing TakeDamage, got: {:?}",
        humanoid_section["section_matched"]
    );
    let section_content = humanoid_section["content"]
        .as_str()
        .expect("docs_get_page content must be string");
    assert!(
        section_content.contains("TakeDamage"),
        "Humanoid TakeDamage section should mention TakeDamage"
    );
    assert!(
        humanoid_section["headings"]
            .as_array()
            .is_some_and(|h| !h.is_empty()),
        "Humanoid page should report headings"
    );

    // docs_get_page: Open Cloud page where HTML returns 502 but `.md` works!
    let cloud_accounts = client
        .call_tool(
            "docs_get_page",
            json!({
                "path_or_url": "cloud/reference/features/accounts"
            }),
        )
        .await;
    assert_eq!(
        cloud_accounts["path"].as_str(),
        Some("cloud/reference/features/accounts")
    );
    assert_eq!(
        cloud_accounts["source_format"].as_str(),
        Some("markdown"),
        "Open Cloud accounts page should be served via direct .md endpoint: {cloud_accounts}"
    );
    let accounts_content = cloud_accounts["content"]
        .as_str()
        .expect("cloud accounts content must be string");
    assert!(
        accounts_content.len() > 100,
        "cloud/reference/features/accounts content unexpectedly short ({} chars)",
        accounts_content.len()
    );

    // docs_list_index: engine, cloud, deprecated
    for kind in ["engine", "cloud", "deprecated"] {
        let index = client
            .call_tool(
                "docs_list_index",
                json!({
                    "kind": kind,
                    "limit": 10
                }),
            )
            .await;
        assert_eq!(index["kind"].as_str(), Some(kind));
        assert!(
            index["total_entries"].as_u64().unwrap_or(0) > 0,
            "docs_list_index({kind}) total_entries should be > 0"
        );
        assert!(
            index["matched_entries"].as_u64().unwrap_or(0) > 0,
            "docs_list_index({kind}) matched_entries should be > 0"
        );
        let entries = index["entries"]
            .as_array()
            .expect("docs_list_index entries must be array");
        assert!(
            !entries.is_empty(),
            "docs_list_index({kind}) returned empty entries"
        );
        assert!(
            entries.len() <= 10,
            "docs_list_index({kind}) exceeded limit=10"
        );
    }

    // docs_latest_features
    let features = client.call_tool("docs_latest_features", json!({})).await;
    let entries = populated_feature_entries(&features, "docs_latest_features");
    assert!(
        features["schema_version"].as_u64().is_some_and(|v| v > 0),
        "docs_latest_features should expose the upstream schema version"
    );
    assert!(
        features["updated_at"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty()),
        "docs_latest_features should expose the upstream update date"
    );
    assert_eq!(
        features["total_features"].as_u64(),
        Some(entries.len() as u64),
        "unfiltered output should include the complete feature list"
    );
    assert_eq!(
        features["matched_features"].as_u64(),
        features["total_features"].as_u64(),
        "unfiltered output should match every feature"
    );
    assert!(
        features["areas"].as_array().is_some_and(|a| !a.is_empty()),
        "docs_latest_features areas should be non-empty"
    );

    // docs_get_navigation: engine
    let nav = client
        .call_tool(
            "docs_get_navigation",
            json!({
                "section_path": "engine"
            }),
        )
        .await;
    assert!(
        nav["build_id"].as_str().is_some_and(|s| !s.is_empty()),
        "docs_get_navigation build_id must be non-empty"
    );
    assert!(
        nav["source_url"]
            .as_str()
            .is_some_and(|u| u.contains("/_next/data/")),
        "docs_get_navigation source_url should use _next/data: {:?}",
        nav["source_url"]
    );
    assert!(
        !nav["navigation_content"].is_null() || !nav["menu_data"].is_null(),
        "docs_get_navigation should return navigation_content or menu_data"
    );

    // docs_get_structured: reference/engine/classes/Humanoid
    let structured = client
        .call_tool(
            "docs_get_structured",
            json!({
                "path_or_url": "reference/engine/classes/Humanoid"
            }),
        )
        .await;
    assert_eq!(
        structured["path"].as_str(),
        Some("reference/engine/classes/Humanoid")
    );
    assert_eq!(
        structured["has_api_reference"].as_bool(),
        Some(true),
        "Humanoid structured page must include apiReference"
    );
    assert!(
        structured["build_id"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "structured page build_id must be non-empty"
    );
    assert!(
        structured["data"].is_object(),
        "structured page data must be JSON object"
    );

    client.shutdown().await;
}

// =============================================================================
// 3. Live Roblox API Reference (`ref_*`) Tools
// =============================================================================

#[tokio::test]
#[ignore = "requires live Roblox documentation services"]
async fn live_refdb_tools() {
    let (mut client, _) = McpStdioClient::spawn_and_initialize().await;

    // ref_stats
    let stats = client.call_tool("ref_stats", json!({})).await;
    assert!(
        stats["classes_present"].as_u64().unwrap_or(0) > 500,
        "expected > 500 present classes, got: {stats}"
    );
    assert!(stats["properties"].as_u64().unwrap_or(0) > 1_000);
    assert!(stats["functions"].as_u64().unwrap_or(0) > 1_000);
    assert!(stats["enums_present"].as_u64().unwrap_or(0) > 100);
    assert!(stats["enum_items"].as_u64().unwrap_or(0) > 1_000);
    assert!(stats["types"].as_u64().unwrap_or(0) > 10);
    assert!(
        stats["known_tags"]
            .as_array()
            .is_some_and(|t| t.iter().any(|v| v.as_str() == Some("Service"))),
        "known_tags should include Service"
    );
    assert!(
        stats["known_security_levels"]
            .as_array()
            .is_some_and(|s| !s.is_empty())
    );

    // ref_search: keyword
    let kw_search = client
        .call_tool(
            "ref_search",
            json!({
                "query": "Humanoid",
                "limit": 10
            }),
        )
        .await;
    let kw_hits = kw_search["hits"]
        .as_array()
        .expect("ref_search hits must be array");
    assert!(!kw_hits.is_empty());
    assert_eq!(kw_hits[0]["full_name"].as_str(), Some("Humanoid"));
    assert_eq!(kw_hits[0]["kind"].as_str(), Some("Class"));

    // ref_search: filtered by security
    let sec_search = client
        .call_tool(
            "ref_search",
            json!({
                "security": "PluginSecurity",
                "limit": 10
            }),
        )
        .await;
    assert!(sec_search["total_matches"].as_u64().unwrap_or(0) > 0);
    let sec_hits = sec_search["hits"].as_array().unwrap();
    assert!(!sec_hits.is_empty());
    for hit in sec_hits {
        let sec = hit["security"].as_str().unwrap_or_default();
        assert!(
            sec.contains("PluginSecurity"),
            "expected PluginSecurity in hit security '{sec}': {hit}"
        );
    }

    // ref_search: filtered by tags
    let tag_search = client
        .call_tool(
            "ref_search",
            json!({
                "tags": ["Service"],
                "kinds": ["Class"],
                "limit": 10
            }),
        )
        .await;
    assert!(tag_search["total_matches"].as_u64().unwrap_or(0) > 20);
    for hit in tag_search["hits"].as_array().unwrap() {
        assert_eq!(hit["kind"].as_str(), Some("Class"));
        let tags = hit["tags"].as_array().unwrap();
        assert!(
            tags.iter().any(|t| t.as_str() == Some("Service")),
            "hit missing Service tag: {hit}"
        );
    }

    // ref_search: filtered by value_type
    let vt_search = client
        .call_tool(
            "ref_search",
            json!({
                "value_type": "Vector3",
                "kinds": ["Property"],
                "limit": 10
            }),
        )
        .await;
    assert!(vt_search["total_matches"].as_u64().unwrap_or(0) > 20);
    let vt_hits = vt_search["hits"].as_array().unwrap();
    assert!(!vt_hits.is_empty());
    for hit in vt_hits {
        assert_eq!(hit["kind"].as_str(), Some("Property"));
        assert!(
            hit["summary"]
                .as_str()
                .is_some_and(|s| s.contains("Vector3")),
            "expected Vector3 in property summary: {hit}"
        );
    }

    // ref_get_class: Part with include_inherited: true
    let part = client
        .call_tool(
            "ref_get_class",
            json!({
                "name": "Part",
                "include_inherited": true
            }),
        )
        .await;
    assert_eq!(part["class"]["name"].as_str(), Some("Part"));
    let inherited = part["inherited"]
        .as_array()
        .expect("Part with include_inherited=true must include inherited array");
    assert!(
        inherited
            .iter()
            .any(|g| g["class_name"].as_str() == Some("BasePart")),
        "Part inherited groups should include BasePart"
    );
    assert!(
        inherited
            .iter()
            .any(|g| g["class_name"].as_str() == Some("Instance")),
        "Part inherited groups should include Instance"
    );

    // ref_get_class: Instance with member_filter="AttributeChanged", include_docs=true, include_history=true
    let instance_attr = client
        .call_tool(
            "ref_get_class",
            json!({
                "name": "Instance",
                "member_filter": "AttributeChanged",
                "include_docs": true,
                "include_history": true
            }),
        )
        .await;
    assert_eq!(instance_attr["class"]["name"].as_str(), Some("Instance"));
    let events = instance_attr["events"]
        .as_array()
        .expect("Instance events must be array");
    assert!(
        events
            .iter()
            .any(|e| e["name"].as_str() == Some("AttributeChanged")),
        "Instance filtered by AttributeChanged should include AttributeChanged event"
    );

    let html_docs = &instance_attr["html_docs"];
    assert!(
        html_docs.is_object(),
        "Instance with include_docs=true must include html_docs"
    );
    let member_docs = html_docs["member_docs"]
        .as_array()
        .expect("html_docs.member_docs must be array");
    let attr_doc = member_docs
        .iter()
        .find(|m| m["member_name"].as_str() == Some("AttributeChanged"))
        .unwrap_or_else(|| {
            panic!("html_docs.member_docs missing AttributeChanged: {member_docs:?}")
        });
    assert!(
        attr_doc["docs_markdown"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "AttributeChanged docs_markdown should be non-empty"
    );

    let code_samples = attr_doc["code_samples"]
        .as_array()
        .expect("AttributeChanged code_samples must be array");
    assert!(
        !code_samples.is_empty(),
        "AttributeChanged should have at least one code sample on robloxapi.github.io/ref"
    );
    for sample in code_samples {
        let code = sample.as_str().expect("code sample must be string");
        assert!(!code.trim().is_empty(), "code sample must not be empty");
        // Verify Chroma line-number gutter garbage (e.g. `1\n2\n3\n4` or `12345`) was stripped cleanly.
        let lines: Vec<&str> = code.lines().collect();
        let leading_number_only_lines = lines
            .iter()
            .take_while(|l| {
                let t = l.trim();
                !t.is_empty() && t.chars().all(|c| c.is_ascii_digit())
            })
            .count();
        assert_eq!(
            leading_number_only_lines, 0,
            "code sample appears to contain line-number gutter garbage:\n{code}"
        );
        assert!(
            !code.contains("_lntd") && !code.contains("<td") && !code.contains("</td>"),
            "code sample should not contain raw Chroma HTML table markup:\n{code}"
        );
    }
    assert!(
        code_samples.iter().any(|s| {
            s.as_str()
                .is_some_and(|c| c.contains("AttributeChanged") || c.contains("SetAttribute"))
        }),
        "expected AttributeChanged code sample to reference AttributeChanged or SetAttribute: {code_samples:?}"
    );
    assert!(
        html_docs["history"]
            .as_array()
            .is_some_and(|h| !h.is_empty())
            || attr_doc["history"]
                .as_array()
                .is_some_and(|h| !h.is_empty()),
        "Instance with include_history=true should return history entries"
    );

    // ref_get_enum: Material with include_docs: true
    let material = client
        .call_tool(
            "ref_get_enum",
            json!({
                "name": "Material",
                "include_docs": true
            }),
        )
        .await;
    assert_eq!(material["enum"]["name"].as_str(), Some("Material"));
    let mat_items = material["items"]
        .as_array()
        .expect("Material items must be array");
    assert!(mat_items.len() > 20);
    assert!(
        mat_items
            .iter()
            .any(|i| i["name"].as_str() == Some("Plastic")),
        "Enum.Material should contain Plastic"
    );
    assert!(
        material["html_docs"].is_object(),
        "Material with include_docs=true should include html_docs"
    );

    // ref_get_type_usage: Vector3
    let usage = client
        .call_tool(
            "ref_get_type_usage",
            json!({
                "type_name": "Vector3",
                "limit": 20
            }),
        )
        .await;
    assert_eq!(usage["type_name"].as_str(), Some("Vector3"));
    assert!(usage["total_matches"].as_u64().unwrap_or(0) > 50);
    let usages = usage["usages"]
        .as_array()
        .expect("ref_get_type_usage usages must be array");
    assert!(!usages.is_empty());
    assert!(usages.len() <= 20);

    // ref_get_hierarchy: BasePart
    let hierarchy = client
        .call_tool(
            "ref_get_hierarchy",
            json!({
                "class_name": "BasePart",
                "max_depth": 2
            }),
        )
        .await;
    assert_eq!(hierarchy["class_name"].as_str(), Some("BasePart"));
    assert_eq!(hierarchy["services_only"].as_bool(), Some(false));
    let ancestors = hierarchy["ancestors"]
        .as_array()
        .expect("BasePart hierarchy must include ancestors");
    assert!(
        ancestors.iter().any(|a| a.as_str() == Some("Instance")),
        "BasePart ancestors should include Instance: {ancestors:?}"
    );
    let tree = hierarchy["tree"]
        .as_array()
        .expect("BasePart hierarchy must include tree");
    assert_eq!(tree[0]["name"].as_str(), Some("BasePart"));
    assert!(
        tree[0]["children"]
            .as_array()
            .is_some_and(|c| !c.is_empty()),
        "BasePart should have child classes in tree"
    );

    // ref_get_hierarchy: services_only: true
    let services = client
        .call_tool(
            "ref_get_hierarchy",
            json!({
                "services_only": true
            }),
        )
        .await;
    assert_eq!(services["services_only"].as_bool(), Some(true));
    let service_list = services["services"]
        .as_array()
        .expect("services_only=true must return services array");
    assert!(service_list.len() > 50);
    assert!(
        service_list
            .iter()
            .any(|s| s["name"].as_str() == Some("TweenService")),
        "services list should include TweenService"
    );

    // ref_get_updates: default RSS
    let updates_rss = client
        .call_tool("ref_get_updates", json!({ "limit": 5 }))
        .await;
    assert!(
        updates_rss["source_url"]
            .as_str()
            .is_some_and(|u| u.ends_with("/updates/index.xml")),
        "default ref_get_updates should fetch RSS index.xml: {:?}",
        updates_rss["source_url"]
    );
    assert!(
        updates_rss["updates"]
            .as_array()
            .is_some_and(|u| !u.is_empty()),
        "default ref_get_updates should return updates"
    );

    // ref_get_updates: include_diffs: true
    let updates_diffs = client
        .call_tool(
            "ref_get_updates",
            json!({
                "include_diffs": true,
                "limit": 3,
                "max_changes_per_update": 10
            }),
        )
        .await;
    assert!(
        updates_diffs["source_url"]
            .as_str()
            .is_some_and(|u| u.ends_with("/updates/index.html")),
        "include_diffs=true should fetch HTML index.html: {:?}",
        updates_diffs["source_url"]
    );
    let diff_entries = updates_diffs["updates"].as_array().unwrap();
    assert!(!diff_entries.is_empty());
    assert!(
        diff_entries
            .iter()
            .any(|u| u["changes"].as_array().is_some_and(|c| !c.is_empty())),
        "include_diffs=true should include parsed API diff changes"
    );

    // ref_get_updates: year: 2026
    let updates_2026 = client
        .call_tool(
            "ref_get_updates",
            json!({
                "year": 2026,
                "limit": 5,
                "max_changes_per_update": 10
            }),
        )
        .await;
    assert!(
        updates_2026["source_url"]
            .as_str()
            .is_some_and(|u| u.contains("/updates/2026")),
        "year=2026 should fetch 2026 archive: {:?}",
        updates_2026["source_url"]
    );
    assert!(
        updates_2026["updates"]
            .as_array()
            .is_some_and(|u| !u.is_empty()),
        "year=2026 archive should return updates"
    );

    client.shutdown().await;
}

// =============================================================================
// 4. Live Unified Lookup & URL Fetch Tools
// =============================================================================

#[tokio::test]
#[ignore = "requires live Roblox documentation services"]
async fn live_unified_and_url_tools() {
    let (mut client, _) = McpStdioClient::spawn_and_initialize().await;

    // roblox_lookup: Humanoid (class)
    let humanoid = client
        .call_tool("roblox_lookup", json!({ "symbol": "Humanoid" }))
        .await;
    assert_eq!(humanoid["resolved_as"].as_str(), Some("class"));
    assert_eq!(
        humanoid["ref_class"]["class"]["name"].as_str(),
        Some("Humanoid")
    );
    assert!(
        humanoid["docs_page"]["content"]
            .as_str()
            .is_some_and(|c| !c.is_empty()),
        "Humanoid lookup should include Creator Docs page"
    );

    // roblox_lookup: TweenService:Create (class_member)
    let tween_create = client
        .call_tool("roblox_lookup", json!({ "symbol": "TweenService:Create" }))
        .await;
    assert_eq!(tween_create["resolved_as"].as_str(), Some("class_member"));
    assert_eq!(
        tween_create["ref_class"]["class"]["name"].as_str(),
        Some("TweenService")
    );
    assert!(
        tween_create["ref_class"]["functions"]
            .as_array()
            .is_some_and(|fs| fs.iter().any(|f| f["name"].as_str() == Some("Create"))),
        "TweenService:Create should resolve Create function in ref_class"
    );
    assert!(
        tween_create["docs_page"]["content"]
            .as_str()
            .is_some_and(|c| c.contains("Create")),
        "TweenService:Create should include Creator Docs section mentioning Create"
    );

    // roblox_lookup: Enum.Material (enum)
    let enum_mat = client
        .call_tool("roblox_lookup", json!({ "symbol": "Enum.Material" }))
        .await;
    assert_eq!(enum_mat["resolved_as"].as_str(), Some("enum"));
    assert_eq!(
        enum_mat["ref_enum"]["enum"]["name"].as_str(),
        Some("Material")
    );
    assert!(
        enum_mat["docs_page"]["content"]
            .as_str()
            .is_some_and(|c| !c.is_empty()),
        "Enum.Material lookup should include Creator Docs page"
    );

    // roblox_lookup: Vector3 (datatype)
    let vec3 = client
        .call_tool("roblox_lookup", json!({ "symbol": "Vector3" }))
        .await;
    assert_eq!(vec3["resolved_as"].as_str(), Some("datatype"));
    assert_eq!(
        vec3["ref_type_usage"]["type_name"].as_str(),
        Some("Vector3")
    );
    assert!(
        vec3["docs_page"]["content"]
            .as_str()
            .is_some_and(|c| !c.is_empty()),
        "Vector3 lookup should include Creator Docs datatype page"
    );

    // roblox_lookup: task.spawn (library_member)
    let task_spawn = client
        .call_tool("roblox_lookup", json!({ "symbol": "task.spawn" }))
        .await;
    assert_eq!(task_spawn["resolved_as"].as_str(), Some("library_member"));
    assert!(
        task_spawn["docs_page"]["content"]
            .as_str()
            .is_some_and(|c| c.contains("spawn")),
        "task.spawn lookup should include Creator Docs library section mentioning spawn"
    );

    // roblox_fetch_url: allowed Creator Docs URL
    let cloud_url = client
        .call_tool(
            "roblox_fetch_url",
            json!({
                "url": "https://create.roblox.com/docs/cloud",
                "max_chars": 4000
            }),
        )
        .await;
    assert_eq!(cloud_url["source"].as_str(), Some("creator_docs"));
    assert!(
        cloud_url["content"].as_str().is_some_and(|c| c.len() > 100),
        "roblox_fetch_url(create.roblox.com/docs/cloud) returned empty/short content"
    );

    // roblox_fetch_url: allowed robloxapi.github.io/ref URL
    let ref_part_url = client
        .call_tool(
            "roblox_fetch_url",
            json!({
                "url": "https://robloxapi.github.io/ref/class/Part.html",
                "max_chars": 4000
            }),
        )
        .await;
    assert_eq!(ref_part_url["source"].as_str(), Some("roblox_api_ref"));
    assert!(
        ref_part_url["content"]
            .as_str()
            .is_some_and(|c| c.contains("Part")),
        "roblox_fetch_url(ref/class/Part.html) should mention Part"
    );

    // roblox_fetch_url: MUST reject disallowed host & disallowed path on create.roblox.com
    let err_example = client
        .call_tool_expect_err(
            "roblox_fetch_url",
            json!({ "url": "https://example.com/docs" }),
        )
        .await;
    assert!(
        err_example.to_ascii_lowercase().contains("disallowed") || err_example.contains("-32602"),
        "expected disallowed URL rejection for example.com, got: {err_example}"
    );

    let err_dashboard = client
        .call_tool_expect_err(
            "roblox_fetch_url",
            json!({ "url": "https://create.roblox.com/dashboard" }),
        )
        .await;
    assert!(
        err_dashboard.to_ascii_lowercase().contains("disallowed")
            || err_dashboard.contains("-32602"),
        "expected disallowed URL rejection for create.roblox.com/dashboard, got: {err_dashboard}"
    );

    client.shutdown().await;
}

// =============================================================================
// 5. Live MCP Resources Read (Static + Templates)
// =============================================================================

#[tokio::test]
#[ignore = "requires live Roblox documentation services"]
async fn live_resources_read() {
    let (mut client, _) = McpStdioClient::spawn_and_initialize().await;

    // Static resource: roblox://ref/stats
    let stats_res = client.read_resource("roblox://ref/stats").await;
    let stats_item = first_resource_content(&stats_res);
    assert_eq!(stats_item["uri"].as_str(), Some("roblox://ref/stats"));
    assert_eq!(stats_item["mimeType"].as_str(), Some("application/json"));
    let stats_json: Value = serde_json::from_str(
        stats_item["text"]
            .as_str()
            .expect("roblox://ref/stats missing text"),
    )
    .expect("roblox://ref/stats text must be valid JSON");
    assert!(stats_json["classes_present"].as_u64().unwrap_or(0) > 500);

    // Static resource: roblox://docs/latest-features.json
    let latest_res = client
        .read_resource("roblox://docs/latest-features.json")
        .await;
    let latest_item = first_resource_content(&latest_res);
    assert_eq!(
        latest_item["uri"].as_str(),
        Some("roblox://docs/latest-features.json")
    );
    assert_eq!(latest_item["mimeType"].as_str(), Some("application/json"));
    let latest_json: Value = serde_json::from_str(
        latest_item["text"]
            .as_str()
            .expect("latest-features.json missing text"),
    )
    .expect("latest-features.json text must be valid JSON");
    assert!(
        latest_json["schemaVersion"].as_u64().is_some_and(|v| v > 0),
        "latest-features.json should preserve the raw schemaVersion"
    );
    assert!(
        latest_json["updatedAt"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty()),
        "latest-features.json should preserve the raw updatedAt"
    );
    populated_feature_entries(&latest_json, "latest-features.json");

    // Template resource: roblox://docs/cloud
    let docs_cloud_res = client.read_resource("roblox://docs/cloud").await;
    let docs_cloud_item = first_resource_content(&docs_cloud_res);
    assert_eq!(docs_cloud_item["uri"].as_str(), Some("roblox://docs/cloud"));
    assert_eq!(docs_cloud_item["mimeType"].as_str(), Some("text/markdown"));
    assert!(
        docs_cloud_item["text"]
            .as_str()
            .is_some_and(|t| t.len() > 100),
        "roblox://docs/cloud should return non-empty markdown"
    );

    // Template resource: roblox://ref/class/Part
    let ref_part_res = client.read_resource("roblox://ref/class/Part").await;
    let ref_part_item = first_resource_content(&ref_part_res);
    assert_eq!(
        ref_part_item["uri"].as_str(),
        Some("roblox://ref/class/Part")
    );
    assert_eq!(ref_part_item["mimeType"].as_str(), Some("application/json"));
    let ref_part_json: Value = serde_json::from_str(
        ref_part_item["text"]
            .as_str()
            .expect("roblox://ref/class/Part missing text"),
    )
    .expect("roblox://ref/class/Part text must be valid JSON");
    assert_eq!(ref_part_json["class"]["name"].as_str(), Some("Part"));

    // Template resource: roblox://ref/enum/Material
    let ref_mat_res = client.read_resource("roblox://ref/enum/Material").await;
    let ref_mat_item = first_resource_content(&ref_mat_res);
    assert_eq!(
        ref_mat_item["uri"].as_str(),
        Some("roblox://ref/enum/Material")
    );
    assert_eq!(ref_mat_item["mimeType"].as_str(), Some("application/json"));
    let ref_mat_json: Value = serde_json::from_str(
        ref_mat_item["text"]
            .as_str()
            .expect("roblox://ref/enum/Material missing text"),
    )
    .expect("roblox://ref/enum/Material text must be valid JSON");
    assert_eq!(ref_mat_json["enum"]["name"].as_str(), Some("Material"));
    assert!(
        ref_mat_json["items"]
            .as_array()
            .is_some_and(|i| !i.is_empty())
    );

    // Template resource: roblox://ref/updates/2026
    let ref_updates_res = client.read_resource("roblox://ref/updates/2026").await;
    let ref_updates_item = first_resource_content(&ref_updates_res);
    assert_eq!(
        ref_updates_item["uri"].as_str(),
        Some("roblox://ref/updates/2026")
    );
    assert_eq!(
        ref_updates_item["mimeType"].as_str(),
        Some("application/json")
    );
    let ref_updates_json: Value = serde_json::from_str(
        ref_updates_item["text"]
            .as_str()
            .expect("roblox://ref/updates/2026 missing text"),
    )
    .expect("roblox://ref/updates/2026 text must be valid JSON");
    assert!(
        ref_updates_json["updates"]
            .as_array()
            .is_some_and(|u| !u.is_empty()),
        "roblox://ref/updates/2026 should contain non-empty updates"
    );

    client.shutdown().await;
}
