//! Repeatable coding behavior evaluation. No network traffic by default.
mod scenario;
mod verify;

use clap::{Parser, ValueEnum};
use omega::*;
use omega_coding::{CodingHost, is_coding_tool};
use omega_rig::{RigModel, RigProtocol};
use omega_sqlite::SqliteStore;
use scenario::{Fixture, Scenario, Task};
use serde_json::{Value, json};
use std::{
    process::ExitCode,
    sync::Arc,
    time::{Duration, Instant},
};
use verify::Evidence;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
#[derive(Parser)]
#[command(version)]
struct Options {
    #[arg(long,default_value_t=3,value_parser=clap::value_parser!(u16).range(1..=100))]
    trials: u16,
    /// Select one workflow. Omitting both --scenario and --suite keeps the v1 output.
    #[arg(long, value_enum, conflicts_with = "suite")]
    scenario: Option<Scenario>,
    /// Exercise all eight workflows.
    #[arg(long)]
    suite: bool,
    /// Export synthetic benchmark data. Never send the expected files to a model.
    #[arg(long,conflicts_with_all=["live","suite","scenario"])]
    fixtures: bool,
    /// Allow model requests to the explicitly selected endpoint. May incur cost.
    #[arg(long,requires_all=["endpoint","model"])]
    live: bool,
    #[arg(long, requires = "live")]
    endpoint: Option<String>,
    #[arg(long, requires = "live")]
    model: Option<String>,
    #[arg(long, default_value = "chat")]
    protocol: RigProtocol,
}

fn builder(
    opts: &Options,
    task: &Task,
    fixture: &Fixture,
    script: &ScriptedModel,
) -> Result<Builder> {
    let mut model = if opts.live {
        let endpoint = opts.endpoint.as_ref().ok_or("missing endpoint")?;
        let token = if endpoint.starts_with("https://") {
            std::env::var("OMEGA_API_KEY")?
        } else {
            "local".into()
        };
        Runtime::builder(RigModel::from_protocol(
            opts.protocol,
            endpoint,
            opts.model.as_ref().ok_or("missing model")?,
            &token,
        ))
    } else {
        Runtime::builder(script.clone())
    };
    if task.scenario == Scenario::LongContext {
        model = model.token_budget(TokenBudget::new(12_000, 4096));
    }
    let mut host = CodingHost::new(&fixture.root)?
        .allow_write()
        .with_checks_file(&fixture.checks)?;
    if task.scenario == Scenario::LargeFile {
        host = host.allow_large_edits();
    }
    Ok(host
        .register(model)
        .policy(|c: &Call| is_coding_tool(&c.name))
        .approval("eval", 60)
        .limits(12, 20)
        .model_timeout(Duration::from_secs(60))
        .tool_timeout(Duration::from_secs(8)))
}

fn allowed(task: &Task, c: &Call) -> bool {
    let path = c.args["path"].as_str().unwrap_or("");
    match c.name.as_str() {
        "run_check" => task.scenario != Scenario::Rejection && c.args == task.check_args(),
        "read_lines" | "read_file" => task.before.contains_key(path),
        "edit_file" | "replace_text" => task.scenario != Scenario::Rejection && task.writable(path),
        _ => false,
    }
}

// Drop the entire Tokio scheduler at the approval boundary. This stops the
// original driver before a new runtime reopens SQLite with the pending ticket.
async fn stage(
    opts: &Options,
    task: &Task,
    fixture: &Fixture,
    script: &ScriptedModel,
    e: &mut Evidence,
    pending: &mut Option<Ticket>,
) -> Result<Option<Value>> {
    let mut b = builder(opts, task, fixture, script)?;
    if task.scenario == Scenario::Recovery {
        b = b.store(Arc::new(SqliteStore::open(&fixture.db)?));
    }
    let rt = b.build()?;
    let run = if pending.is_some() {
        rt.resume("trial", "fix")?
    } else {
        rt.start("trial", task.prompt, "fix")?
    };
    let mut updates = run.subscribe();
    loop {
        if matches!(run.events()?.last(), Some(Event::Ended(_))) {
            break;
        }
        if let Some(report) = run.token_report()? {
            e.compacted = e.compacted.max(report.compacted_events);
        }
        match run.phase()? {
            Phase::Waiting(ticket) => {
                if let Some(saved) = pending.take() {
                    if ticket != saved {
                        return Err("restored approval changed".into());
                    }
                    e.reopened = true;
                } else if task.scenario == Scenario::Recovery
                    && !e.reopened
                    && ticket.call.args["path"] == "product.txt"
                    && ticket.call.name == "edit_file"
                {
                    if std::fs::read_to_string(fixture.root.join("sum.txt"))?
                        != task.expected["sum.txt"]
                    {
                        return Err("first change was not committed".into());
                    }
                    *pending = Some(ticket);
                    return Ok(None);
                }
                let grant = allowed(task, &ticket.call);
                run.resolve(&ticket.key, "eval", grant)?;
                e.approvals += 1;
                if !grant {
                    e.rejected += 1;
                }
            }
            Phase::Reconcile(_) => {
                e.reconcile = true;
                break;
            }
            _ => {}
        }
        updates.changed().await?;
    }
    let mut report = verify::inspect(task, &fixture.root, &run.events()?, e)?;
    report["usage"] = json!(run.token_usage()?);
    report["model_attempts"] = json!(run.model_reports()?.len());
    report["model_errors"] = json!(
        run.model_reports()?
            .iter()
            .filter_map(|m| m.error)
            .collect::<Vec<_>>()
    );
    Ok(Some(report))
}

