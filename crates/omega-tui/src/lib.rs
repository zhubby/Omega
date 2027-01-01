//! Interactive terminal with a line-mode fallback for pipes.
mod brand;
mod editor;
mod input;
mod screen;
use clap::{Parser, ValueEnum};
use input::Input;
use omega::*;
use omega_extensions::ExtensionUi;
use omega_host::{ConfigOptions, HostOptions, WorkspaceOptions};
use omega_jsonl::JsonlStore;
use screen::{Role, Screen};
use std::{
    io::{self, IsTerminal, Write},
    path::PathBuf,
    sync::Arc,
};
use tokio::sync::mpsc;
use uuid::Uuid;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
#[derive(Clone, Copy, ValueEnum)]
enum Mode {
    Auto,
    Full,
    Line,
}
#[derive(Parser)]
#[command(name = "omega", version)]
pub struct Options {
    /// Directory for JSONL session files. Overrides OMEGA_SESSION_DIR.
    #[arg(long, global = true, value_name = "DIR")]
    session_dir: Option<PathBuf>,
    #[arg(long, default_value = "terminal")]
    session: String,
    #[command(flatten)]
    config: ConfigOptions,
    #[command(flatten)]
    workspace: WorkspaceOptions,
    #[arg(long, value_enum, default_value = "auto")]
    tui_mode: Mode,
    /// Echo prompts locally. No provider requests.
    #[arg(long)]
    demo: bool,
    #[command(flatten)]
    host: HostOptions,
}
struct Echo;
impl Model for Echo {
    fn supports_images(&self) -> bool {
        true
    }
    fn stream_content(
        &self,
        request: ModelRequest,
        _: ContentHistory,
        cancel: CancellationToken,
        _: ModelObserver,
    ) -> ModelStream {
        self.stream(request, cancel)
    }
    fn stream(&self, r: ModelRequest, _: CancellationToken) -> ModelStream {
        let input = r
            .history
            .iter()
            .rev()
            .find_map(|e| {
                if let Event::Started(s) = e {
                    Some(s.as_str())
                } else {
                    None
                }
            })
            .unwrap_or_default();
        Box::pin(futures::stream::iter([
            Ok(Frame::Text(format!("Echo {input}"))),
            Ok(Frame::Done),
        ]))
    }
}
fn safe(text: &str) -> String {
    text.chars()
        .filter(|c| {
            (!c.is_control() || matches!(c, '\n' | '\t'))
                && !matches!(c, '\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
        .collect()
}
const HELP: &str = "/status  /history  /resume [id]  /fork NAME [id]  /quit
/tree [query]  /switch NAME  /clone NAME [summary]  /model [alias]
/image PATH [prompt]  /paste-image  /clear-image  /text LITERAL
/ext [namespace.command input]  /project  /queue  /edit ID TEXT
/allow  /reject  /reconcile JSON  /steer TEXT  /follow TEXT
/compact  /pause KEY  /signal KEY  /withdraw ID  /cancel
F1 or Ctrl+G shortcuts · Ctrl+J newline · Ctrl+O tools · Ctrl+L latest
Ctrl+V clipboard PNG · Alt+Enter steer · Tab path · @file include · PgUp/PgDn scroll";
fn split(line: &str) -> (&str, &str) {
    line.split_once(' ')
        .map_or((line, ""), |(cmd, args)| (cmd, args.trim()))
}

struct Terminal {
    opts: Options,
    store: Arc<JsonlStore>,
    runtime: Runtime,
    ui: Screen,
    extensions: ExtensionUi,
    input: mpsc::Receiver<Input>,
    interactive: bool,
    image: Option<InputBlock>,
}
async fn build(opts: &Options, host: &HostOptions, store: &Arc<JsonlStore>) -> Result<Runtime> {
    let model = if opts.demo {
        Runtime::builder(Echo)
    } else {
        Runtime::builder(host.model(opts.config.endpoint(), opts.config.model(), false)?)
    };
    let b = host.configure(
        model,
        opts.workspace.root(),
        opts.workspace.writes_enabled(),
    )?;
    Ok(host
        .connect(b, false)
        .await?
        .approval("terminal", 600)
        .store(store.clone())
        .version(
            host.version(
                serde_json::json!([
                    "terminal",
                    opts.demo,
                    opts.config.model(),
                    opts.config.endpoint()
                ])
                .to_string(),
            ),
        )
        .build()?)
}
fn display_status(run: &RunHandle) -> Result<(RunStatus, String)> {
    let state = run.status()?;
    let mut text = match state {
        RunStatus::WaitingApproval => "Approval required".into(),
        RunStatus::WaitingReconcile => "Verify the result".into(),
        RunStatus::WaitingChildren => "Waiting for subtasks".into(),
        _ => state.to_string(),
    };
    let pending = run.pending_inputs()?.len();
    if pending > 0 {
        text.push_str(&format!("  ·  {pending} queued"));
    }
    let usage = run.token_usage()?;
    if usage.input != 0 || usage.output != 0 {
        text.push_str(&format!("  ·  ↑ {}  ↓ {}", usage.input, usage.output));
    }
    if let Some(report) = run.token_report()? {
        text.push_str(&format!(
            "  ·  context {}/{}",
            report.estimated_input, report.window
        ));
    }
    Ok((state, text))
}

fn stats(run: &RunHandle) -> Result<String> {
    let usage = run.token_usage()?;
    let tokens = run.token_report()?.map_or(String::new(), |r| {
        format!(" · context {}/{}", r.estimated_input, r.window)
    });
    Ok(format!(
        "{} · in {} out {}{} · {} queued",
        run.status()?,
        usage.input,
        usage.output,
        tokens,
        run.pending_inputs()?.len()
    ))
}

// Large files can occupy several MiB. Show the actual edit arguments and
// before/after byte counts so a giant unchanged body cannot cover the change.
fn preview(ticket: &Ticket) -> Result<String> {
    if matches!(
        ticket.call.name.as_str(),
        "edit_file" | "replace_text" | "create_file"
    ) && let Some(snapshot) = &ticket.prepared
        && let Some(new) = snapshot["newText"].as_str()
    {
        let old = snapshot["oldText"].as_str().unwrap_or_default();
        return Ok(format!(
            "{} · {} → {} bytes\n{}",
            snapshot["path"],
            old.len(),
            new.len(),
            serde_json::to_string_pretty(&ticket.call.args)?
        ));
    }
    Ok(format!(
        "{}\n{}",
        ticket.call.args,
        serde_json::to_string_pretty(&ticket.prepared)?
    ))
}

fn active_command(
    run: &RunHandle,
    line: &str,
    displayed: &str,
    ui: &mut Screen,
    ext: &ExtensionUi,
) -> Result<()> {
    let (cmd, arg) = split(line);
    match cmd {
        "/allow" | "/reject" => {
            let Phase::Waiting(ticket) = run.phase()? else {
                return Err(Error::Stale.into());
            };
            if displayed != ticket.key {
                return Err(Error::Stale.into());
            }
            if !arg.is_empty() {
                return Err("Unexpected approval argument".into());
            }
            run.resolve(displayed, "terminal", cmd == "/allow")?;
        }
        "/reconcile" => {
            let Phase::Reconcile(ticket) = run.phase()? else {
                return Err(Error::Stale.into());
            };
            if displayed != ticket.key {
                return Err(Error::Stale.into());
            }
            run.reconcile(displayed, "terminal", Ok(serde_json::from_str(arg)?))?;
        }
        "/cancel" => run.try_cancel()?,
        "/steer" => ui.line(format!("queued {}", run.steer(arg)?)),
        "/follow" | "/text" => ui.line(format!("queued {}", run.follow_up(arg)?)),
        "/ext" => {
            let (name, text) = split(arg);
            ui.line(format!(
                "queued {}",
                run.follow_up(ext.expand(name, text)?)?
            ));
        }
        "/withdraw" => run.withdraw_input(arg)?,
        "/edit" => {
            let (id, text) = split(arg);
            run.edit_input(id, text)?;
            ui.line(format!("updated {id}"));
        }
        "/queue" => {
            for q in run.pending_inputs()? {
                ui.line(format!("{} · {:?} · {}", q.id, q.kind, q.text));
            }
        }
        "/compact" => run.compact()?,
        "/pause" => run.pause_until(WaitCondition::Signal(arg.into()))?,
        "/signal" => run.signal(arg)?,
        "/status" => ui.line(format!("{} · {:?}", stats(run)?, run.wait_condition()?)),
        "/help" => ui.line(HELP),
        "" => {}
        _ if !line.starts_with('/') => ui.line(format!("queued {}", run.follow_up(line)?)),
        _ => return Err("Command unavailable during a run. Use /help".into()),
    }
    Ok(())
}

impl Terminal {
    async fn interact(&mut self, run: RunHandle) -> Result<bool> {
        let stream = run.preview_stream();
        let mut notifications = stream.subscribe();
        let mut changes = run.subscribe();
        let mut cursor = 0u64;
        let mut printed = String::new();
        let mut displayed = String::new();
        let mut committed = 0;
        loop {
            if let Ok(events) = stream.read_after(cursor) {
                for e in events {
                    cursor += 1;
                    match e {
                        RuntimeEvent::ModelTextDelta { text } => {
                            self.ui.write(&text, Role::Answer);
                            printed.push_str(&text);
                        }
                        RuntimeEvent::ToolOutputDelta { text, .. } => {
                            self.ui.write(&text, Role::Tool)
                        }
                        _ => {}
                    }
                }
            } else {
                cursor = *notifications.borrow() as u64;
            }
            for event in run.read_after(committed)? {
                committed += 1;
                match event {
                    Event::Ended(outcome) => {
                        match outcome {
                            Outcome::Completed(text) if printed.ends_with(&text) => {
                                self.ui.message(Role::Answer, "")
                            }
                            Outcome::Completed(text) => self.ui.message(Role::Answer, text),
                            other => self.ui.message(Role::Error, format!("{other:?}")),
                        }
                        self.ui.status = Some(display_status(&run)?);
                        return Ok(true);
                    }
                    Event::ToolResult { id, output } if self.ui.fullscreen => {
                        self.ui.message(
                            Role::Result,
                            format!(
                                "tool {id} · {}",
                                if output.is_ok() { "done" } else { "failed" }
                            ),
                        );
                        self.ui.write(
                            &format!("{}\n", serde_json::to_string(&output)?),
                            Role::Tool,
                        );
                    }
                    _ => {}
                }
            }
            let phase = run.phase()?;
            if let Phase::Waiting(ticket) | Phase::Reconcile(ticket) = &phase
                && ticket.key != displayed
            {
                let action = if matches!(phase, Phase::Waiting(_)) {
                    "/allow or /reject"
                } else {
                    "Verify the external effect, then /reconcile JSON"
                };
                let preview = preview(ticket)?;
                self.ui.message(
                    Role::Approval,
                    format!("{}\n{preview}\n{action}", ticket.call.name),
                );
                // An unfinished approval on screen must not carry over to the
                // next ticket if the first one expired while it was typed.
                if self.ui.editor.text.trim_start().starts_with('/') {
                    self.ui.editor.clear();
                }
                self.ui.scroll = 0;
                displayed = ticket.key.clone();
            }
            self.ui.status = Some(display_status(&run)?);
            self.ui.draw()?;
            let waiting = matches!(phase, Phase::Waiting(_) | Phase::Reconcile(_))
                || run.wait_condition()?.is_some();
            tokio::select! {
                result=changes.changed()=>result?,
                result=notifications.changed()=>result?,
                next=self.input.recv(),if self.interactive||waiting=>{
                    let Some(event)=next else{return Ok(false);};
                    if let Some(line)=input::line(event,&mut self.ui,self.opts.workspace.root(),&self.extensions,true){
                        if line.trim()=="/quit"{return Ok(false);}
                        if let Err(e)=active_command(&run,line.trim(),&displayed,&mut self.ui,&self.extensions){
                            self.ui.message(Role::Error, format!("Error · {e}"));
                        }
                    }
                }
            }
        }
    }

    fn refresh_header(&mut self) {
        let profile = self
            .opts
            .host
            .profile
            .as_deref()
            .unwrap_or(if self.opts.demo {
                "demo"
            } else {
                self.opts.config.model()
            });
        self.ui.session.clone_from(&self.opts.session);
        let mut title = profile.to_owned();
        if self.image.is_some() {
            title.push_str(" · image attached");
        }
        for label in &self.extensions.status {
            title.push_str(" · ");
            title.push_str(label);
        }
        self.ui.model = title;
    }
    fn session_ready(&self) -> Result<()> {
        let page = self.store.command(&self.opts.session, None)?;
        if page
            .runs
            .first()
            .is_some_and(|r| !matches!(r.events.last(), Some(Event::Ended(_))))
        {
            return Err("Resume and finish the pending command first".into());
        }
        if self.image.is_some() {
            return Err("Send the staged image or /clear-image first".into());
        }
        Ok(())
    }
    fn submit(&mut self, text: String) -> Result<RunHandle> {
        let id = Uuid::new_v4().to_string();
        let run = if let Some(image) = &self.image {
            if !self.opts.demo && !self.opts.host.vision()? {
                return Err("Select a vision-capable model".into());
            }
            let run = self.runtime.start_content(
                &self.opts.session,
                vec![InputBlock::Text(text), image.clone()],
                &id,
            )?;
            self.image = None;
            run
        } else {
            self.runtime.start(&self.opts.session, &text, &id)?
        };
        Ok(run)
    }
    async fn idle(&mut self, line: &str) -> Result<Option<RunHandle>> {
        let (cmd, arg) = split(line);
        let session = &self.opts.session;
        match cmd {
            "" => {}
            "/help" => self.ui.line(HELP),
            "/history" => {
                for r in self.store.load(session)?.runs {
                    self.ui
                        .line(format!("{} · {} events", r.command, r.events.len()));
                }
            }
            "/status" => {
                if let Some(r) = self.store.command(session, None)?.runs.first() {
                    self.ui.line(format!(
                        "{} · {} events · {:?} · {:?}",
                        r.command,
                        r.events.len(),
                        r.token_usage(),
                        r.token_report()
                    ));
                } else {
                    self.ui.line("idle");
                }
            }
            "/project" => {
                if !self.opts.host.trust_project {
                    return Err("Select --trust-project to load project resources".into());
                }
                let root = self
                    .opts
                    .workspace
                    .root()
                    .ok_or("Select --workspace-root")?;
                let at = self.opts.host.project_dir.as_deref().unwrap_or(root);
                self.ui.line(
                    omega_host::Project::discover(root, at)?
                        .sources()
                        .to_string(),
                );
            }
            "/tree" => {
                for branch in self.store.branches(arg)? {
                    if SessionId::new(&branch.name).is_err() {
                        continue;
                    }
                    let current = if branch.name == *session { "●" } else { " " };
                    self.ui.line(format!(
                        "{current} {} ← {} · {}",
                        branch.name,
                        branch.parent.as_deref().unwrap_or("root"),
                        branch.summary.as_deref().unwrap_or("")
                    ));
                }
            }
            "/switch" => {
                self.session_ready()?;
                SessionId::new(arg)?;
                if !self.store.session_keys()?.iter().any(|s| s == arg) {
                    return Err("Unknown session".into());
                }
                self.opts.session = arg.into();
                self.ui.line(format!("Switched to {arg}"));
            }
            "/clone" | "/fork" => {
                self.session_ready()?;
                let (dest, part) = split(arg);
                if cmd == "/clone" {
                    self.store
                        .clone_session(session, dest, (!part.is_empty()).then_some(part))?;
                } else {
                    let page = self
                        .store
                        .command(session, (!part.is_empty()).then_some(part))?;
                    self.store.fork(
                        session,
                        &page.runs.first().ok_or("Missing source command")?.command,
                        dest,
                    )?;
                }
                self.opts.session = dest.into();
                self.ui.line(format!("Branched to {dest}"));
            }
            "/resume" => {
                let page = self
                    .store
                    .command(session, (!arg.is_empty()).then_some(arg))?;
                let rec = page.runs.first().ok_or("Command not found")?;
                return Ok(Some(self.runtime.resume(session, &rec.command)?));
            }
            "/model" if arg.is_empty() => self.ui.line(serde_json::to_string_pretty(
                &self.opts.config.model_list(&self.opts.host, false)?,
            )?),
            "/model" => {
                self.session_ready()?;
                let mut host = self.opts.host.clone();
                host.select_model(arg)?;
                let replacement = build(&self.opts, &host, &self.store).await?;
                self.opts.host = host;
                self.runtime = replacement;
                self.ui.line(format!("Selected {arg}"));
            }
            "/ext" if arg.is_empty() => {
                for c in &self.extensions.commands {
                    self.ui.line(format!(
                        "{} · {}",
                        c.name,
                        c.shortcut.as_deref().unwrap_or("")
                    ));
                }
            }
            "/ext" => {
                let (name, text) = split(arg);
                return self.submit(self.extensions.expand(name, text)?).map(Some);
            }
            "/clear-image" => {
                self.image = None;
                self.ui.line("Cleared image");
            }
            "/image" | "/paste-image" => {
                if !self.opts.demo && !self.opts.host.vision()? {
                    return Err("Select a vision-capable model".into());
                }
                let (path, text) = split(arg);
                let (image, prompt) = if cmd == "/image" {
                    let root = self
                        .opts
                        .workspace
                        .root()
                        .ok_or("Select --workspace-root")?;
                    (omega_host::image_file(root, path.as_ref())?, text)
                } else {
                    (input::clipboard().await?, arg)
                };
                self.image = Some(image);
                if !prompt.is_empty() {
                    return self.submit(prompt.to_owned()).map(Some);
                }
                self.ui
                    .line("Image attached to next prompt · /clear-image to discard");
            }
            "/text" => return self.submit(arg.into()).map(Some),
            _ if cmd.starts_with('/') => self.ui.line(HELP),
            _ => {
                return self
                    .submit(input::references(line, self.opts.workspace.root())?)
                    .map(Some);
            }
        }
        Ok(None)
    }
    async fn run(&mut self) -> Result<()> {
        if !self.ui.fullscreen {
            self.ui.line(format!(
                "Omega {} · {} · /help",
                env!("CARGO_PKG_VERSION"),
                self.opts.session
            ));
            for label in &self.extensions.status {
                self.ui.line(label);
            }
        }
        loop {
            self.refresh_header();
            self.ui.draw()?;
            if self.interactive && !self.ui.fullscreen {
                print!("\n{} › ", safe(&self.opts.session));
                io::stdout().flush()?;
            }
            let Some(event) = self.input.recv().await else {
                break;
            };
            let Some(line) = input::line(
                event,
                &mut self.ui,
                self.opts.workspace.root(),
                &self.extensions,
                false,
            ) else {
                continue;
            };
            let line = line.trim();
            if line == "/quit" {
                break;
            }
            if self.ui.fullscreen && !line.is_empty() && !line.starts_with('/') {
                self.ui.message(Role::User, line);
            }
            match self.idle(line).await {
                Ok(Some(run)) => {
                    self.refresh_header();
                    if !self.interact(run).await? {
                        break;
                    }
                }
                Ok(None) => {}
                Err(e) => self.ui.message(Role::Error, format!("Error · {e}")),
            }
        }
        Ok(())
    }
}

pub async fn run(mut opts: Options) -> Result<()> {
    opts.config
        .apply(&mut opts.host, &mut opts.workspace, false, false)?;
    let session_dir = opts
        .session_dir
        .clone()
        .map_or_else(omega_jsonl::default_session_dir, Ok)?;
    let store = Arc::new(JsonlStore::open(session_dir)?);
    let extensions = opts
        .host
        .extensions
        .as_ref()
        .map(ExtensionUi::load)
        .transpose()?
        .unwrap_or_default();
    let runtime = build(&opts, &opts.host, &store).await?;
    let interactive = io::stdin().is_terminal();
    let fullscreen = interactive
        && io::stdout().is_terminal()
        && match opts.tui_mode {
            Mode::Auto => std::env::var("TERM").is_ok_and(|v| !v.is_empty() && v != "dumb"),
            Mode::Full => true,
            Mode::Line => false,
        };
    let mut ui = Screen::new(fullscreen)?;
    if fullscreen && let Some(root) = opts.workspace.root() {
        let path = root.canonicalize().unwrap_or_else(|_| root.into());
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let display = home
            .as_ref()
            .and_then(|h| path.strip_prefix(h).ok())
            .map(|rel| PathBuf::from("~").join(rel))
            .unwrap_or(path);
        ui.workspace = Some(display.display().to_string());
        ui.access = match (opts.host.trust_reads, opts.workspace.writes_enabled()) {
            (true, true) => "Ask to write",
            (false, true) => "Ask to read & write",
            (true, false) => "Read only",
            (false, false) => "Read only · ask to read",
        }
        .into();
    }
    Terminal {
        opts,
        store,
        runtime,
        ui,
        extensions,
        input: input::reader(fullscreen),
        interactive,
        image: None,
    }
    .run()
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use omega_extensions::UiCommand;

    #[test]
    fn bracketed_paste_does_not_approve_or_include_files() {
        let mut screen = Screen::new(false).unwrap();
        for (draft, pasted, expected) in [
            ("  ", " /allow", "/text    /allow"),
            ("please ", "check @secret", "/text please check @secret"),
            ("", "读\r\n中文", "读\n中文"),
        ] {
            screen.editor.insert(draft);
            let paste = Input::Terminal(crossterm::event::Event::Paste(pasted.into()));
            assert!(input::line(paste, &mut screen, None, &ExtensionUi::default(), true).is_none());
            assert_eq!(screen.editor.submit(), expected);
        }
    }

    #[tokio::test]
    async fn only_the_displayed_ticket_can_authorize_a_write() {
        let dir = tempfile::tempdir().unwrap();
        let call = Call {
            id: "create".into(),
            name: "create_file".into(),
            args: serde_json::json!({"path":"file.txt","text":"abc"}),
        };
        let model = ScriptedModel::new([
            vec![Frame::Call(call), Frame::Done],
            vec![Frame::Text("declined".into()), Frame::Done],
        ]);
        let runtime = CodingTools::new(RestrictedWorkspace::new(dir.path()).unwrap())
            .allow_write()
            .register(Runtime::builder(model))
            .policy(|_: &Call| true)
            .approval("terminal", 600)
            .build()
            .unwrap();
        let run = runtime.start("s", "write", "command").unwrap();
        let mut updates = run.subscribe();
        let ticket = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Phase::Waiting(t) = run.phase().unwrap() {
                    break t;
                }
                assert!(!matches!(
                    run.events().unwrap().last(),
                    Some(Event::Ended(_))
                ));
                updates.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        assert!(preview(&ticket).unwrap().contains("abc"));
        let mut ui = Screen::new(false).unwrap();
        let ext = ExtensionUi {
            commands: vec![UiCommand {
                name: "audit.demo".into(),
                shortcut: Some("alt+r".into()),
                template: "/allow".into(),
            }],
            ..Default::default()
        };
        assert!(active_command(&run, "/allow", "old-ticket", &mut ui, &ext).is_err());
        active_command(&run, "/ext audit.demo", &ticket.key, &mut ui, &ext).unwrap();
        let pending = run.pending_inputs().unwrap();
        assert_eq!(pending[0].text, "/allow");
        assert!(matches!(run.phase().unwrap(), Phase::Waiting(t) if t.key == ticket.key));
        active_command(
            &run,
            &format!("/withdraw {}", pending[0].id),
            &ticket.key,
            &mut ui,
            &ext,
        )
        .unwrap();
        active_command(&run, "/reject", &ticket.key, &mut ui, &ext).unwrap();
        assert_eq!(
            run.wait().await.unwrap(),
            Outcome::Completed("declined".into())
        );
        assert!(!dir.path().join("file.txt").exists());
    }
}
