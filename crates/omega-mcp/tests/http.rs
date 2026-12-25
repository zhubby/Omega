use omega::*;
use omega_mcp::McpConfig;
use serde_json::{Value, json};
use std::{process::Command, time::Duration};
use wiremock::{
    Mock, MockServer, Request, ResponseTemplate,
    matchers::{header, method, path},
};

fn transport(request: &Request, failed: bool) -> ResponseTemplate {
    let rpc: Value = request.body_json().unwrap();
    let result = match rpc["method"].as_str().unwrap() {
        "initialize" => json!({
            "protocolVersion":"2025-06-18", "capabilities":{"tools":{}},
            "serverInfo":{"name":"shop","version":"1"}
        }),
        "notifications/initialized" => return ResponseTemplate::new(202),
        "tools/list" => json!({"tools":[
            {"name":"order","description":"Order status","inputSchema":{"type":"object"},
             "outputSchema":{"type":"object","required":["id"]}},
            {"name":"private","inputSchema":{"type":"object"}}
        ]}),
        "tools/call" if failed => return ResponseTemplate::new(503),
        "tools/call" => {
            let response = json!({"jsonrpc":"2.0","id":rpc["id"],"result":{"content":[],"structuredContent":{"id":42}}});
            return ResponseTemplate::new(200)
                .set_body_raw(format!("data: {response}\n\n"), "text/event-stream");
        }
        _ => return ResponseTemplate::new(400),
    };
    ResponseTemplate::new(200)
        .set_body_json(json!({"jsonrpc":"2.0","id":rpc["id"],"result":result}))
}

async fn exercise(server: &MockServer, oauth: bool, failed: bool) {
    let resource = format!("{}/mcp", server.uri());
    let mut endpoint = json!({"url":resource,"allowTools":["order"],"timeoutSeconds":5});
    if oauth {
        endpoint["oauth"] = json!({
            "tokenUrl":format!("{}/token",server.uri()),"clientId":"host",
            "clientSecretEnv":"OMEGA_TEST_MCP_TOKEN","scopes":["read"]
        });
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token":"granted-value","token_type":"Bearer","expires_in":3600
            })))
            .expect(1)
            .mount(server)
            .await;
    } else {
        endpoint["bearerTokenEnv"] = json!("OMEGA_TEST_MCP_TOKEN");
    }
    let auth = if oauth {
        "Bearer granted-value"
    } else {
        "Bearer fixture-only"
    };
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .and(header("authorization", auth))
        .respond_with(move |req: &Request| transport(req, failed))
        .mount(server)
        .await;
    let config: McpConfig =
        serde_json::from_value(json!({"mcpServers":{"shop":endpoint}})).unwrap();
    let group = config.connect().await.unwrap();
    assert_eq!(group.tool_names(), ["shop__order"]);
    let model = ScriptedModel::new([
        vec![
            Frame::Call(Call {
                id: "1".into(),
                name: "shop__order".into(),
                args: json!({}),
            }),
            Frame::Done,
        ],
        vec![Frame::Text("done".into()), Frame::Done],
    ]);
    let store = std::sync::Arc::new(MemoryStore::default());
    let runtime = group
        .register(Runtime::builder(model.clone()))
        .policy(|_: &Call| true)
        .store(store.clone())
        .build()
        .unwrap();
    let run = runtime.start("s", "query", "c").unwrap();
    if failed {
        let mut updates = run.subscribe();
        loop {
            if let Phase::Reconcile(ticket) = run.phase().unwrap() {
                run.reconcile(&ticket.key, "host", Err("unverified".into()))
                    .unwrap();
                break;
            }
            assert!(!matches!(
                run.events().unwrap().last(),
                Some(Event::Ended(_))
            ));
            updates.changed().await.unwrap();
        }
    }
    assert_eq!(run.wait().await.unwrap(), Outcome::Completed("done".into()));
    if !failed {
        assert!(
            matches!(&run.events().unwrap()[2], Event::ToolResult{output:Ok(value),..} if value["id"]==42)
        );
    }
    assert_eq!(
        model.requests()[0].tools[0].schema["description"],
        "Order status"
    );
    let stored = serde_json::to_string(&store.load("s").unwrap()).unwrap();
    assert!(!stored.contains("fixture-only") && !stored.contains("granted-value"));
    let requests = server.received_requests().await.unwrap();
    let count = |method: &str| {
        requests
            .iter()
            .filter(|r| {
                r.url.path() == "/mcp" && r.body_json::<Value>().unwrap()["method"] == method
            })
            .count()
    };
    assert_eq!(count("tools/list"), 2);
    assert_eq!(count("tools/call"), 1);
    if oauth {
        let form = String::from_utf8_lossy(
            &requests
                .iter()
                .find(|r| r.url.path() == "/token")
                .unwrap()
                .body,
        );
        assert!(form.contains("grant_type=client_credentials"));
        assert!(form.contains("client_id=host") && form.contains("client_secret=fixture-only"));
        assert!(form.contains("scope=read") && form.contains("resource=http%3A%2F%2F127.0.0.1"));
    }
}

