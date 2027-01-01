mod config;

use clap::{Args, CommandFactory, Parser, Subcommand, error::ErrorKind};
use omega::*;
use omega_host::{ConfigOptions, HostOptions, WorkspaceOptions};
use omega_jsonl::JsonlStore;
use omega_mcp::Mcp;
use omega_protocol::CliExitCode;
use std::{num::NonZeroUsize, path::PathBuf, process::ExitCode, sync::Arc, time::Duration};

type CliResult<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Parser)]
#[command(
    name = "omega",
    version,
    subcommand_negates_reqs = true,
    about = "Start the interactive terminal, or run a single prompt with --id.",
    override_usage = "omega [TUI OPTIONS]\n       omega [OPTIONS] --id <ID> <PROMPT>\n       omega <COMMAND> [OPTIONS]",
    after_help = "Run 'omega tui --help' for terminal options. Pending approvals exit with code 20."
)]
struct Options {
    /// Write redacted JSON Lines diagnostics to a new file.
    #[arg(long, global = true, value_name = "PATH")]
    trace_file: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
    /// One-shot prompt. Use -- before a prompt that matches a command name.
    #[arg(required_unless_present = "list_skills", requires = "id")]
    prompt: Option<String>,
    #[arg(long, global = true)]
    id: Option<String>,
    #[arg(long, conflicts_with = "skill")]
    list_skills: bool,
    /// Session name (terminal for interactive use, local for one-shot prompts).
    #[arg(
        long,
        global = true,
        default_value = "local",
        hide_default_value = true
    )]
    session: String,
    /// Directory for JSONL session files. Overrides OMEGA_SESSION_DIR.
    #[arg(long, global = true, value_name = "DIR")]
    session_dir: Option<PathBuf>,
    #[arg(long, global = true)]
    json: bool,
    #[command(flatten)]
    run: RunOptions,
}

#[derive(Subcommand)]
enum Command {
    /// Show and manage the global TOML configuration without starting a session.
    #[command(
        defer(config::help),
        after_help = "Use --config PATH to select another file. Changes apply on the next launch.\n\nExamples\n  omega config get model.name\n  omega config set permissions.read ask\n  omega config unset model.temperature"
    )]
    Config {
        #[command(subcommand)]
        action: Option<config::Action>,
    },
    /// Show the configured model or list model profiles and login availability.
    Models,
    /// Read stored sessions offline or explicitly resume a saved command.
    Sessions {
        #[command(subcommand)]
        action: Option<Sessions>,
    },
}

#[derive(Parser)]
#[command(name = "omega", version)]
enum Mode {
    /// Open the interactive terminal (default).
    Tui(Box<omega_tui::Options>),
    /// Serve the Agent Client Protocol over standard input and output.
    Acp(Box<omega_acp::Options>),
    /// Run coding evaluations offline or against an explicit live model.
    Evals(omega_evals::Options),
}

impl Mode {
    fn run(self) -> CliResult<ExitCode> {
        // Evaluations create and tear down their own runtimes to test recovery.
        let runtime = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
        };
        match self {
            Self::Tui(options) => runtime()?.block_on(omega_tui::run(*options))?,
            Self::Acp(options) => runtime()?.block_on(omega_acp::run(*options))?,
            Self::Evals(options) => return omega_evals::run(options),
        }
        Ok(ExitCode::SUCCESS)
    }
}

#[derive(Subcommand)]
enum Sessions {
    /// Print an array of stored session IDs.
    List,
    /// Show the revision and command states without conversation content.
    Inspect {
        /// Number of command records to skip.
        #[arg(long)]
        offset: Option<usize>,
        /// Maximum number of command records to return.
        #[arg(long)]
        limit: Option<NonZeroUsize>,
    },
    /// Print saved events for a command, defaulting to the latest.
    Replay {
        /// Number of events to skip in the selected command.
        #[arg(long)]
        offset: Option<usize>,
        /// Maximum number of events to print.
        #[arg(long)]
        limit: Option<NonZeroUsize>,
    },
    /// Verify the complete session history and print a redacted summary.
    Verify,
    /// Print the complete session snapshot as JSON. May contain sensitive data.
    Export,
    /// Branch completed conversation through --id, excluding all approvals.
    Fork {
        #[arg(long)]
        to: String,
        #[arg(long)]
        summary: Option<String>,
    },
    /// List branch names and parents, optionally filtering names and operator summaries.
    Tree { query: Option<String> },
    /// Make a new session from the most recent successful tip.
    Clone {
        #[arg(long)]
        to: String,
        #[arg(long)]
        summary: Option<String>,
    },
    /// Inspect usage, model attempts and queue counts without prompt text.
    Metrics,
    /// Resume an existing command using its saved input and original settings.
    Resume,
}

