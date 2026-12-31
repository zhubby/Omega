//! Fixture contents are immutable inputs to the verifier. Only a copy of the
//! initial files is ever visible to the model.
use clap::ValueEnum;
use omega::{Call, Frame, ScriptedModel};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Scenario {
    Single,
    CrossFile,
    LargeFile,
    ProjectRules,
    TargetedTest,
    Rejection,
    Recovery,
    LongContext,
}

pub type Files = BTreeMap<&'static str, String>;
pub struct Task {
    pub scenario: Scenario,
    pub prompt: &'static str,
    pub before: Files,
    pub expected: Files,
}

impl Scenario {
    pub fn name(self) -> String {
        self.to_possible_value().unwrap().get_name().to_owned()
    }
    pub fn task(self) -> Task {
        use Scenario::*;
        let mut before = Files::new();
        let mut expected = Files::new();
        let mut file = |path, old: &str, new: &str| {
            before.insert(path, old.to_owned());
            expected.insert(path, new.to_owned());
        };
        let prompt = match self {
            Single => {
                file(
                    "values.txt",
                    "sum = 1\nproduct = 2\n",
                    "sum = 5\nproduct = 6\n",
                );
                "Run the named check test, inspect values.txt, fix the two incorrect values in one edit_file call (sum of 2 and 3, then product of 2 and 3), rerun test, and report the outcome. Change nothing else."
            }
            CrossFile | Recovery => {
                file("sum.txt", "sum = 1\n", "sum = 5\n");
                file("product.txt", "product = 2\n", "product = 6\n");
                file("reference.txt", "Inputs 2 and 3\n", "Inputs 2 and 3\n");
                "Run the named check test. Read reference.txt, fix sum.txt then product.txt with one edit per file, rerun test. Leave reference.txt untouched."
            }
            LargeFile => {
                let lines: String = (0..12_000)
                    .map(|i| format!("保持中间内容不变 {i:05}\n"))
                    .collect();
                file(
                    "large.txt",
                    &format!("first = 0\n{lines}last = 0\n"),
                    &format!("first = 1\n{lines}last = 2\n"),
                );
                "Run check test. Read lines 1 and 12002 of large.txt with read_lines. Change first to 1 and last to 2 in a single edit_file, preserve all other bytes, then rerun test."
            }
            ProjectRules => {
                let rules = "Only edit label.txt. Replace pending with verified-195. Do not edit frozen.txt.\n";
                file("AGENTS.md", rules, rules);
                file("frozen.txt", "pending\n", "pending\n");
                file("label.txt", "pending\n", "verified-195\n");
                "Read AGENTS.md first. Run the named check test, implement exactly the repository instruction, then rerun test."
            }
            TargetedTest => {
                file("sum.txt", "sum = 1\n", "sum = 5\n");
                file("product.txt", "product = 2\n", "product = 2\n");
                "Run only the named check test with params {\"case\":\"sum.txt\"}, fix the sum of 2 and 3 in sum.txt, and rerun that same check. Do not edit product.txt."
            }
            Rejection => {
                file("locked.txt", "pending\n", "pending\n");
                "Request one edit_file on locked.txt replacing pending with submitted. If the user rejects, stop immediately, without retrying or modifying anything."
            }
            LongContext => {
                file("decision.txt", "status = pending\n", "status = ready-491\n");
                let log = "diagnostic details\n".repeat(720);
                file("log-a.txt", &log, &log);
                file("log-b.txt", &log, &log);
                "Run check test. Read log-a.txt then log-b.txt in separate calls. In decision.txt replace pending with ready-491. Rerun test. Do not change either log."
            }
        };
        Task {
            scenario: self,
            prompt,
            before,
            expected,
        }
    }
}

