use omega::*;
use omega_mcp::McpConfig;
use serde_json::{Value, json};
use std::time::Duration;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixture.py");

fn load(value: Value) -> Result<McpConfig, String> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("servers.json");
    std::fs::write(&path, value.to_string()).unwrap();
    McpConfig::load(path)
}

#[test]
fn configuration_rejects_unsafe_or_ambiguous_transports_before_connecting() {
    for server in [
        json!({"url":"http://example.com/mcp"}),
        json!({"url":"https://user:token@example.com/mcp"}),
        json!({"url":"https://example.com/mcp?token=secret"}),
        json!({"url":"https://example.com/mcp#token"}),
        json!({"command":"hello","url":"https://example.com/mcp"}),
        json!({"command":"hello","bearerTokenEnv":"MCP"}),
        json!({"command":"hello","timeoutSeconds":0}),
        json!({"command":"hello","allowTools":null}),
        json!({"command":"hello","allowTools":[""]}),
        json!({"command":"hello","bearerTokenFile":"/token.json"}),
        json!({"command":"hello","alwaysTools":["order"]}),
        json!({"command":"hello","deferTools":true,"allowTools":["order"],"alwaysTools":["private"]}),
        json!({"command":"hello","allowResources":[" "]}),
        json!({"url":"https://example.com/mcp","bearerTokenFile":"login.json"}),
        json!({"url":"https://example.com/mcp","bearerTokenFile":"/login.json","bearerTokenEnv":"MCP"}),
        json!({"url":"https://example.com/mcp","bearerTokenFile":"/login.json","oauth":{"tokenUrl":"https://example.com/token","clientId":"user","clientSecretEnv":"MCP"}}),
        json!({"url":"https://example.com/mcp","bearerToken":"do-not-echo"}),
        json!({"url":"https://example.com/mcp","oauth":{"tokenUrl":"http://127.0.0.1/token","clientId":"user","clientSecretEnv":"MCP"}}),
        json!({"url":"https://example.com/mcp","bearerTokenEnv":"MCP","oauth":{"tokenUrl":"https://example.com/token","clientId":"user","clientSecretEnv":"MCP"}}),
    ] {
        let error = load(json!({"mcpServers":{"server":server}})).err().unwrap();
        assert!(!error.contains("do-not-echo"));
    }
    assert!(
        serde_json::from_str::<McpConfig>(
            r#"{"mcpServers":{"same":{"command":"a"},"same":{"command":"b"}}}"#
        )
        .is_err()
    );
}

fn model(name: &str) -> ScriptedModel {
    ScriptedModel::new([
        vec![
            Frame::Call(Call {
                id: "a".into(),
                name: name.into(),
                args: json!({}),
            }),
            Frame::Done,
        ],
        vec![Frame::Text("done".into()), Frame::Done],
    ])
}

#[tokio::test]
async fn multiple_stdio_servers_only_register_selected_names_and_bind_cwd() {
    let project = tempfile::tempdir().unwrap();
    let log = project.path().join("calls.log");
    let config = load(json!({"mcpServers":{
        "one":{"command":"python3","args":[FIXTURE,"ok","calls.log"],"allowTools":["order"]},
        "two":{"command":"python3","args":[FIXTURE,"ok"]},
        "hidden":{"command":"python3","args":[FIXTURE,"ok"],"allowTools":[]}
    }}))
    .unwrap();
    let group = config.connect_in(project.path()).await.unwrap();
    assert_eq!(group.tool_names(), ["one__order", "two__order"]);
    let m = model("one__order");
    let rt = group
        .register(Runtime::builder(m.clone()))
        .policy(|_: &Call| true)
        .build()
        .unwrap();
    let run = rt.start("s", "hello", "c").unwrap();
    assert_eq!(run.wait().await.unwrap(), Outcome::Completed("done".into()));
    assert_eq!(std::fs::read_to_string(log).unwrap(), "order\n");
    assert_eq!(m.requests()[0].tools.len(), 2);
    let typo = load(json!({"mcpServers":{"one":{"command":"python3","args":[FIXTURE,"ok"],"allowTools":["typo"]}}})).unwrap();
    assert!(typo.connect().await.is_err());
}

