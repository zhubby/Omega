use omega_core::{Call, Event, Outcome};
use omega_runtime::*;
use serde_json::{Value, json};
use std::sync::Arc;

fn call(name: &str, args: Value) -> Call {
    Call {
        id: "tool-1".into(),
        name: name.into(),
        args,
    }
}

fn runtime(tools: CodingTools, action: Call, store: Arc<MemoryStore>) -> Runtime {
    tools
        .register(
            Runtime::builder(ScriptedModel::new([
                vec![Frame::Call(action), Frame::Done],
                vec![Frame::Text("done".into()), Frame::Done],
            ]))
            .store(store)
            .policy(|_: &Call| true)
            .approval("owner", 300),
        )
        .build()
        .unwrap()
}

async fn waiting(run: &RunHandle) -> Ticket {
    let mut updates = run.subscribe();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if let Phase::Waiting(ticket) = run.phase().unwrap() {
                return ticket;
            }
            assert!(!matches!(
                run.events().unwrap().last(),
                Some(Event::Ended(_))
            ));
            updates.changed().await.unwrap();
        }
    })
    .await
    .unwrap()
}

fn output(run: &RunHandle) -> Result<Value, String> {
    run.events()
        .unwrap()
        .into_iter()
        .find_map(|event| match event {
            Event::ToolResult { output, .. } => Some(output),
            _ => None,
        })
        .unwrap()
}

#[tokio::test]
async fn offline_reconciliation_validates_snapshot_without_starting_a_driver() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "before").unwrap();
    let workspace = RestrictedWorkspace::new(dir.path()).unwrap();
    let source = Arc::new(MemoryStore::default());
    let action = call(
        "replace_text",
        json!({"path":"note.txt","old_text":"before","new_text":"after"}),
    );
    let live = runtime(
        CodingTools::new(workspace.clone()).allow_write(),
        action.clone(),
        source.clone(),
    );
    let run = live.start("s", "q", "cmd").unwrap();
    let mut ticket = waiting(&run).await;
    ticket.expires = 0;
    assert_eq!(live.inspect_reconciliation("s").unwrap_err(), Error::Busy);
    for phase in [
        Phase::Executing(ticket.clone()),
        Phase::Reconcile(ticket.clone()),
    ] {
        let store = Arc::new(MemoryStore::default());
        let mut snapshot = source.load("s").unwrap();
        snapshot.revision = 1;
        if matches!(phase, Phase::Executing(_)) {
            let mut legacy = serde_json::to_value(&snapshot).unwrap();
            legacy["runs"][0]["lifecycle"] = json!([]);
            snapshot = serde_json::from_value(legacy).unwrap();
        }
        snapshot.runs.last_mut().unwrap().phase = phase;
        store.commit("s", &snapshot).unwrap();
        let offline = runtime(
            CodingTools::new(workspace.clone()).allow_write(),
            action.clone(),
            store.clone(),
        );
        let (revision, saved) = offline.inspect_reconciliation("s").unwrap();
        assert_eq!(saved, ticket);
        assert_eq!(store.load("s").unwrap().revision, revision);
        assert_eq!(
            offline.reconcile_stored("s", revision + 1, &saved, Ok(json!({}))),
            Err(Error::Conflict)
        );
        let mut wrong = saved.clone();
        wrong.principal = "other".into();
        assert_eq!(
            offline.reconcile_stored("s", revision, &wrong, Ok(json!({}))),
            Err(Error::Stale)
        );
        let other_dir = tempfile::tempdir().unwrap();
        let other = runtime(
            CodingTools::new(RestrictedWorkspace::new(other_dir.path()).unwrap()).allow_write(),
            action.clone(),
            store.clone(),
        );
        assert_eq!(
            other.inspect_reconciliation("s").unwrap_err(),
            Error::Configuration
        );
        offline
            .reconcile_stored(
                "s",
                revision,
                &saved,
                Err("operator verified no write".into()),
            )
            .unwrap();
        let recovered = store.load("s").unwrap();
        let encoded = serde_json::to_value(&recovered).unwrap();
        assert!(
            encoded["runs"][0]["lifecycle"][0]
                .get("RunStarted")
                .is_some()
        );
        assert!(
            encoded["runs"][0]["lifecycle"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()
                .get("ToolCompleted")
                .is_some()
        );
        assert_eq!(recovered.revision, revision + 1);
        assert_eq!(recovered.runs.last().unwrap().phase, Phase::Ready);
        assert!(matches!(
            recovered.runs.last().unwrap().events.last(),
            Some(Event::ToolResult { output: Err(_), .. })
        ));
        assert!(
            offline
                .reconcile_stored("s", revision, &saved, Ok(json!({})))
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
            "before"
        );
    }
    run.try_cancel().unwrap();
    run.wait().await.unwrap();
}

