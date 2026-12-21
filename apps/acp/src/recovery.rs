use super::{Options, build_runtime, unresolved_write};
use clap::{Args, Subcommand, ValueEnum};
use omega::{Event, Phase, RestrictedWorkspace, RunStore, Runtime, Ticket};
use omega_sqlite::SqliteStore;
use serde_json::{Value, json};
use std::{io::Read, path::PathBuf, sync::Arc};
use uuid::Uuid;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Subcommand)]
pub enum Command {
    Recovery {
        #[command(subcommand)]
        action: Action,
    },
}

#[derive(Subcommand)]
pub enum Action {
    List,
    Inspect(Selector),
    Resolve {
        #[command(flatten)]
        selector: Selector,
        #[arg(long)]
        evidence: PathBuf,
        #[arg(long, value_enum)]
        outcome: Decision,
        #[arg(long)]
        reason: Option<String>,
    },
}

#[derive(Args)]
pub struct Selector {
    #[arg(long)]
    session: Uuid,
    #[arg(long)]
    cwd: PathBuf,
}

#[derive(Clone, ValueEnum)]
pub enum Decision {
    Success,
    Failure,
}

struct Inspection {
    report: Value,
    runtime: Runtime,
    key: String,
    revision: i64,
    ticket: Ticket,
}

fn phase_name(phase: &Phase) -> &'static str {
    phase.as_str()
}

fn inspect(options: &Options, store: Arc<SqliteStore>, selector: &Selector) -> Result<Inspection> {
    let root = options
        .workspace_root
        .as_ref()
        .ok_or("--workspace-root is required for recovery")?;
    if !selector.cwd.is_absolute() {
        return Err("--cwd must be absolute".into());
    }
    let cwd = selector.cwd.canonicalize()?;
    if !cwd.is_dir() || !cwd.starts_with(root) {
        return Err("--cwd must be inside --workspace-root".into());
    }
    let session = selector.session.to_string();
    let key = serde_json::to_string(&("acp-v1", &session, &cwd))?;
    let runtime = build_runtime(options, store.clone(), &cwd).map_err(|(_, reason)| reason)?;
    let (revision, ticket) = runtime.inspect_reconciliation(&key)?;
    if !unresolved_write(&omega::Phase::Reconcile(ticket.clone())) {
        return Err("not a coding write".into());
    }
    let prepared = ticket.prepared.as_ref().ok_or("missing prepared diff")?;
    let path = prepared["path"].as_str().ok_or("missing prepared path")?;
    let old = match prepared.get("oldText") {
        Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.as_str()),
        _ => return Err("invalid prepared oldText".into()),
    };
    let new = prepared["newText"]
        .as_str()
        .ok_or("missing prepared newText")?;
    let workspace = RestrictedWorkspace::new(&cwd)?;
    let current = workspace
        .read_optional_limited(path, 65_536)
        .and_then(|bytes| {
            bytes
                .map(|bytes| {
                    let text = String::from_utf8(bytes)
                        .map_err(|_| "current file is not UTF-8".to_string())?;
                    if text.contains('\0') {
                        return Err("current file contains NUL".into());
                    }
                    Ok(text)
                })
                .transpose()
        });
    let (classification, current) = match current {
        Ok(text) => {
            let classification = if text.as_deref() == Some(new) {
                "after"
            } else if text.as_deref() == old {
                "before"
            } else {
                "diverged"
            };
            (
                classification,
                json!({"state":if text.is_some() {"text"} else {"missing"},"text":text}),
            )
        }
        Err(reason) => (
            "unavailable",
            json!({"state":"unavailable","reason":reason}),
        ),
    };
    let snapshot = store.load(&key)?;
    let record = snapshot.runs.last().ok_or("missing run")?;
    let report = json!({
        "format":"omega-acp-recovery-v1", "database":options.db.canonicalize()?,
        "sessionId":session, "cwd":cwd, "workspaceRoot":root,
        "revision":revision, "command":record.command, "config":record.config,
        "phase":phase_name(&record.phase), "ticket":ticket, "classification":classification, "current":current
    });
    Ok(Inspection {
        report,
        runtime,
        key,
        revision,
        ticket,
    })
}

pub fn run(options: &Options, store: Arc<SqliteStore>, command: &Command) -> Result<()> {
    let root = options
        .workspace_root
        .as_ref()
        .ok_or("--workspace-root is required for recovery")?;
    if !options.allow_write {
        return Err("--allow-write is required for coding write recovery".into());
    }
    let Command::Recovery { action } = command;
    let output = match action {
        Action::List => {
            let mut pending = Vec::new();
            for key in store.session_keys()? {
                let Ok((version, session, cwd)) =
                    serde_json::from_str::<(String, String, PathBuf)>(&key)
                else {
                    continue;
                };
                if version != "acp-v1" || !cwd.starts_with(root) {
                    continue;
                }
                let snapshot = store.load(&key)?;
                if let Some(record) = snapshot.runs.last()
                    && unresolved_write(&record.phase)
                    && !matches!(record.events.last(), Some(Event::Ended(_)))
                {
                    let ticket = match &record.phase {
                        Phase::Executing(ticket) | Phase::Reconcile(ticket) => &ticket.key,
                        _ => continue,
                    };
                    pending.push(json!({"sessionId":session,"cwd":cwd,"command":record.command,"ticket":ticket,"phase":phase_name(&record.phase),"revision":snapshot.revision}));
                }
            }
            json!(pending)
        }
        Action::Inspect(selector) => inspect(options, store, selector)?.report,
        Action::Resolve {
            selector,
            evidence,
            outcome,
            reason,
        } => {
            let mut bytes = Vec::new();
            std::fs::File::open(evidence)?
                .take(2_097_153)
                .read_to_end(&mut bytes)?;
            if bytes.len() > 2_097_152 {
                return Err("evidence exceeds 2 MiB".into());
            }
            let expected: Value = serde_json::from_slice(&bytes)?;
            let inspection = inspect(options, store, selector)?;
            if inspection.report != expected {
                return Err("stale or mismatched evidence; inspect again before deciding".into());
            }
            let classification = inspection.report["classification"]
                .as_str()
                .unwrap_or_default();
            let result = match outcome {
                Decision::Success if classification == "after" && reason.is_none() => {
                    let prepared = inspection.ticket.prepared.as_ref().ok_or("missing prepared diff")?;
                    Ok(json!({"path":prepared["path"],"bytes":prepared["newText"].as_str().ok_or("missing newText")?.len()}))
                }
                Decision::Failure if classification == "before" => {
                    let reason = reason.as_deref().filter(|reason| !reason.trim().is_empty() && reason.len() <= 4096)
                        .ok_or("failure requires a nonempty --reason of at most 4096 bytes")?;
                    Err(format!("operator reconciliation: {reason}"))
                }
                _ => return Err("success requires after evidence; failure requires before evidence and --reason; uncertain outcomes remain unresolved".into()),
            };
            inspection.runtime.reconcile_stored(
                &inspection.key,
                inspection.revision,
                &inspection.ticket,
                result,
            )?;
            json!({"sessionId":selector.session.to_string(),"ticket":inspection.ticket.key,"status":"reconciled"})
        }
    };
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}