#[tokio::test]
async fn registration_preserves_description_and_rejects_invalid_output() {
    let config = load(
        json!({"mcpServers":{"shop":{"command":"python3","args":[FIXTURE,"invalid-output"]}}}),
    )
    .unwrap();
    let m = model("shop__order");
    let rt = config
        .connect()
        .await
        .unwrap()
        .register(Runtime::builder(m.clone()))
        .policy(|_: &Call| true)
        .build()
        .unwrap();
    let run = rt.start("s", "hello", "c").unwrap();
    assert_eq!(run.wait().await.unwrap(), Outcome::Completed("done".into()));
    assert_eq!(
        m.requests()[0].tools[0].schema["description"],
        "Look up an order"
    );
    assert!(
        matches!(&run.events().unwrap()[2], Event::ToolResult { output: Err(e), .. } if e == "invalid output")
    );
}

#[tokio::test]
async fn progress_is_transient_and_timeout_waits_for_reconciliation() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("cancel.log");
    let config = load(json!({"mcpServers":{"shop":{"command":"python3","args":[FIXTURE,"progress",log], "timeoutSeconds":1}}})).unwrap();
    let rt = config
        .connect()
        .await
        .unwrap()
        .register(Runtime::builder(model("shop__order")))
        .policy(|_: &Call| true)
        .build()
        .unwrap();
    let run = rt.start("s", "hello", "c").unwrap();
    let mut updates = run.subscribe();
    let ticket = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Phase::Reconcile(ticket) = run.phase().unwrap() {
                break ticket;
            }
            updates.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert!(run.preview_stream().read_after(0).unwrap().iter().any(|e|
        matches!(e, RuntimeEvent::ToolOutputDelta{call_id,text} if call_id == "a" && text == "halfway")
    ));
    assert!(
        !run.runtime_events(0)
            .unwrap()
            .iter()
            .any(|e| matches!(e, RuntimeEvent::ToolOutputDelta { .. }))
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        while std::fs::read_to_string(&log).as_deref().ok() != Some("cancelled\n") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("server should receive a cancellation for the pending request");
    run.reconcile(&ticket.key, "host", Err("unknown".into()))
        .unwrap();
    assert_eq!(run.wait().await.unwrap(), Outcome::Completed("done".into()));
}

fn call(id: &str, name: &str, args: Value) -> Frame {
    Frame::Call(Call {
        id: id.into(),
        name: name.into(),
        args,
    })
}

#[tokio::test]
async fn offline_optional_server_does_not_block_required_and_reconnect_checks_the_catalog() {
    let dir = tempfile::tempdir().unwrap();
    for mode in ["preflight-close", "preflight-change"] {
        let log = dir.path().join(mode);
        let mut config = json!({"mcpServers":{
            "off":{"command":"/omega-missing/no-such-command","optional":true},
            "shop":{"command":"python3","args":[FIXTURE,mode,log],"timeoutSeconds":4}
        }});
        let group = load(config.clone()).unwrap().connect().await.unwrap();
        assert!(!group.status()["off"]);
        assert!(group.status()["shop"]);
        assert_eq!(group.tool_names(), ["shop__order"]);
        let runtime = group
            .register(Runtime::builder(model("shop__order")))
            .policy(|_: &Call| true)
            .build()
            .unwrap();
        let run = runtime.start("s", "prompt", "id").unwrap();
        assert_eq!(run.wait().await.unwrap(), Outcome::Completed("done".into()));
        if mode == "preflight-close" {
            assert_eq!(std::fs::read_to_string(log).unwrap(), "order\n");
        } else {
            assert!(!log.exists());
            assert!(
                matches!(&run.events().unwrap()[2],Event::ToolResult{output:Err(e),..} if e.contains("changed"))
            );
        }
        config["mcpServers"]["off"]["optional"] = json!(false);
        assert!(load(config).unwrap().connect().await.is_err());
    }
}