#[test]
fn optional_workspace_reads_distinguish_missing_from_unsafe_targets() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = RestrictedWorkspace::new(dir.path()).unwrap();
    assert_eq!(
        workspace.read_optional_limited("missing.txt", 64).unwrap(),
        None
    );
    std::fs::write(dir.path().join("note.txt"), "body").unwrap();
    assert_eq!(
        workspace.read_optional_limited("note.txt", 64).unwrap(),
        Some(b"body".to_vec())
    );
    assert!(workspace.read_optional_limited("note.txt", 2).is_err());
    assert!(workspace.read_optional_limited("../escape", 64).is_err());
    assert!(workspace.read_optional_limited(".", 64).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("missing.txt", dir.path().join("link")).unwrap();
        assert!(workspace.read_optional_limited("link", 64).is_err());
    }
}

#[tokio::test]
async fn lists_and_searches_with_unicode_line_numbers() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    std::fs::write(
        dir.path().join("src/main.rs"),
        "前文\n你好 needle\n后文\nneedle again\n",
    )
    .unwrap();
    std::fs::write(dir.path().join(".git/secret"), "needle").unwrap();
    let workspace = RestrictedWorkspace::new(dir.path()).unwrap();
    for (action, expected) in [
        (
            call("list_files", json!({})),
            json!({"files":["src/main.rs"],"truncated":false}),
        ),
        (
            call(
                "search_text",
                json!({"query":"needle","limit":1,"context":1}),
            ),
            json!({"matches":[{"path":"src/main.rs","line":2,"text":"你好 needle","before":["前文"],"after":["后文"]}],"truncated":true}),
        ),
    ] {
        let runtime = runtime(CodingTools::new(workspace.clone()), action, Arc::default());
        let run = runtime.start("s", "q", "cmd").unwrap();
        let ticket = waiting(&run).await;
        run.resolve(&ticket.key, "owner", true).unwrap();
        assert!(matches!(run.wait().await.unwrap(), Outcome::Completed(_)));
        assert_eq!(output(&run).unwrap(), expected);
    }
}

#[tokio::test]
async fn writes_are_not_registered_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime(
        CodingTools::new(RestrictedWorkspace::new(dir.path()).unwrap()),
        call("create_file", json!({"path":"new.txt","text":"hello"})),
        Arc::default(),
    );
    let run = runtime.start("s", "q", "cmd").unwrap();
    run.wait().await.unwrap();
    assert_eq!(output(&run), Err("unknown tool".into()));
    assert!(!dir.path().join("new.txt").exists());
}

#[tokio::test]
async fn prepared_diff_does_not_write_and_rejection_preserves_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "before\n").unwrap();
    let tools = CodingTools::new(RestrictedWorkspace::new(dir.path()).unwrap()).allow_write();
    let runtime = runtime(
        tools,
        call(
            "replace_text",
            json!({"path":"note.txt","old_text":"before","new_text":"after"}),
        ),
        Arc::default(),
    );
    let run = runtime.start("s", "q", "cmd").unwrap();
    let ticket = waiting(&run).await;
    assert_eq!(
        ticket.prepared,
        Some(json!({"path":"note.txt","oldText":"before\n","newText":"after\n"}))
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
        "before\n"
    );
    run.resolve(&ticket.key, "owner", false).unwrap();
    run.wait().await.unwrap();
    assert_eq!(output(&run), Err("rejected".into()));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
        "before\n"
    );
}

