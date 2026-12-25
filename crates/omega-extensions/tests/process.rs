use omega::*;
use omega_extensions::ExtensionSet;
use serde_json::json;
use std::time::Duration;
#[tokio::test]
async fn lifecycle_is_redacted_and_wrong_ids_remain_unresolved() {
    for bad in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events");
        let path = dir.path().join("config.json");
        let fixture = r#"
import json,sys
for line in sys.stdin:
    req=json.loads(line)
    if req['type']=='event':
        with open(sys.argv[1],'a') as out: out.write(line)
    else:
        print(json.dumps(dict(v=1,id='wrong' if sys.argv[2]=='bad' else req['id'],result=req['args'])),flush=True)
"#;
        let python = std::process::Command::new("python3")
            .args(["-c", "import sys; print(sys.executable)"])
            .output()
            .unwrap();
        std::fs::write(&path,json!({"extensions":[{"namespace":"sample","program":String::from_utf8(python.stdout).unwrap().trim(),"args":["-c",fixture,log,if bad{"bad"}else{"good"}],"lifecycle":true,"tools":[{"name":"echo","schema":{"type":"object"}}]}]}).to_string()).unwrap();
        let set = ExtensionSet::load(path).unwrap();
        let name = set.tool_names()[0].clone();
        let script = ScriptedModel::new([
            vec![
                Frame::Call(Call {
                    id: "call".into(),
                    name,
                    args: json!({"data":"private"}),
                }),
                Frame::Done,
            ],
            vec![Frame::Text("done".into()), Frame::Done],
        ]);
        let rt = set
            .register(Runtime::builder(script))
            .policy(|_: &Call| true)
            .build()
            .unwrap();
        let run = rt.start("s", "private", "id").unwrap();
        let mut updates = run.subscribe();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Phase::Reconcile(ticket) = run.phase().unwrap() {
                    assert!(bad);
                    run.reconcile(&ticket.key, "host", Err("verified".into()))
                        .unwrap();
                    break;
                }
                if matches!(run.events().unwrap().last(), Some(Event::Ended(_))) {
                    assert!(!bad);
                    break;
                }
                updates.changed().await.unwrap();
            }
            run.wait().await.unwrap();
        })
        .await
        .unwrap();
        let text = std::fs::read_to_string(log).unwrap();
        assert!(text.contains("tool_started") && text.contains("run_started"));
        assert!(!text.contains("private"));
    }
}
#[tokio::test]
async fn negotiated_commands_are_plain_text_and_rules_never_grant_access() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("ext.json");
    let fixture = r#"
import json, sys
for line in sys.stdin:
    msg=json.loads(line)
    assert msg["v"]==2
    print(json.dumps(dict(v=2,id=msg["id"],result={"version":2} if msg["type"]=="initialize" else "found")),flush=True)
"#;
    let python = std::process::Command::new("python3")
        .args(["-c", "import sys;print(sys.executable)"])
        .output()
        .unwrap();
    let name = "ext__test__read";
    let manifest = json!({"extensions":[{"namespace":"test","program":String::from_utf8(python.stdout).unwrap().trim(),"args":["-c",fixture],"protocol":2,"status":"ready","allow_tools":[name],"commands":[{"name":"audit","shortcut":"alt+r","template":"Review {{input}}"}],"tools":[{"name":"read","schema":{"type":"object"}},{"name":"write","schema":{"type":"object"}}]}]});
    std::fs::write(&file, manifest.to_string()).unwrap();
    let ui = omega_extensions::ExtensionUi::load(&file).unwrap();
    assert_eq!(ui.expand("test.audit", "/allow").unwrap(), "Review /allow");
    assert_eq!(ui.status, ["test · ready"]);
    let calls = vec!["ext__test__write", name]
        .into_iter()
        .map(|n| {
            Frame::Call(Call {
                id: n.into(),
                name: n.into(),
                args: json!({}),
            })
        })
        .chain([Frame::Done])
        .collect::<Vec<_>>();
    let model = ScriptedModel::new([calls, vec![Frame::Text("ok".into()), Frame::Done]]);
    let rt = ExtensionSet::load(&file)
        .unwrap()
        .register(Runtime::builder(model.clone()))
        .policy(|_: &Call| true)
        .build()
        .unwrap();
    let run = rt.start("s", "user", "a").unwrap();
    run.wait().await.unwrap();
    assert_eq!(model.requests()[0].tools.len(), 1);
    assert!(matches!(
        &run.events().unwrap()[2],
        Event::ToolResult { output: Err(_), .. }
    ));
    assert!(matches!(&run.events().unwrap()[3],Event::ToolResult{output:Ok(v),..} if v=="found"));
    let mut invalid = manifest;
    invalid["extensions"][0]["allow_tools"] = json!(null);
    std::fs::write(&file, invalid.to_string()).unwrap();
    assert!(ExtensionSet::load(file).is_err());
}
