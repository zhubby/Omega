use omega::{
    AuthorizedAction, Builder, Call, CancellationToken, Executor, ToolCapabilities, ToolSpec,
    async_trait,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

const FILE_LIMIT: u64 = 65_536;
const STREAM_LIMIT: usize = 24 * 1024;
const UNCERTAIN: &str = "check outcome uncertain: ";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChecksFile {
    checks: Vec<Check>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    name: String,
    program: PathBuf,
    #[serde(default)]
    args: Vec<String>,
    // Omit the new field from serialized legacy checks to preserve bindings.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    parameters: BTreeMap<String, Parameter>,
    #[serde(default = "default_timeout")]
    timeout_seconds: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Parameter {
    TestName,
    PackageName,
}

impl Parameter {
    fn valid(&self, value: &str) -> bool {
        let mut chars = value.bytes();
        value.len() <= 256
            && chars
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
            && chars.all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(b, b'_' | b'-')
                    || (matches!(self, Self::TestName) && matches!(b, b':' | b'.'))
            })
    }
}

impl Check {
    fn validate_parameters(&self) -> bool {
        self.parameters.len() <= 8
            && self.parameters.keys().all(|key| {
                !key.is_empty()
                    && key.len() <= 32
                    && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    && self.args.contains(&format!("{{{key}}}"))
            })
    }

    fn expand(&self, call: &Call) -> Result<Vec<String>, String> {
        if self.parameters.is_empty() {
            if call.args.get("params").is_some() {
                return Err("fixed check takes no parameters".into());
            }
            return Ok(self.args.clone());
        }
        let params = call.args["params"]
            .as_object()
            .ok_or("missing check parameters")?;
        if params.len() != self.parameters.len() {
            return Err("incorrect check parameters".into());
        }
        let mut values = BTreeMap::new();
        for (key, kind) in &self.parameters {
            let value = params
                .get(key)
                .and_then(Value::as_str)
                .filter(|v| kind.valid(v))
                .ok_or_else(|| format!("invalid check parameter {key}"))?;
            values.insert(format!("{{{key}}}"), value);
        }
        // Each replacement remains exactly one argument, with no shell parsing.
        Ok(self
            .args
            .iter()
            .map(|arg| values.get(arg).copied().unwrap_or(arg).to_owned())
            .collect())
    }

    fn prepared(&self, cwd: &Path, args: &[String]) -> Value {
        json!({
            "name":self.name, "program":self.program, "args":args,
            "cwd":cwd, "timeout_seconds":self.timeout_seconds
        })
    }
}

fn default_timeout() -> u64 {
    60
}

pub(super) struct Checks {
    cwd: PathBuf,
    directory_id: String,
    binding: String,
    commands: BTreeMap<String, (Check, String)>,
}

// Recheck both the selected path and the file it resolves to. Keep the
// original path as argv[0] for toolchains installed through symlinks.
fn identity(path: &Path, directory: bool) -> Result<String, String> {
    let canonical = path.canonicalize().map_err(|e| e.to_string())?;
    let metadata = canonical.metadata().map_err(|e| e.to_string())?;
    if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
        return Err("invalid workspace directory or check program".into());
    }
    let mut hash = Sha256::new();
    hash.update(canonical.as_os_str().as_encoded_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        hash.update(metadata.dev().to_le_bytes());
        hash.update(metadata.ino().to_le_bytes());
        if !directory {
            if metadata.mode() & 0o111 == 0 {
                return Err("check program must be executable".into());
            }
            hash.update(metadata.mtime().to_le_bytes());
            hash.update(metadata.mtime_nsec().to_le_bytes());
            hash.update(metadata.len().to_le_bytes());
        }
    }
    Ok(hex::encode(hash.finalize()))
}

