use omega::{Error, RunStore, Session};
use omega_jsonl::JsonlStore;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

const CHILD_ROLE: &str = "OMEGA_JSONL_CONCURRENCY_CHILD";
const CHILD_DIR: &str = "OMEGA_JSONL_CONCURRENCY_DIR";
const CHILD_READY: &str = "OMEGA_JSONL_CONCURRENCY_READY";
const CHILD_RELEASE: &str = "OMEGA_JSONL_CONCURRENCY_RELEASE";
const TEST_NAME: &str = "concurrent_open_and_commit_from_processes";
const CONFLICT_ROLE: &str = "OMEGA_JSONL_CONFLICT_ROLE";
const CONFLICT_DIR: &str = "OMEGA_JSONL_CONFLICT_DIR";
const CONFLICT_READY: &str = "OMEGA_JSONL_CONFLICT_READY";
const CONFLICT_RELEASE: &str = "OMEGA_JSONL_CONFLICT_RELEASE";
const CONFLICT_RESULT: &str = "OMEGA_JSONL_CONFLICT_RESULT";
const CONFLICT_TEST_NAME: &str = "concurrent_same_session_rejects_stale_revision";

fn commit_empty_session(store: &JsonlStore, key: &str) {
    store
        .commit(
            key,
            &Session {
                revision: 1,
                runs: Vec::new(),
            },
        )
        .unwrap();
}

fn run_child(role: &str, sessions: &Path, ready: &Path, release: &Path) {
    let store = JsonlStore::open_existing(sessions).unwrap();
    if role == "a" {
        fs::write(ready, b"ready").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !release.exists() {
            assert!(Instant::now() < deadline, "parent did not release child");
            thread::sleep(Duration::from_millis(10));
        }
    }
    commit_empty_session(&store, role);
}

fn spawn_child(role: &str, sessions: &Path, ready: &Path, release: &Path) -> Child {
    Command::new(env::current_exe().unwrap())
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(CHILD_ROLE, role)
        .env(CHILD_DIR, sessions)
        .env(CHILD_READY, ready)
        .env(CHILD_RELEASE, release)
        .spawn()
        .unwrap()
}

fn wait_for(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !path.exists() {
        assert!(Instant::now() < deadline, "child did not become ready");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn concurrent_open_and_commit_from_processes() {
    if let Ok(role) = env::var(CHILD_ROLE) {
        let sessions = PathBuf::from(env::var_os(CHILD_DIR).unwrap());
        let ready = PathBuf::from(env::var_os(CHILD_READY).unwrap());
        let release = PathBuf::from(env::var_os(CHILD_RELEASE).unwrap());
        run_child(&role, &sessions, &ready, &release);
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let sessions = directory.path().join("concurrent");
    let ready = directory.path().join("ready");
    let release = directory.path().join("release");
    drop(JsonlStore::open(&sessions).unwrap());

    let mut first = spawn_child("a", &sessions, &ready, &release);
    wait_for(&ready);
    let mut second = spawn_child("b", &sessions, &ready, &release);
    let second_status = second.wait().unwrap();
    fs::write(&release, b"release").unwrap();
    let first_status = first.wait().unwrap();

    assert!(
        first_status.success(),
        "first child failed with {first_status}"
    );
    assert!(
        second_status.success(),
        "second child failed with {second_status}"
    );

    let store = JsonlStore::open_existing(&sessions).unwrap();
    assert_eq!(store.session_keys().unwrap(), ["a", "b"]);
}

#[test]
fn concurrent_same_session_rejects_stale_revision() {
    if let Ok(role) = env::var(CONFLICT_ROLE) {
        let sessions = PathBuf::from(env::var_os(CONFLICT_DIR).unwrap());
        let ready = PathBuf::from(env::var_os(CONFLICT_READY).unwrap());
        let release = PathBuf::from(env::var_os(CONFLICT_RELEASE).unwrap());
        let result_path = PathBuf::from(env::var_os(CONFLICT_RESULT).unwrap());
        let store = JsonlStore::open_existing(sessions).unwrap();
        let mut next = store.load("shared").unwrap();
        next.revision += 1;
        fs::write(ready.join(&role), b"ready").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !release.exists() {
            assert!(Instant::now() < deadline, "parent did not release child");
            thread::sleep(Duration::from_millis(10));
        }
        let outcome = match store.commit("shared", &next) {
            Ok(()) => 0,
            Err(Error::Conflict) => 1,
            Err(_) => 2,
        };
        fs::write(result_path, outcome.to_string()).unwrap();
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let sessions = directory.path().join("conflict");
    let ready = directory.path().join("ready");
    let release = directory.path().join("release");
    let result_a = directory.path().join("result-a");
    let result_b = directory.path().join("result-b");
    fs::create_dir(&ready).unwrap();
    let store = JsonlStore::open(&sessions).unwrap();
    store
        .commit(
            "shared",
            &Session {
                revision: 1,
                runs: Vec::new(),
            },
        )
        .unwrap();
    drop(store);

    let spawn = |role: &str, result: &Path| {
        Command::new(env::current_exe().unwrap())
            .args(["--exact", CONFLICT_TEST_NAME, "--nocapture"])
            .env(CONFLICT_ROLE, role)
            .env(CONFLICT_DIR, &sessions)
            .env(CONFLICT_READY, &ready)
            .env(CONFLICT_RELEASE, &release)
            .env(CONFLICT_RESULT, result)
            .spawn()
            .unwrap()
    };
    let mut first = spawn("a", &result_a);
    let mut second = spawn("b", &result_b);
    wait_for(&ready.join("a"));
    wait_for(&ready.join("b"));
    fs::write(&release, b"release").unwrap();
    assert!(first.wait().unwrap().success());
    assert!(second.wait().unwrap().success());
    let mut outcomes = [
        fs::read_to_string(result_a).unwrap(),
        fs::read_to_string(result_b).unwrap(),
    ];
    outcomes.sort();
    assert_eq!(outcomes, ["0", "1"]);
    assert_eq!(
        JsonlStore::open_existing(&sessions)
            .unwrap()
            .load("shared")
            .unwrap()
            .revision,
        2
    );
}