#[tokio::test]
async fn approved_edits_and_creates_publish_expected_text() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "before\n").unwrap();
    for action in [
        call(
            "replace_text",
            json!({"path":"note.txt","old_text":"before","new_text":"after"}),
        ),
        call("create_file", json!({"path":"new.txt","text":"created"})),
    ] {
        let runtime = runtime(
            CodingTools::new(RestrictedWorkspace::new(dir.path()).unwrap()).allow_write(),
            action,
            Arc::default(),
        );
        let run = runtime.start("s", "q", "cmd").unwrap();
        let ticket = waiting(&run).await;
        run.resolve(&ticket.key, "owner", true).unwrap();
        run.wait().await.unwrap();
        assert!(output(&run).is_ok());
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
        "after\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("new.txt")).unwrap(),
        "created"
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(dir.path().join("new.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}

#[tokio::test]
async fn changes_after_approval_preparation_are_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    for action in [
        call(
            "replace_text",
            json!({"path":"note.txt","old_text":"before","new_text":"after"}),
        ),
        call("create_file", json!({"path":"new.txt","text":"created"})),
    ] {
        std::fs::write(dir.path().join("note.txt"), "before").unwrap();
        let path = action.args["path"].as_str().unwrap().to_owned();
        let runtime = runtime(
            CodingTools::new(RestrictedWorkspace::new(dir.path()).unwrap()).allow_write(),
            action,
            Arc::default(),
        );
        let run = runtime.start("s", "q", "cmd").unwrap();
        let ticket = waiting(&run).await;
        std::fs::write(dir.path().join(&path), "external editor").unwrap();
        run.resolve(&ticket.key, "owner", true).unwrap();
        run.wait().await.unwrap();
        assert!(output(&run).unwrap_err().contains("changed"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join(path)).unwrap(),
            "external editor"
        );
    }
}

#[tokio::test]
async fn invalid_edits_fail_before_approval() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "repeat repeat").unwrap();
    for action in [
        call(
            "replace_text",
            json!({"path":"note.txt","old_text":"repeat","new_text":"once"}),
        ),
        call(
            "replace_text",
            json!({"path":"note.txt","old_text":"missing","new_text":"once"}),
        ),
        call("create_file", json!({"path":"note.txt","text":"overwrite"})),
        call("create_file", json!({"path":"../outside","text":"escape"})),
        call("list_files", json!({"path":"../"})),
        call("search_text", json!({"query":"","limit":0})),
        call(
            "create_file",
            json!({"path":"oversized","text":"中".repeat(30_000)}),
        ),
    ] {
        let runtime = runtime(
            CodingTools::new(RestrictedWorkspace::new(dir.path()).unwrap()).allow_write(),
            action,
            Arc::default(),
        );
        let run = runtime.start("s", "q", "cmd").unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), run.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(output(&run).is_err());
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
        "repeat repeat"
    );
}

#[tokio::test]
async fn overlapping_replacement_matches_are_ambiguous() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "aaa").unwrap();
    let runtime = runtime(
        CodingTools::new(RestrictedWorkspace::new(dir.path()).unwrap()).allow_write(),
        call(
            "replace_text",
            json!({"path":"note.txt","old_text":"aa","new_text":"b"}),
        ),
        Arc::default(),
    );
    let run = runtime.start("s", "q", "cmd").unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), run.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(output(&run).unwrap_err().contains("exactly once"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
        "aaa"
    );
}

#[tokio::test]
async fn listing_and_search_results_are_bounded() {
    let dir = tempfile::tempdir().unwrap();
    for index in 0..520 {
        std::fs::write(
            dir.path().join(format!("file-{index:04}")),
            "needle\n".repeat(100),
        )
        .unwrap();
    }
    for action in [
        call("list_files", json!({})),
        call("search_text", json!({"query":"needle"})),
    ] {
        let runtime = runtime(
            CodingTools::new(RestrictedWorkspace::new(dir.path()).unwrap()),
            action,
            Arc::default(),
        );
        let run = runtime.start("s", "q", "cmd").unwrap();
        let ticket = waiting(&run).await;
        run.resolve(&ticket.key, "owner", true).unwrap();
        run.wait().await.unwrap();
        let result = output(&run).unwrap();
        assert_eq!(result["truncated"], true);
        assert!(result.to_string().len() <= 65_536);
        if let Some(files) = result["files"].as_array() {
            assert_eq!(files.len(), 512);
        }
        if let Some(matches) = result["matches"].as_array() {
            assert_eq!(matches.len(), 50);
        }
    }
}