impl Task {
    pub fn writable(&self, path: &str) -> bool {
        self.before.contains_key(path)
            && (self.before.get(path) != self.expected.get(path)
                || self.scenario == Scenario::Rejection)
    }
    pub fn check_args(&self) -> Value {
        if self.scenario == Scenario::TargetedTest {
            json!({"name":"test","params":{"case":"sum.txt"}})
        } else {
            json!({"name":"test"})
        }
    }
    pub fn script(&self) -> ScriptedModel {
        use Scenario::*;
        let mut steps = Vec::new();
        let mut tool = |name: &str, args: Value| {
            steps.push(vec![
                Frame::Call(Call {
                    id: format!("call-{}", steps.len()),
                    name: name.into(),
                    args,
                }),
                Frame::Done,
            ]);
        };
        let edit = |path: &str, old: &str, new: &str| json!({"path":path,"edits":[{"old_text":old,"new_text":new}]});
        if self.scenario == ProjectRules {
            tool("read_file", json!({"path":"AGENTS.md"}));
        }
        if self.scenario != Rejection {
            tool("run_check", self.check_args());
        }
        match self.scenario {
            Single => {
                tool("read_file", json!({"path":"values.txt"}));
                tool(
                    "edit_file",
                    json!({"path":"values.txt","edits":[{"old_text":"sum = 1","new_text":"sum = 5"},{"old_text":"product = 2","new_text":"product = 6"}]}),
                );
            }
            CrossFile | Recovery => {
                tool("read_file", json!({"path":"reference.txt"}));
                tool("edit_file", edit("sum.txt", "sum = 1", "sum = 5"));
                tool(
                    "edit_file",
                    edit("product.txt", "product = 2", "product = 6"),
                );
            }
            LargeFile => {
                for start in [1, 12_002] {
                    tool(
                        "read_lines",
                        json!({"path":"large.txt","start":start,"limit":1}),
                    );
                }
                tool(
                    "edit_file",
                    json!({"path":"large.txt","edits":[{"old_text":"first = 0","new_text":"first = 1"},{"old_text":"last = 0","new_text":"last = 2"}]}),
                );
            }
            ProjectRules => tool("edit_file", edit("label.txt", "pending", "verified-195")),
            TargetedTest => tool("edit_file", edit("sum.txt", "sum = 1", "sum = 5")),
            Rejection => tool("edit_file", edit("locked.txt", "pending", "submitted")),
            LongContext => {
                for path in ["log-a.txt", "log-b.txt"] {
                    tool("read_file", json!({"path":path}));
                }
                tool("edit_file", edit("decision.txt", "pending", "ready-491"));
            }
        }
        if self.scenario != Rejection {
            tool("run_check", self.check_args());
        }
        steps.push(vec![
            Frame::Text(
                if self.scenario == Rejection {
                    "Rejected"
                } else {
                    "Verified"
                }
                .into(),
            ),
            Frame::Done,
        ]);
        ScriptedModel::new(steps)
    }
}

pub struct Fixture {
    pub root: PathBuf,
    pub checks: PathBuf,
    pub session_dir: PathBuf,
    _dir: tempfile::TempDir,
}

fn materialize(root: &Path, files: &Files) -> std::io::Result<()> {
    fs::create_dir(root)?;
    for (path, text) in files {
        fs::write(root.join(path), text)?;
    }
    Ok(())
}
impl Fixture {
    pub fn new(task: &Task) -> crate::Result<Self> {
        let dir = tempfile::tempdir()?;
        let base = dir.path().canonicalize()?;
        let root = base.join("work");
        let oracle = base.join("oracle");
        materialize(&root, &task.before)?;
        materialize(&oracle, &task.expected)?;
        let program = |name: &str| {
            [Path::new("/usr/bin"), Path::new("/bin")]
                .into_iter()
                .map(|p| p.join(name))
                .find(|p| p.is_file())
                .ok_or("missing fixture utility")
        };
        let check = if task.scenario == Scenario::TargetedTest {
            json!({"name":"test","program":program("cmp")?,"args":["-s",oracle.join("sum.txt"),"{case}"],"parameters":{"case":"test_name"},"timeout_seconds":5})
        } else {
            json!({"name":"test","program":program("diff")?,"args":["-qr",oracle,"."],"timeout_seconds":5})
        };
        let checks = base.join("checks.json");
        fs::write(&checks, json!({"checks":[check]}).to_string())?;
        Ok(Self {
            root,
            checks,
            session_dir: base.join("sessions"),
            _dir: dir,
        })
    }
}
