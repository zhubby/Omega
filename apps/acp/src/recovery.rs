use super::{Options, build_runtime, unresolved_write};
use clap::{Args, Subcommand, ValueEnum};
use omega::{Event, Phase, RestrictedWorkspace, RunStore, Runtime, Ticket};
use omega_jsonl::JsonlStore;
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
    runtime: Option<Runtime>,
    key: String,
    revision: i64,
    ticket: Ticket,
}

fn phase_name(phase: &Phase) -> &'static str {
    phase.as_str()
}

// The runtime wraps its initial identity in additional JSON tuples for
// optional settings. Inspect only the pinned identity, never the external service.
fn verify_offline(options: &Options, record: &omega::Record, ticket: &Ticket) -> Result<()> {
    let expected = super::host_version(options, true).map_err(|(_, reason)| reason)?;
    // Operators must specify an inspection root even for external-only sessions.
    let external_only = super::host_version(options, false).map_err(|(_, reason)| reason)?;
    let allow_external_only =
        !options.allow_write && !omega_coding::is_coding_tool(&ticket.call.name);
    let mut identity: Value = serde_json::from_str(&record.config)?;
    for _ in 0..10 {
        if identity[0].as_str() == Some(&expected)
            || (allow_external_only && identity[0].as_str() == Some(&external_only))
        {
            let tools = identity[3].as_array().ok_or("missing stored catalog")?;
            if identity[1] != json!(["acp", 300])
                || !tools
                    .iter()
                    .any(|t| t[0] == ticket.call.name && t[5] == ticket.binding)
            {
                return Err("ticket does not match the original catalog".into());
            }
            return Ok(());
        }
        let inner = identity[0]
            .as_str()
            .ok_or("recovery configuration mismatch")?;
        identity = serde_json::from_str(inner).map_err(|_| "recovery configuration mismatch")?;
    }
    Err("recovery configuration mismatch".into())
}

fn inspect(options: &Options, store: Arc<JsonlStore>, selector: &Selector) -> Result<Inspection> {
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
    let snapshot = store.load(&key)?;
    snapshot.validate()?;
    let record = snapshot.runs.last().ok_or("missing run")?;
    let revision = snapshot.revision;
    let (Phase::Executing(ticket) | Phase::Reconcile(ticket)) = &record.phase else {
        return Err("missing pending effects".into());
    };
    let ticket = ticket.clone();
    if ticket.principal != "acp"
        || ticket.replay_safe
        || matches!(record.events.last(), Some(Event::Ended(_)))
    {
        return Err("not an unresolved ACP effect".into());
    }
    let runtime = if options.host.mcp_config.is_some() || options.host.extensions.is_some() {
        verify_offline(options, record, &ticket)?;
        None
    } else {
        let runtime = build_runtime(options, store.clone(), &cwd).map_err(|(_, reason)| reason)?;
        runtime.inspect_reconciliation(&key)?;
        Some(runtime)
    };
    let external = !omega_coding::is_write_tool(&ticket.call.name);
    if external {
        let report = json!({"format":"omega-acp-recovery-v1","sessionDir":store.dir().canonicalize()?,"sessionId":session,"cwd":cwd,"workspaceRoot":root,"revision":revision,"command":record.command,"config":record.config,"phase":phase_name(&record.phase),"ticket":ticket,"classification":"external"});
        return Ok(Inspection {
            report,
            runtime,
            key,
            revision,
            ticket,
        });
    }
    if !options.allow_write {
        return Err("--allow-write is required for coding write recovery".into());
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
        .read_optional_limited(
            path,
            if options.host.large_edits && ticket.call.name == "edit_file" {
                4 * 1024 * 1024
            } else {
                65_536
            },
        )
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
    let report = json!({
        "format":"omega-acp-recovery-v1", "sessionDir":store.dir().canonicalize()?,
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

pub fn run(options: &Options, store: Arc<JsonlStore>, command: &Command) -> Result<()> {
    let root = options
        .workspace_root
        .as_ref()
        .ok_or("--workspace-root is required for recovery")?;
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
            let limit = if options.host.large_edits {
                96 * 1024 * 1024
            } else {
                2_097_152
            };
            std::fs::File::open(evidence)?
                .take(limit + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 > limit {
                return Err("evidence exceeds size limit".into());
            }
            let expected: Value = serde_json::from_slice(&bytes)?;
            let inspection = inspect(options, store.clone(), selector)?;
            if inspection.report != expected {
                return Err("stale or mismatched evidence; inspect again before deciding".into());
            }
            let classification = inspection.report["classification"]
                .as_str()
                .unwrap_or_default();
            let result = match outcome {
                _ if classification=="external"=>{
                    let note=reason.as_deref().filter(|s| !s.trim().is_empty() && s.len()<=4096).ok_or("external outcomes require an independent verification in --reason")?;
                    match outcome {
                        Decision::Success=>Ok(json!({"operatorVerified":true,"reason":note})),
                        Decision::Failure=>Err(format!("operator reconciliation: {note}")),
                    }
                }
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
            if let Some(runtime) = inspection.runtime {
                runtime.reconcile_stored(
                    &inspection.key,
                    inspection.revision,
                    &inspection.ticket,
                    result,
                )?;
            } else {
                let mut snapshot = store.load(&inspection.key)?;
                snapshot.resolve_effect(inspection.revision, &inspection.ticket, "acp", result)?;
                store.commit_latest(&inspection.key, &snapshot)?;
            }
            json!({"sessionId":selector.session.to_string(),"ticket":inspection.ticket.key,"status":"reconciled"})
        }
    };
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}