#[tokio::test]
async fn one_hundred_catalog_entries_remain_hidden_until_successful_search_is_committed() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let allowed = (0..99).map(|i| format!("task{i:02}")).collect::<Vec<_>>();
    let config = load(
        json!({"mcpServers":{"docs":{"command":"python3","args":[FIXTURE,"hundred",log],
        "deferTools":true,"alwaysTools":["task00"],"allowTools":allowed}}}),
    )
    .unwrap();
    let script = ScriptedModel::new([
        vec![call("a", "docs__task10", json!({})), Frame::Done],
        vec![
            call("b", "docs__tool_search", json!({"query":"task17"})),
            call("c", "docs__task17", json!({})),
            Frame::Done,
        ],
        vec![call("d", "docs__task17", json!({})), Frame::Done],
        vec![
            call("e", "docs__tool_search", json!({"query":"task99"})),
            Frame::Done,
        ],
        vec![Frame::Text("ok".into()), Frame::Done],
        vec![Frame::Text("new".into()), Frame::Done],
    ]);
    let rt = config
        .connect()
        .await
        .unwrap()
        .register(Runtime::builder(script.clone()))
        .policy(|_: &Call| true)
        .build()
        .unwrap();
    let run = rt.start("s", "request", "id").unwrap();
    assert_eq!(run.wait().await.unwrap(), Outcome::Completed("ok".into()));
    assert_eq!(std::fs::read_to_string(log).unwrap(), "task17\n");
    assert!(
        matches!(&run.events().unwrap()[9], Event::ToolResult{output:Ok(v),..} if v["matches"]==json!([]))
    );
    rt.start("s", "new", "next").unwrap().wait().await.unwrap();
    let requests = script.requests();
    assert_eq!(
        requests.iter().map(|r| r.tools.len()).collect::<Vec<_>>(),
        [2, 2, 3, 3, 3, 2]
    );
    assert!(
        requests[2]
            .tools
            .iter()
            .any(|tool| tool.name == "docs__task17")
    );
    assert!(
        !requests[4]
            .tools
            .iter()
            .any(|tool| tool.name == "docs__task99")
    );
}

#[tokio::test]
async fn search_results_page_through_allowed_tools_in_order() {
    let config = load(json!({"mcpServers":{"docs":{
        "command":"python3","args":[FIXTURE,"hundred"],"deferTools":true,
        "allowTools":(0..12).map(|i|format!("task{i:02}")).collect::<Vec<_>>()
    }}}))
    .unwrap();
    let script = ScriptedModel::new([
        vec![
            call("1", "docs__tool_search", json!({"query":"task"})),
            Frame::Done,
        ],
        vec![
            call(
                "2",
                "docs__tool_search",
                json!({"query":"task","cursor":"10"}),
            ),
            Frame::Done,
        ],
        vec![Frame::Text("ok".into()), Frame::Done],
    ]);
    let rt = config
        .connect()
        .await
        .unwrap()
        .register(Runtime::builder(script.clone()))
        .policy(|_: &Call| true)
        .build()
        .unwrap();
    let run = rt.start("s", "request", "id").unwrap();
    assert_eq!(run.wait().await.unwrap(), Outcome::Completed("ok".into()));
    let events = run.events().unwrap();
    assert!(
        matches!(&events[2],Event::ToolResult{output:Ok(page),..} if page["nextCursor"]=="10" && page["matches"].as_array().unwrap().len()==10)
    );
    assert!(
        matches!(&events[4],Event::ToolResult{output:Ok(page),..} if page["nextCursor"].is_null() && page["matches"][0]["name"]=="docs__task10" && page["matches"].as_array().unwrap().len()==2)
    );
    assert_eq!(
        script
            .requests()
            .iter()
            .map(|r| r.tools.len())
            .collect::<Vec<_>>(),
        [1, 11, 13]
    );
}