#[derive(Args)]
struct RunOptions {
    #[command(flatten)]
    host: HostOptions,
    #[command(flatten)]
    workspace: WorkspaceOptions,
    /// Attach a workspace image to a new command.
    #[arg(long, global = true, conflicts_with = "no_workspace")]
    image: Vec<PathBuf>,
    #[arg(skip)]
    resuming: bool,
    #[arg(long, global = true)]
    compact: bool,
    #[arg(long, global = true)]
    steer: Option<String>,
    #[arg(long, global = true)]
    follow_up: Option<String>,
    #[arg(long, global = true)]
    signal: Option<String>,
    #[arg(long, global = true, conflicts_with = "signal")]
    wait_for: Option<String>,
    #[command(flatten)]
    config: ConfigOptions,
    #[arg(global = true, long, conflicts_with_all = ["protocol", "profile"])]
    messages: bool,
    #[arg(global = true, long, conflicts_with = "mcp_config")]
    mcp: Option<String>,
    #[arg(global = true, long, requires = "mcp", allow_hyphen_values = true)]
    arg: Vec<String>,
    /// Echo locally in the terminal. One-shot demo prompts require --mcp.
    #[arg(global = true, long, requires = "mcp")]
    demo: bool,
    #[arg(global = true, long, conflicts_with = "reject")]
    approve: Option<String>,
    #[arg(global = true, long)]
    reject: Option<String>,
    #[arg(global = true, long, requires = "result")]
    reconcile: Option<String>,
    #[arg(global = true, long, requires = "reconcile")]
    result: Option<String>,
}

fn outcome_code(outcome: &Outcome) -> ExitCode {
    if matches!(outcome, Outcome::Completed(_)) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn replay(record: &Record, offset: usize, limit: usize) -> CliResult<ExitCode> {
    for event in record.events.iter().skip(offset).take(limit) {
        println!("{}", serde_json::to_string(event)?);
    }
    if let Some(Event::Ended(outcome)) = record.events.last() {
        return Ok(outcome_code(outcome));
    }
    let (ticket, code) = match &record.phase {
        Phase::Waiting(ticket) => (ticket, CliExitCode::NeedsApproval),
        Phase::Reconcile(ticket) => (ticket, CliExitCode::NeedsReconciliation),
        Phase::Executing(ticket) if !ticket.replay_safe => {
            (ticket, CliExitCode::NeedsReconciliation)
        }
        _ => return Err("command incomplete, use sessions resume to continue".into()),
    };
    eprintln!("{}", serde_json::to_string(ticket)?);
    Ok(ExitCode::from(code as u8))
}

fn saved_command<'a>(session: &'a Session, id: Option<&str>) -> CliResult<&'a Record> {
    match id {
        Some(id) => session.runs.iter().find(|record| record.command == id),
        None => session.runs.last(),
    }
    .ok_or_else(|| "command not found".into())
}