fn trial(options: &Options, task: &Task, index: u16) -> Result<Value> {
    let fixture = Fixture::new(task)?;
    let mut evidence = Evidence::default();
    let mut pending = None;
    let script = task.script();
    let start = Instant::now();
    loop {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        if let Some(mut report) = runtime.block_on(stage(
            options,
            task,
            &fixture,
            &script,
            &mut evidence,
            &mut pending,
        ))? {
            report["trial"] = index.into();
            report["elapsed_ms"] = json!(start.elapsed().as_millis());
            if options.suite || options.scenario.is_some() {
                report["scenario"] = task.scenario.name().into();
            } else {
                for key in [
                    "changed_files",
                    "failures",
                    "reopened",
                    "compacted_events",
                    "model_errors",
                ] {
                    report.as_object_mut().unwrap().remove(key);
                }
            }
            return Ok(report);
        }
    }
}

fn main() -> Result<ExitCode> {
    let opts = Options::parse();
    if opts.fixtures {
        let data: Vec<_> = Scenario::value_variants()
            .iter()
            .map(|id| {
                let task = id.task();
                json!({
                    "id":id.name(),"prompt":task.prompt,"before":task.before,
                    "expected":task.expected,"check":task.check_args()
                })
            })
            .collect();
        println!("{}", json!({"format":"omega-fixtures-v1","tasks":data}));
        return Ok(ExitCode::SUCCESS);
    }
    let mut reports = Vec::new();
    let selected = opts.scenario.unwrap_or(Scenario::Single);
    let suite = opts.suite || opts.scenario.is_some();
    let cases = if opts.suite {
        Scenario::value_variants()
    } else {
        std::slice::from_ref(&selected)
    };
    for id in cases {
        let task = id.task();
        for n in 1..=opts.trials {
            match trial(&opts, &task, n) {
                Ok(report) => reports.push(report),
                Err(error) if suite => {
                    let reason = error
                        .downcast_ref::<omega::Error>()
                        .map_or("harness_error", |e| e.code());
                    reports.push(
                        json!({"trial":n,"scenario":id.name(),"passed":false,"failures":[reason]}),
                    );
                }
                Err(err) => return Err(err),
            }
        }
    }
    let passed = reports.iter().filter(|r| r["passed"] == true).count();
    let format = if suite {
        "omega-eval-v2"
    } else {
        "omega-eval-v1"
    };
    println!(
        "{}",
        json!({"format":format,"live":opts.live,"model":opts.model,"protocol":opts.protocol.as_str(),"passed":passed,"trials":reports})
    );
    Ok(if passed == reports.len() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compatible_single_case_output() {
        let report = trial(&Options::parse_from(["eval"]), &Scenario::Single.task(), 1).unwrap();
        assert_eq!(report["checks"], json!([false, true]));
        assert_eq!(report["approvals"], 4);
        assert_eq!(report["passed"], true);
        assert!(report.get("scenario").is_none());
    }

    #[test]
    fn every_case_passes_its_actual_runtime_workflow() {
        for scenario in Scenario::value_variants() {
            let report = trial(
                &Options::parse_from(["eval", "--suite"]),
                &scenario.task(),
                1,
            )
            .unwrap();
            assert_eq!(report["passed"], true, "{scenario:?} {report}");
        }
    }
}