#[tokio::test]
async fn long_line_search_excerpt_contains_the_match() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("note.txt"),
        format!("{}needle{}", "中".repeat(1000), "文".repeat(1000)),
    )
    .unwrap();
    let runtime = runtime(
        CodingTools::new(RestrictedWorkspace::new(dir.path()).unwrap()),
        call("search_text", json!({"query":"needle"})),
        Arc::default(),
    );
    let run = runtime.start("s", "q", "cmd").unwrap();
    let ticket = waiting(&run).await;
    run.resolve(&ticket.key, "owner", true).unwrap();
    run.wait().await.unwrap();
    let result = output(&run).unwrap();
    assert!(
        result["matches"][0]["text"]
            .as_str()
            .unwrap()
            .contains("needle")
    );
    assert_eq!(result["truncated"], true);
}

#[tokio::test]
async fn reads_reject_oversized_and_binary_files() {
    let dir = tempfile::tempdir().unwrap();
    for (path, bytes) in [
        ("large", vec![b'x'; 65_537]),
        ("binary", vec![b'x', 0, b'y']),
        ("invalid", vec![255]),
    ] {
        std::fs::write(dir.path().join(path), bytes).unwrap();
        let runtime = runtime(
            CodingTools::new(RestrictedWorkspace::new(dir.path()).unwrap()),
            call("read_file", json!({"path":path})),
            Arc::default(),
        );
        let run = runtime.start("s", "q", "cmd").unwrap();
        let ticket = waiting(&run).await;
        run.resolve(&ticket.key, "owner", true).unwrap();
        run.wait().await.unwrap();
        assert!(output(&run).is_err());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn replacement_preserves_mode_without_modifying_other_hardlinks() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.txt");
    std::fs::write(&path, "before").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750)).unwrap();
    std::fs::hard_link(&path, dir.path().join("linked.txt")).unwrap();
    let runtime = runtime(
        CodingTools::new(RestrictedWorkspace::new(dir.path()).unwrap()).allow_write(),
        call(
            "replace_text",
            json!({"path":"note.txt","old_text":"before","new_text":"after"}),
        ),
        Arc::default(),
    );
    let run = runtime.start("s", "q", "cmd").unwrap();
    let ticket = waiting(&run).await;
    run.resolve(&ticket.key, "owner", true).unwrap();
    run.wait().await.unwrap();
    assert!(output(&run).is_ok());
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o750
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "after");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("linked.txt")).unwrap(),
        "before"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_are_not_listed_or_followed() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret"), "secret").unwrap();
    std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
    for action in [
        call("read_file", json!({"path":"link/secret"})),
        call("create_file", json!({"path":"link/new","text":"escape"})),
        call("list_files", json!({"path":"link"})),
    ] {
        let runtime = runtime(
            CodingTools::new(RestrictedWorkspace::new(dir.path()).unwrap()).allow_write(),
            action,
            Arc::default(),
        );
        let run = runtime.start("s", "q", "cmd").unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), run.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(output(&run).unwrap_err().contains("symbolic"));
    }
    assert!(!outside.path().join("new").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn symlink_substitution_after_preparation_cannot_modify_its_target() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.txt");
    let secret = outside.path().join("secret.txt");
    std::fs::write(&path, "before").unwrap();
    std::fs::write(&secret, "private").unwrap();
    let runtime = runtime(
        CodingTools::new(RestrictedWorkspace::new(dir.path()).unwrap()).allow_write(),
        call(
            "replace_text",
            json!({"path":"note.txt","old_text":"before","new_text":"after"}),
        ),
        Arc::default(),
    );
    let run = runtime.start("s", "q", "cmd").unwrap();
    let ticket = waiting(&run).await;
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&secret, &path).unwrap();
    run.resolve(&ticket.key, "owner", true).unwrap();
    run.wait().await.unwrap();
    assert!(output(&run).unwrap_err().contains("symbolic"));
    assert_eq!(std::fs::read_to_string(secret).unwrap(), "private");
    assert!(std::fs::symlink_metadata(path).unwrap().is_symlink());
}