impl Checks {
    pub(super) fn load(cwd: &Path, path: &Path, root: &Path) -> Result<Self, String> {
        cwd.to_str()
            .ok_or("checks require a UTF-8 workspace path")?;
        let source = std::path::absolute(path).map_err(|e| e.to_string())?;
        let path = source.canonicalize().map_err(|e| e.to_string())?;
        if source.starts_with(root) || path.starts_with(root) || !path.is_file() {
            return Err("checks file must be a regular host file outside the workspace".into());
        }
        let mut bytes = Vec::new();
        File::open(path)
            .map_err(|e| e.to_string())?
            .take(FILE_LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 > FILE_LIMIT {
            return Err("checks file exceeds 64 KiB".into());
        }
        let file: ChecksFile = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        if !(1..=32).contains(&file.checks.len()) {
            return Err("expected between 1 and 32 named checks".into());
        }
        let mut commands = BTreeMap::new();
        for check in file.checks {
            if check.name.is_empty()
                || check.name.len() > 64
                || !check
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                || !check.program.is_absolute()
                || check.program.starts_with(root)
                || check
                    .program
                    .canonicalize()
                    .map_err(|e| e.to_string())?
                    .starts_with(root)
                || check.args.iter().any(|s| s.contains('\0'))
                || !check.validate_parameters()
                || !(1..=3600).contains(&check.timeout_seconds)
            {
                return Err(
                    "invalid check name, absolute host program, arguments or timeout".into(),
                );
            }
            let id = identity(&check.program, false)?;
            if commands.insert(check.name.clone(), (check, id)).is_some() {
                return Err("duplicate check name".into());
            }
        }
        let directory_id = identity(cwd, true)?;
        let mut hash = Sha256::new();
        hash.update(directory_id.as_bytes());
        hash.update(serde_json::to_vec(&commands).map_err(|e| e.to_string())?);
        Ok(Self {
            cwd: cwd.into(),
            directory_id,
            binding: format!("coding-check-v1:{}", hex::encode(hash.finalize())),
            commands,
        })
    }

    pub(super) fn register(self, builder: Builder) -> Builder {
        let names = self.commands.keys().collect::<Vec<_>>();
        let mut schema = json!({
            "description":"Run a host-configured verification command in the workspace. Inspect success, exit_code, stdout, stderr and truncated.",
            "type":"object","additionalProperties":false,
            "required":["name"],"properties":{"name":{"type":"string","enum":names}}
        });
        let parameterized: BTreeMap<_, _> = self
            .commands
            .iter()
            .filter(|(_, (check, _))| !check.parameters.is_empty())
            .map(|(name, (check, _))| (name, &check.parameters))
            .collect();
        if !parameterized.is_empty() {
            let properties = parameterized
                .values()
                .flat_map(|params| params.keys())
                .map(|key| {
                    (
                        key.clone(),
                        json!({"type":"string","minLength":1,"maxLength":256}),
                    )
                })
                .collect::<serde_json::Map<_, _>>();
            schema["properties"]["params"] = json!({
                "type":"object","additionalProperties":false,"properties":properties,
                "description":format!("Supply exactly the listed keys for these checks. Omit params for other checks. {}",json!(parameterized))
            });
        }
        let mut spec = ToolSpec::new("run_check", schema)
            .with_capabilities(ToolCapabilities {
                read: true,
                write: true,
                network: true,
                secret: true,
                destructive: true,
            })
            .with_max_concurrency(1);
        spec.binding.clone_from(&self.binding);
        builder.tool(spec, self)
    }

    fn command(&self, call: &Call) -> Result<&Check, String> {
        let name = call.args["name"].as_str().ok_or("missing check name")?;
        let (check, program_id) = self.commands.get(name).ok_or("unknown check")?;
        if identity(&self.cwd, true)? != self.directory_id
            || &identity(&check.program, false)? != program_id
        {
            return Err("check directory or executable changed".into());
        }
        Ok(check)
    }
}

#[async_trait]
impl Executor for Checks {
    fn prepare(&self, call: &Call) -> Result<Option<Value>, String> {
        let check = self.command(call)?;
        Ok(Some(check.prepared(&self.cwd, &check.expand(call)?)))
    }