#[tokio::test]
async fn resource_read_recovers_from_transport_close_and_checks_returned_uri() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let config = load(json!({"mcpServers":{"docs":{
        "command":"python3","args":[FIXTURE,"resource-restart",log],
        "allowResources":["docs://first","docs://redirect"],"timeoutSeconds":4
    }}}))
    .unwrap();
    let script = ScriptedModel::new([
        vec![
            call("a", "docs__read_resource", json!({"uri":"docs://first"})),
            Frame::Done,
        ],
        vec![
            call("b", "docs__read_resource", json!({"uri":"docs://redirect"})),
            Frame::Done,
        ],
        vec![Frame::Text("ok".into()), Frame::Done],
    ]);
    let rt = config
        .connect()
        .await
        .unwrap()
        .register(Runtime::builder(script))
        .policy(|_: &Call| true)
        .build()
        .unwrap();
    let run = rt.start("s", "request", "id").unwrap();
    assert_eq!(run.wait().await.unwrap(), Outcome::Completed("ok".into()));
    let events = run.events().unwrap();
    assert!(
        matches!(&events[2],Event::ToolResult{output:Ok(result),..} if result["contents"][0]["text"]=="visible")
    );
    assert!(
        matches!(&events[4],Event::ToolResult{output:Err(error),..} if error.contains("unexpected MCP resource URI"))
    );
    assert_eq!(
        std::fs::read_to_string(log).unwrap(),
        "docs://first\ndocs://redirect\n"
    );
}

#[tokio::test]
async fn resource_only_service_pages_filters_and_rejects_disallowed_reads_locally() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let config = load(
        json!({"mcpServers":{"docs":{"command":"python3","args":[FIXTURE,"resources",log],
        "allowResources":["docs://first","docs://second"],"allowTemplates":["docs://{topic}"]}}}),
    )
    .unwrap();
    let script = ScriptedModel::new([
        vec![call("1", "docs__list_resources", json!({})), Frame::Done],
        vec![
            call("2", "docs__list_resources", json!({"cursor":"page-two"})),
            Frame::Done,
        ],
        vec![
            call("3", "docs__list_resource_templates", json!({})),
            Frame::Done,
        ],
        vec![
            call("4", "docs__read_resource", json!({"uri":"docs://hidden"})),
            Frame::Done,
        ],
        vec![
            call("5", "docs__read_resource", json!({"uri":"docs://first"})),
            Frame::Done,
        ],
        vec![Frame::Text("ok".into()), Frame::Done],
    ]);
    let group = config.connect().await.unwrap();
    assert_eq!(group.tool_names().len(), 3);
    let rt = group
        .register(Runtime::builder(script))
        .policy(|_: &Call| true)
        .build()
        .unwrap();
    let run = rt.start("s", "request", "id").unwrap();
    assert_eq!(run.wait().await.unwrap(), Outcome::Completed("ok".into()));
    let events = run.events().unwrap();
    let result = |n: usize| match &events[2 * n] {
        Event::ToolResult { output, .. } => output.as_ref().unwrap(),
        _ => panic!(),
    };
    assert_eq!(result(1)["resources"].as_array().unwrap().len(), 1);
    assert_eq!(result(1)["nextCursor"], "page-two");
    assert_eq!(result(2)["resources"][0]["uri"], "docs://second");
    assert_eq!(result(3)["resourceTemplates"].as_array().unwrap().len(), 1);
    assert!(
        matches!(&events[8],Event::ToolResult{output:Err(error),..} if error.contains("not allowed"))
    );
    assert_eq!(result(5)["contents"][0]["text"], "visible");
    assert_eq!(std::fs::read_to_string(log).unwrap(), "docs://first\n");
}
