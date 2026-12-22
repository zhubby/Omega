use clap::Parser;
use omega::*;
use omega_mcp::Mcp;
use omega_protocol::CliExitCode;
use omega_rig::{Protocol, RigModel};
use omega_sqlite::SqliteStore;
use std::{path::PathBuf, process::ExitCode, sync::Arc};

#[derive(Parser)]
#[command(about = "Run or resume an Omega command. Pending decisions exit with code 20.")]
struct Options {
    #[arg(required_unless_present = "list_skills")]
    prompt: Option<String>,
    #[arg(long, required_unless_present = "list_skills")]
    id: Option<String>,
    #[arg(long, default_value = ".omega/skills")]
    skills_dir: PathBuf,
    #[arg(long, conflicts_with = "skill")]
    list_skills: bool,
    #[arg(long, value_name = "NAME")]
    skill: Vec<String>,
    #[arg(long, default_value = "local")]
    session: String,
    #[arg(long, default_value = "omega.db")]
    db: PathBuf,
    #[arg(long, default_value = "http://127.0.0.1:18991")]
    endpoint: String,
    #[arg(long, default_value = "qwen3")]
    model: String,
    #[arg(long)]
    messages: bool,
    #[arg(long)]
    json: bool,
    #[arg(long)]
    mcp: Option<String>,
    #[arg(long, requires = "mcp", allow_hyphen_values = true)]
    arg: Vec<String>,
    #[arg(long, requires = "mcp")]
    demo: bool,
    #[arg(long, conflicts_with = "reject")]
    approve: Option<String>,
    #[arg(long)]
    reject: Option<String>,
    #[arg(long, requires = "result")]
    reconcile: Option<String>,
    #[arg(long, requires = "reconcile")]
    result: Option<String>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let options = Options::parse();
    let mut skills = Vec::new();
    if options.list_skills || !options.skill.is_empty() {
        let catalog = SkillCatalog::discover(&options.skills_dir)?;
        if options.list_skills {
            if options.json {
                let metadata = catalog.list().collect::<Vec<_>>();
                println!("{}", serde_json::to_string(&metadata)?);
            } else {
                for metadata in catalog.list() {
                    println!("{}", serde_json::to_string(metadata)?);
                }
            }
            return Ok(ExitCode::SUCCESS);
        }
        for name in &options.skill {
            skills.push(catalog.load(name)?);
        }
    }
    let prompt = options.prompt.ok_or("missing prompt")?;
    let id = options.id.ok_or("missing command id")?;
    let store = Arc::new(SqliteStore::open(&options.db)?);
    let protocol = if options.messages {
        Protocol::Messages
    } else {
        Protocol::Chat
    };
    let mut builder = if options.demo {
        let call = Call {
            id: "order-1".into(),
            name: "remote__order".into(),
            args: serde_json::json!({}),
        };
        let mut script = vec![];
        let saved = store.load(&options.session)?;
        if !saved
            .runs
            .iter()
            .any(|run| run.command == id && run.events.len() > 1)
        {
            script.push(vec![Frame::Call(call), Frame::Done]);
        }
        script.push(vec![Frame::Text("demo complete".into()), Frame::Done]);
        Runtime::builder(ScriptedModel::new(script))
    } else {
        let key = if options.endpoint.starts_with("https://") {
            std::env::var("OMEGA_API_KEY").unwrap_or_else(|_| "local".into())
        } else {
            "local".into()
        };
        Runtime::builder(RigModel::new(
            protocol,
            &options.endpoint,
            &options.model,
            &key,
        ))
    };
    for skill in skills {
        builder = builder.skill(skill);
    }
    if let Some(program) = options.mcp {
        let args = options.arg.iter().map(String::as_str).collect::<Vec<_>>();
        builder = Mcp::connect("remote", &program, &args)
            .await?
            .register(builder);
    }
    let version = serde_json::to_string(&(
        options.demo,
        options.messages,
        options.model,
        options.endpoint,
    ))?;
    let runtime = builder
        .store(store)
        .version(version)
        .policy(|call: &Call| call.name.starts_with("remote__"))
        .approval("local", 600)
        .build()?;
    let run = runtime.start(&options.session, &prompt, &id)?;
    let mut updates = run.subscribe();
    let mut decision = options
        .approve
        .map(|key| (key, true))
        .or_else(|| options.reject.map(|key| (key, false)));
    let mut resolution = options.reconcile.zip(options.result);
    let mut cursor = 0;
    loop {
        for event in run.read_after(cursor)? {
            println!("{}", serde_json::to_string(&event)?);
            cursor += 1;
            if let Event::Ended(result) = event {
                return Ok(if matches!(result, Outcome::Completed(_)) {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                });
            }
        }
        match run.phase()? {
            // Let the driver commit the expiry result before reporting the next
            // phase. A supplied decision must never carry over to the next call.
            Phase::Waiting(ticket) if ticket.is_expired() => decision = None,
            Phase::Waiting(ticket) if decision.is_some() => {
                let (key, allow) = decision.take().unwrap();
                match run.resolve(&key, "local", allow) {
                    Err(Error::Stale) if ticket.is_expired() => (),
                    result => result?,
                }
            }
            Phase::Reconcile(_) if resolution.is_some() => {
                let (key, result) = resolution.take().unwrap();
                run.reconcile(&key, "local", Ok(serde_json::from_str(&result)?))?;
            }
            Phase::Waiting(phase) => {
                eprintln!("{}", serde_json::to_string(&phase)?);
                return Ok(ExitCode::from(CliExitCode::NeedsApproval as u8));
            }
            Phase::Reconcile(phase) => {
                eprintln!("{}", serde_json::to_string(&phase)?);
                return Ok(ExitCode::from(CliExitCode::NeedsReconciliation as u8));
            }
            _ => (),
        }
        updates.changed().await?;
    }
}
