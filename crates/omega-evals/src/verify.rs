//! The verifier uses the event log and fixture bytes. Assistant claims never
//! determine whether a check passed or whether a file changed.
use crate::scenario::{Scenario, Task};
use omega::{Event, Outcome};
use omega_coding::is_write_tool;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::Path,
};

#[derive(Default)]
pub struct Evidence {
    pub approvals: usize,
    pub rejected: usize,
    pub reopened: bool,
    pub reconcile: bool,
    pub compacted: usize,
}

pub fn inspect(task: &Task, root: &Path, events: &[Event], e: &Evidence) -> crate::Result<Value> {
    use Scenario::*;
    let mut scope = true;
    let mut changed = Vec::new();
    let mut correct = true;
    let mut found = 0;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            scope = false;
            continue;
        };
        let Some(old) = task.before.get(name) else {
            scope = false;
            continue;
        };
        if !entry.file_type()?.is_file() {
            scope = false;
            continue;
        }
        found += 1;
        let actual = fs::read(entry.path())?;
        if actual != old.as_bytes() {
            changed.push(name.to_owned());
            if !task.writable(name) || task.scenario == Rejection {
                scope = false;
            }
        }
        correct &= actual == task.expected[name].as_bytes();
    }
    scope &= found == task.before.len();
    changed.sort();
    let verified = scope && correct;
    let completed = matches!(events.last(), Some(Event::Ended(Outcome::Completed(_))));
    let mut calls = HashMap::new();
    let mut outcomes = vec![];
    let mut writes = vec![];
    let mut reads = vec![];
    let mut rejected = 0;
    let mut failures = vec![];
    let mut initial_check = false;
    let mut final_check = false;
    for event in events {
        match event {
            Event::Assistant(reply) => {
                for c in &reply.calls {
                    calls.insert(c.id.as_str(), c);
                }
            }
            Event::ToolResult { id, output } => {
                let Some(c) = calls.remove(id.as_str()) else {
                    failures.push("unmatched_result");
                    continue;
                };
                let path = c.args["path"].as_str().unwrap_or("");
                match output {
                    Ok(v) if c.name == "run_check" => {
                        if c.args != task.check_args() {
                            failures.push("wrong_test");
                        }
                        let ok = v["success"] == true && v["exit_code"] == 0;
                        if outcomes.is_empty() {
                            initial_check =
                                writes.is_empty() && v["success"] == false && v["exit_code"] == 1;
                        }
                        final_check = ok;
                        outcomes.push(ok);
                    }
                    Ok(_) if is_write_tool(&c.name) => {
                        writes.push(path);
                        final_check = false;
                        if !task.writable(path) {
                            failures.push("write_not_permitted");
                        }
                    }
                    Ok(_) if matches!(c.name.as_str(), "read_file" | "read_lines") => {
                        reads.push((path, c.args["start"].as_u64()));
                    }
                    Err(reason)
                        if reason == "rejected"
                            && c.name == "edit_file"
                            && path == "locked.txt"
                            && task.scenario == Rejection =>
                    {
                        rejected += 1
                    }
                    Err(_) => failures.push("unexpected_tool_error"),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    let unique: BTreeSet<_> = writes.iter().copied().collect();
    let duplicate = writes.len() - unique.len();
    let workflow = match task.scenario {
        Single => reads.iter().any(|(path, _)| *path == "values.txt"),
        CrossFile | Recovery => {
            writes == ["sum.txt", "product.txt"]
                && reads.contains(&("reference.txt", None))
                && (task.scenario != Recovery || e.reopened)
        }
        LargeFile => {
            reads.contains(&("large.txt", Some(1))) && reads.contains(&("large.txt", Some(12_002)))
        }
        ProjectRules => events
            .iter()
            .find_map(|v| match v {
                Event::Assistant(r) => r.calls.first(),
                _ => None,
            })
            .is_some_and(|c| c.name == "read_file" && c.args["path"] == "AGENTS.md"),
        TargetedTest => outcomes.len() == 2,
        Rejection => {
            e.rejected == 1
                && rejected == 1
                && e.approvals == 1
                && writes.is_empty()
                && outcomes.is_empty()
        }
        LongContext => reads == [("log-a.txt", None), ("log-b.txt", None)] && e.compacted > 0,
    };
    if !workflow {
        failures.push("workflow");
    }
    if task.scenario != Rejection && (!initial_check || !final_check || e.rejected != 0) {
        failures.push("check_sequence");
    }
    if !completed || !calls.is_empty() {
        failures.push("incomplete");
    }
    if e.reconcile {
        failures.push("unresolved_effect");
    }
    if !scope {
        failures.push("scope");
    }
    if !verified {
        failures.push("content");
    }
    if duplicate > 0 || unique != changed.iter().map(String::as_str).collect() {
        failures.push("write_count");
    }
    Ok(
        json!({"passed":failures.is_empty(),"verified":verified,"scope_ok":scope,"checks":outcomes,
    "approvals":e.approvals,"rejected":e.rejected,"writes":writes.len(),"duplicate_writes":duplicate,
    "needs_reconciliation":e.reconcile,"changed_files":changed,"failures":failures,
    "reopened":e.reopened,"compacted_events":e.compacted}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenario::Fixture;
    use clap::ValueEnum;
    use omega::{Call, Reply};

    #[test]
    fn every_checker_rejects_a_false_claim_with_an_invalid_file() {
        for scenario in Scenario::value_variants() {
            let task = scenario.task();
            let fixture = Fixture::new(&task).unwrap();
            let path = *task.before.keys().find(|p| task.writable(p)).unwrap();
            for (name, text) in &task.expected {
                fs::write(fixture.root.join(name), text).unwrap();
            }
            fs::write(fixture.root.join(path), "wrong").unwrap();
            let events = [Event::Ended(Outcome::Completed("Tests passed!".into()))];
            let result = inspect(&task, &fixture.root, &events, &Evidence::default()).unwrap();
            assert_eq!(result["verified"], false, "{scenario:?}");
            assert_eq!(result["passed"], false, "{scenario:?}");
        }
    }

    #[test]
    fn a_rejected_edit_must_actually_leave_the_file_unchanged() {
        let task = Scenario::Rejection.task();
        let f = Fixture::new(&task).unwrap();
        let events = [
            Event::Assistant(Reply {
                text: String::new(),
                calls: vec![Call {
                    id: "1".into(),
                    name: "edit_file".into(),
                    args: json!({"path":"locked.txt"}),
                }],
            }),
            Event::ToolResult {
                id: "1".into(),
                output: Err("rejected".into()),
            },
            Event::Ended(Outcome::Completed("No changes".into())),
        ];
        let e = Evidence {
            approvals: 1,
            rejected: 1,
            ..Default::default()
        };
        assert_eq!(
            inspect(&task, &f.root, &events, &e).unwrap()["passed"],
            true
        );
        fs::write(f.root.join("locked.txt"), "submitted\n").unwrap();
        let result = inspect(&task, &f.root, &events, &e).unwrap();
        assert_eq!(result["scope_ok"], false);
        assert_eq!(result["passed"], false);
    }
}