async fn sessions(
    store: Arc<JsonlStore>,
    session: &str,
    command: Sessions,
    id: Option<&str>,
    run: RunOptions,
) -> CliResult<ExitCode> {
    if id.is_some()
        && !matches!(
            command,
            Sessions::Replay { .. } | Sessions::Resume | Sessions::Fork { .. } | Sessions::Metrics
        )
    {
        return Err("--id applies only to sessions replay, resume, fork and metrics".into());
    }
    if !matches!(command, Sessions::Resume)
        && (run.approve.is_some() || run.reject.is_some() || run.reconcile.is_some())
    {
        return Err("use sessions resume to apply a decision".into());
    }
    if let Sessions::Tree { query } = command {
        println!(
            "{}",
            serde_json::to_string(&store.branches(query.as_deref().unwrap_or_default())?)?
        );
        return Ok(ExitCode::SUCCESS);
    }
    if let Sessions::Clone { to, summary } = command {
        store.clone_session(session, &to, summary.as_deref())?;
        println!("{}", serde_json::json!({"session":to,"parent":session}));
        return Ok(ExitCode::SUCCESS);
    }
    if let Sessions::Fork { to, summary } = command {
        store.fork_with_summary(
            session,
            id.ok_or("fork requires --id")?,
            &to,
            summary.as_deref(),
        )?;
        println!("{}", serde_json::json!({"session":to,"through":id}));
        return Ok(ExitCode::SUCCESS);
    }
    if matches!(command, Sessions::Metrics) {
        let page = store.command(session, id)?;
        let record = page.runs.first().ok_or("command not found")?;
        println!(
            "{}",
            serde_json::json!({"usage":record.token_usage(),"attempts":record.model_reports(),"tokens":record.token_report(),"pending":record.queued_inputs().iter().filter(|i|!i.withdrawn && i.delivered_at.is_none()).count(),"waiting":record.wait_condition()})
        );
        return Ok(ExitCode::SUCCESS);
    }
    if matches!(command, Sessions::List) {
        println!("{}", serde_json::to_string(&store.session_keys()?)?);
        return Ok(ExitCode::SUCCESS);
    }
    if matches!(command, Sessions::Verify) {
        let saved = store.load(session)?;
        if saved.revision == 0 {
            return Err("session not found".into());
        }
        let state = saved.recovery_state()?;
        let events = saved
            .runs
            .iter()
            .map(|record| record.events.len())
            .sum::<usize>();
        let status = saved
            .runs
            .last()
            .map(|record| match record.events.last() {
                Some(Event::Ended(Outcome::Completed(_))) => "completed",
                Some(Event::Ended(Outcome::Failed(_))) => "failed",
                Some(Event::Ended(Outcome::Cancelled)) => "cancelled",
                _ => record.phase.as_str(),
            })
            .unwrap_or("empty");
        println!(
            "{}",
            serde_json::json!({
                "session": omega::redact_identifier(session),
                "revision": saved.revision,
                "runs": saved.runs.len(),
                "events": events,
                "status": status,
                "recovery": state.as_str(),
                "valid": true
            })
        );
        return Ok(ExitCode::SUCCESS);
    }
    if let Sessions::Replay { offset, limit } = command {
        let page = store.command(session, id)?;
        if page.revision == 0 {
            return Err("session not found".into());
        }
        let record = page.runs.first().ok_or("command not found")?;
        return replay(
            record,
            offset.unwrap_or_default(),
            limit.map_or(usize::MAX, NonZeroUsize::get),
        );
    }
    if let Sessions::Inspect { offset, limit } = command {
        let paged = offset.is_some() || limit.is_some();
        let page = if paged {
            store.page(
                session,
                offset.unwrap_or_default(),
                limit.map_or(usize::MAX, NonZeroUsize::get),
            )?
        } else {
            store.load(session)?.into_page(0, usize::MAX)?
        };
        if page.revision == 0 {
            return Err("session not found".into());
        }
        let runs = page
            .runs
            .iter()
            .map(|record| {
                let status = match record.events.last() {
                    Some(Event::Ended(Outcome::Completed(_))) => "completed",
                    Some(Event::Ended(Outcome::Failed(_))) => "failed",
                    Some(Event::Ended(Outcome::Cancelled)) => "cancelled",
                    _ => record.phase.as_str(),
                };
                serde_json::json!({
                    "command": record.command,
                    "status": status,
                    "events": record.events.len()
                })
            })
            .collect::<Vec<_>>();
        let mut result = serde_json::json!({
            "session": session,
            "revision": page.revision,
            "runs": runs
        });
        if paged {
            result["offset"] = page.offset.into();
            result["total"] = page.total.into();
            result["hasMore"] = page.has_more.into();
        }
        println!("{result}");
        return Ok(ExitCode::SUCCESS);
    }
    let saved = store.load(session)?;
    if saved.revision == 0 {
        return Err("session not found".into());
    }
    saved.recovery_state()?;
    match command {
        Sessions::Metrics
        | Sessions::Tree { .. }
        | Sessions::Clone { .. }
        | Sessions::Fork { .. }
        | Sessions::List
        | Sessions::Inspect { .. }
        | Sessions::Replay { .. }
        | Sessions::Verify => {
            unreachable!()
        }
        Sessions::Export => println!("{}", serde_json::to_string(&saved)?),
        Sessions::Resume => {
            let record = saved_command(&saved, id)?;
            let Some(Event::Started(prompt)) = record.events.first() else {
                return Err(Error::Storage.into());
            };
            let mut run = run;
            run.resuming = true;
            return execute(store, session, prompt, &record.command, run, Some(record)).await;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> CliResult<ExitCode> {
    // Scope session globals to the original CLI. In particular, --demo has
    // different requirements there and a prompt after --id may be "acp".
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    let help = first.as_deref().is_some_and(|arg| arg == "help");
    let topic = if help { args.next() } else { first };
    let name = topic.as_deref().and_then(|arg| arg.to_str());
    if name.is_some_and(Mode::has_subcommand) {
        return Mode::parse().run();
    }

    if help || matches!(name, Some("-h" | "--help")) {
        Mode::augment_subcommands(Options::command()).get_matches();
        return Ok(ExitCode::SUCCESS);
    }
    // Only retry when a command, prompt or flag is outside the terminal grammar.
    match omega_tui::Options::try_parse() {
        Ok(options) => Mode::Tui(Box::new(options)).run(),
        Err(err) if err.kind() == ErrorKind::UnknownArgument => run_cli(Options::parse()),
        Err(err) => err.exit(),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn run_cli(mut options: Options) -> CliResult<ExitCode> {
    // Preserve a literal one-shot prompt named "config".
    if matches!(options.command, Some(Command::Config { action: None }))
        && options.id.is_some()
        && options.prompt.is_none()
    {
        options.command = None;
        options.prompt = Some("config".into());
    }
    if matches!(
        &options.command,
        None | Some(
            Command::Models
                | Command::Sessions {
                    action: None | Some(Sessions::Resume)
                }
        )
    ) {
        let run = &mut options.run;
        run.config.apply(
            &mut run.host,
            &mut run.workspace,
            run.messages,
            run.mcp.is_some(),
        )?;
        if !run.image.is_empty() && run.workspace.root().is_none() {
            return Err("--image requires an enabled workspace, pass --workspace-root DIR".into());
        }
        if run.compact && run.host.context_window.is_none() && run.host.profile.is_none() {
            return Err("--compact requires a context window or model profile".into());
        }
    }
    match options.command {
        Some(Command::Config { action }) => {
            if options.id.is_some() || options.prompt.is_some() || options.list_skills {
                return Err("config does not accept --id, a prompt or --list-skills".into());
            }
            config::run(&options.run.config, action.unwrap_or_default())?;
            return Ok(ExitCode::SUCCESS);
        }
        Some(Command::Models) => {
            let run = &options.run;
            println!("{}", run.config.model_list(&run.host, run.messages)?);
            return Ok(ExitCode::SUCCESS);
        }
        Some(Command::Sessions {
            action: Some(action),
        }) => {
            if options.prompt.is_some() || options.list_skills {
                return Err("session commands do not accept a prompt or --list-skills".into());
            }
            let session_dir = options
                .session_dir
                .map_or_else(omega_jsonl::default_session_dir, Ok)?;
            let store = Arc::new(
                if matches!(
                    action,
                    Sessions::Resume | Sessions::Fork { .. } | Sessions::Clone { .. }
                ) {
                    JsonlStore::open_existing(session_dir)?
                } else {
                    JsonlStore::open_read_only(session_dir)?
                },
            );
            if let Some(path) = &options.trace_file {
                omega_protocol::init_trace_file(path)?;
            }
            return sessions(
                store,
                &options.session,
                action,
                options.id.as_deref(),
                options.run,
            )
            .await;
        }
        // Preserve literal prompts named "sessions" from the original CLI.
        Some(Command::Sessions { action: None })
            if options.id.is_some() && options.prompt.is_none() =>
        {
            options.prompt = Some("sessions".to_owned());
        }
        Some(Command::Sessions { action: None }) => {
            return Err("choose a command with sessions --help".into());
        }
        None => {}
    }
    if options.list_skills && options.run.host.trust_project {
        let root = options.run.workspace.root().ok_or("missing project root")?;
        let info = omega_host::Project::discover(
            root,
            options.run.host.project_dir.as_deref().unwrap_or(root),
        )?;
        println!("{}", info.sources());
        return Ok(ExitCode::SUCCESS);
    }
    if options.list_skills {
        let catalog = SkillCatalog::discover(&options.run.host.skills_dir)?;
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
    let prompt = options.prompt.ok_or("missing prompt")?;
    let id = options.id.ok_or("missing command id")?;
    let store = Arc::new(JsonlStore::open(
        options
            .session_dir
            .map_or_else(omega_jsonl::default_session_dir, Ok)?,
    )?);
    if let Some(path) = &options.trace_file {
        omega_protocol::init_trace_file(path)?;
    }
    let saved = store.load(&options.session)?;
    saved.recovery_state()?;
    let record = saved.runs.iter().find(|record| record.command == id);
    execute(store, &options.session, &prompt, &id, options.run, record).await
}

async fn execute(
    store: Arc<JsonlStore>,
    session: &str,
    prompt: &str,
    id: &str,
    options: RunOptions,
    saved: Option<&Record>,
) -> CliResult<ExitCode> {
    let mut blocks = vec![InputBlock::Text(prompt.into())];
    if !options.image.is_empty() {
        if options.resuming || !options.host.vision()? || options.demo || options.image.len() > 8 {
            return Err(
                "image requires a new vision-capable command with up to eight attachments".into(),
            );
        }
        for path in &options.image {
            blocks.push(omega_host::image_file(
                options.workspace.root().ok_or("missing workspace")?,
                path,
            )?);
        }
    }
    if let Some(record) = saved {
        if !options.resuming
            && (!record.input_blocks().is_empty() || !options.image.is_empty())
            && record.input_blocks() != blocks
        {
            return Err(Error::CommandConflict.into());
        }
        if !matches!(record.events.first(), Some(Event::Started(input)) if input == prompt) {
            return Err(Error::CommandConflict.into());
        }
        if matches!(record.events.last(), Some(Event::Ended(_))) {
            return replay(record, 0, usize::MAX);
        }
    }
    let mut builder = if options.demo {
        let call = Call {
            id: "order-1".into(),
            name: "remote__order".into(),
            args: serde_json::json!({}),
        };
        let mut script = vec![];
        if saved.is_none_or(|run| run.events.len() == 1) {
            script.push(vec![Frame::Call(call), Frame::Done]);
        }
        script.push(vec![Frame::Text("demo complete".into()), Frame::Done]);
        Runtime::builder(ScriptedModel::new(script))
    } else {
        Runtime::builder(options.host.model(
            options.config.endpoint(),
            options.config.model(),
            options.messages,
        )?)
    };
    builder = options.host.configure(
        builder,
        options.workspace.root(),
        options.workspace.writes_enabled(),
    )?;
    let legacy = options.mcp.is_some();
    if let Some(program) = options.mcp {
        let args = options.arg.iter().map(String::as_str).collect::<Vec<_>>();
        let mut mcp = Mcp::connect("remote", &program, &args).await?;
        if let Some(seconds) = options.host.tool_timeout {
            mcp = mcp.call_timeout(Duration::from_secs(seconds));
        }
        builder = mcp.register(builder);
    }
    let version = serde_json::to_string(&(
        options.demo,
        options.messages,
        options.config.model(),
        options.config.endpoint(),
    ))?;
    let runtime = options
        .host
        .connect(builder, legacy)
        .await?
        .store(store)
        .version(options.host.version(version))
        .approval("local", 600)
        .build()?;
    let run = if options.resuming {
        runtime.resume(session, id)?
    } else {
        runtime.start_content(session, blocks, id)?
    };
    if options.compact {
        run.compact()?;
    }
    if let Some(text) = options.steer {
        run.steer(text)?;
    }
    if let Some(text) = options.follow_up {
        run.follow_up(text)?;
    }
    if let Some(key) = options.wait_for {
        run.pause_until(WaitCondition::Signal(key))?;
    }
    if let Some(key) = options.signal {
        run.signal(&key)?;
    }
    if let Some(wait) = run.wait_condition()? {
        eprintln!("{}", serde_json::json!({"waiting":wait}));
        return Ok(ExitCode::from(22));
    }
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
                return Ok(outcome_code(&result));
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