    fn uncertain(&self, error: &str) -> bool {
        error.starts_with(UNCERTAIN)
    }

    async fn execute(
        &self,
        action: AuthorizedAction,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        let check = self.command(action.call())?;
        let args = check.expand(action.call())?;
        if action.prepared() != Some(&check.prepared(&self.cwd, &args)) {
            return Err("check does not match approval".into());
        }
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let mut cmd = Command::new(&check.program);
        cmd.args(&args)
            .current_dir(&self.cwd)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        {
            let path = std::env::join_paths(
                check
                    .program
                    .parent()
                    .into_iter()
                    .chain([Path::new("/usr/bin"), Path::new("/bin")]),
            )
            .map_err(|_| "invalid program directory")?;
            cmd.env("PATH", path).process_group(0);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("could not launch check: {e}"))?;
        #[cfg(unix)]
        let mut group = ProcessGroup(child.id());
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| format!("{UNCERTAIN}missing stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| format!("{UNCERTAIN}missing stderr"))?;
        let work = async {
            let wait = async {
                let status = child.wait().await?;
                // A child that inherited a pipe could outlive its leader.
                #[cfg(unix)]
                group.stop();
                Ok::<_, std::io::Error>(status)
            };
            tokio::try_join!(
                wait,
                capture(stdout, &action, "stdout"),
                capture(stderr, &action, "stderr")
            )
            .map_err(|e| format!("{UNCERTAIN}{e}"))
        };
        let (status, (stdout, a), (stderr, b)) = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(format!("{UNCERTAIN}cancelled")),
            _ = tokio::time::sleep(Duration::from_secs(check.timeout_seconds)) => return Err(format!("{UNCERTAIN}timeout")),
            result = work => result?,
        };
        let code = status
            .code()
            .ok_or_else(|| format!("{UNCERTAIN}process interrupted"))?;
        Ok(
            json!({"success":status.success(),"exit_code":code,"stdout":stdout,"stderr":stderr,"truncated":a||b}),
        )
    }
}

// Tokio kill_on_drop covers the leader. Guard the whole group even when an
// outer Runtime timeout drops execute() before its own deadline runs.
#[cfg(unix)]
struct ProcessGroup(Option<u32>);
#[cfg(unix)]
impl ProcessGroup {
    fn stop(&mut self) {
        use nix::{
            sys::signal::{Signal, killpg},
            unistd::Pid,
        };
        if let Some(pid) = self
            .0
            .take()
            .and_then(|id| i32::try_from(id).ok())
            .filter(|id| *id > 0)
        {
            let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
        }
    }
}
#[cfg(unix)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn capture(
    mut pipe: impl AsyncRead + Unpin,
    action: &AuthorizedAction,
    label: &str,
) -> std::io::Result<(String, bool)> {
    let mut bytes = Vec::new();
    let mut buf = [0; 4096];
    let mut truncated = false;
    loop {
        let count = pipe.read(&mut buf).await?;
        if count == 0 {
            break;
        }
        let keep = count.min(STREAM_LIMIT - bytes.len());
        if keep > 0 {
            bytes.extend_from_slice(&buf[..keep]);
            action.progress(format!(
                "{label}: {}",
                String::from_utf8_lossy(&buf[..keep])
            ));
        }
        // Drain the pipe past the output cap so a verbose child cannot stall.
        truncated |= keep < count;
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut bounded = String::new();
    let mut remaining = STREAM_LIMIT;
    for ch in text.chars() {
        let cost = match ch {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
            '\0'..='\u{1f}' => 6,
            _ => ch.len_utf8(),
        };
        if cost > remaining {
            truncated = true;
            break;
        }
        remaining -= cost;
        bounded.push(ch);
    }
    Ok((bounded, truncated))
}