async fn rejects_redirects(oauth: bool) {
    let server = MockServer::start().await;
    let mut endpoint = json!({"url":format!("{}/mcp",server.uri()), "timeoutSeconds":3});
    let target = if oauth {
        endpoint["oauth"] = json!({
            "tokenUrl":format!("{}/token",server.uri()), "clientId":"host",
            "clientSecretEnv":"OMEGA_TEST_MCP_TOKEN"
        });
        "/token"
    } else {
        endpoint["bearerTokenEnv"] = json!("OMEGA_TEST_MCP_TOKEN");
        "/mcp"
    };
    Mock::given(method("POST"))
        .and(path(target))
        .respond_with(ResponseTemplate::new(307).insert_header("location", "/redirected"))
        .expect(1)
        .mount(&server)
        .await;
    let config: McpConfig =
        serde_json::from_value(json!({"mcpServers":{"shop":endpoint}})).unwrap();
    let error = config.connect().await.err().unwrap();
    assert!(!error.contains("fixture-only"));
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url.path(), target);
}

#[test]
fn authenticated_http_checks_definitions_and_does_not_retry_writes() {
    // Avoid mutating the process environment while the test harness has other threads.
    if std::env::var("OMEGA_TEST_MCP_TOKEN").as_deref() != Ok("fixture-only") {
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "authenticated_http_checks_definitions_and_does_not_retry_writes",
            ])
            .env("OMEGA_TEST_MCP_TOKEN", "fixture-only")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            rejects_redirects(true).await;
            rejects_redirects(false).await;
            for (oauth, failed) in [(false, false), (true, false), (true, true)] {
                let server = MockServer::start().await;
                tokio::time::timeout(Duration::from_secs(12), exercise(&server, oauth, failed))
                    .await
                    .unwrap();
            }
        });
}

#[tokio::test]
async fn missing_credentials_do_not_contact_the_server() {
    let server = MockServer::start().await;
    let config: McpConfig = serde_json::from_value(json!({"mcpServers":{
        "shop":{"url":server.uri(), "bearerTokenEnv":"OMEGA_MCP_FIXTURE_NONEXISTENT_AUTH_TOKEN"}
    }}))
    .unwrap();
    assert!(config.connect().await.is_err());
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn token_files_are_private_resource_bound_and_reloaded_before_dispatch() {
    let server = MockServer::start().await;
    let resource = format!("{}/mcp", server.uri());
    for auth in ["Bearer old-fixture", "Bearer new-fixture"] {
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .and(header("authorization", auth))
            .respond_with(|req: &Request| transport(req, false))
            .mount(&server)
            .await;
    }
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("login.json");
    let config: McpConfig = serde_json::from_value(json!({"mcpServers":{
        "shop":{"url":resource,"bearerTokenFile":file,"allowTools":["order"],"timeoutSeconds":3}
    }}))
    .unwrap();
    let save = |url: &str, value: &str, expiry: u64| {
        let contents = json!({"resource":url,"access_token":value,"expires_at":expiry});
        std::fs::write(&file, contents.to_string()).unwrap();
    };
    let expires = std::time::SystemTime::UNIX_EPOCH
        .elapsed()
        .unwrap()
        .as_secs()
        + 3600;
    save(&resource, "old-fixture", expires);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(config.connect().await.is_err());
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    for (url, expiry) in [
        ("https://other.example/mcp", expires),
        (resource.as_str(), 0),
    ] {
        save(url, "old-fixture", expiry);
        assert!(config.connect().await.is_err());
    }
    assert!(server.received_requests().await.unwrap().is_empty());

    save(&resource, "old-fixture", expires);
    let group = config.connect().await.unwrap();
    let call = |id: &str| {
        vec![
            Frame::Call(Call {
                id: id.into(),
                name: "shop__order".into(),
                args: json!({}),
            }),
            Frame::Done,
        ]
    };
    let script = ScriptedModel::new([
        call("expired"),
        vec![Frame::Text("blocked".into()), Frame::Done],
        call("current"),
        vec![Frame::Text("done".into()), Frame::Done],
    ]);
    let runtime = group
        .register(Runtime::builder(script))
        .policy(|_: &Call| true)
        .build()
        .unwrap();
    let initial = server.received_requests().await.unwrap().len();
    save(&resource, "old-fixture", 0);
    let blocked = runtime.start("s", "blocked", "c1").unwrap();
    assert_eq!(
        blocked.wait().await.unwrap(),
        Outcome::Completed("blocked".into())
    );
    assert!(
        matches!(&blocked.events().unwrap()[2], Event::ToolResult{output:Err(e),..} if e.contains("expired"))
    );
    assert_eq!(initial, server.received_requests().await.unwrap().len());
    save(&resource, "new-fixture", expires);
    let run = runtime.start("s", "query", "c2").unwrap();
    assert_eq!(run.wait().await.unwrap(), Outcome::Completed("done".into()));
    assert!(
        matches!(&run.events().unwrap()[2], Event::ToolResult{output:Ok(value),..} if value["id"]==42)
    );
    let requests = server.received_requests().await.unwrap();
    let calls = requests
        .iter()
        .filter(|r| r.body_json::<Value>().unwrap()["method"] == "tools/call")
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].headers["authorization"], "Bearer new-fixture");
}
