//! Offline management of the same user settings that the CLI and TUI load at startup.
use crate::CliResult;
use clap::Subcommand;
use omega_host::ConfigOptions;
use std::{env, fs, io::Write, path::Path, process::Command};
use tempfile::NamedTempFile;
use toml_edit::{DocumentMut, Item, Table, Value};

const TEMPLATE: &str = include_str!("../../../examples/config.toml");

// Clap propagates the parent run flags before building the subcommand.
pub fn help(command: clap::Command) -> clap::Command {
    command.mut_args(|arg| {
        if arg.is_global_set() && arg.get_id() != "config" {
            arg.hide(true)
        } else {
            arg
        }
    })
}

#[derive(Default, Subcommand)]
pub enum Action {
    /// Print the selected configuration path, even if the file is missing.
    Path,
    /// Create a private configuration from the example, without overwriting an existing file.
    Init,
    /// Print the saved TOML, including comments (default).
    #[default]
    #[command(visible_alias = "list")]
    Show,
    /// Print one saved value, for example model.name.
    Get { key: String },
    /// Save a setting, for example permissions.read ask.
    Set {
        key: String,
        #[arg(allow_negative_numbers = true)]
        value: String,
    },
    /// Remove a saved setting and use its default again.
    Unset { key: String },
    /// Edit a temporary copy with $VISUAL or $EDITOR and save valid changes.
    Edit,
    /// Check the TOML and settings offline, without opening external manifests.
    #[command(visible_alias = "check")]
    Validate,
}

pub fn run(options: &ConfigOptions, action: Action) -> CliResult<()> {
    let path = options.file_path()?.ok_or(
        "config requires a file. Omit --no-config and set HOME, XDG_CONFIG_HOME or --config PATH",
    )?;
    let path = std::path::absolute(path)?;
    if matches!(action, Action::Path) {
        println!("{}", path.display());
        return Ok(());
    }
    execute(&path, action).map_err(|e| format!("{}: {e}", path.display()).into())
}

fn execute(path: &Path, action: Action) -> CliResult<()> {
    let original = ConfigOptions::read_file(path)?;
    let saved = || {
        original
            .as_deref()
            .ok_or("no configuration file. Run 'omega config init' first")
    };
    let updated = match action {
        Action::Path => unreachable!(),
        Action::Show => {
            print!("{}", saved()?);
            return Ok(());
        }
        Action::Validate => {
            ConfigOptions::validate_file(path, saved()?)?;
            println!("Valid configuration: {}", path.display());
            return Ok(());
        }
        Action::Get { key } => {
            let text = saved()?;
            ConfigOptions::validate_file(path, text)?;
            let doc = document(text)?;
            let (section, field) = split_key(&key)?;
            let mut value = doc
                .get(section)
                .and_then(|s| s.get(field))
                .and_then(Item::as_value)
                .cloned()
                .ok_or_else(|| format!("{key} is not set"))?;
            value.decor_mut().clear();
            if let Some(text) = value.as_str() {
                println!("{text}");
            } else {
                println!("{value}");
            }
            return Ok(());
        }
        Action::Init if original.is_some() => return Err("configuration already exists".into()),
        Action::Init => TEMPLATE.to_owned(),
        Action::Set { key, value } => {
            change(original.as_deref().unwrap_or(""), &key, Some(&value))?
        }
        Action::Unset { key } => change(saved()?, &key, None)?,
        Action::Edit => edit(original.as_deref().unwrap_or(TEMPLATE))?,
    };
    ConfigOptions::validate_file(path, &updated)?;
    if original.as_deref() != Some(updated.as_str()) {
        save(path, original.as_deref(), &updated)?;
    }
    println!("{}", path.display());
    Ok(())
}

fn document(text: &str) -> CliResult<DocumentMut> {
    text.parse::<DocumentMut>().map_err(|e| {
        format!(
            "invalid TOML: {}. Use 'omega config edit' to repair it",
            e.message()
        )
        .into()
    })
}

fn split_key(key: &str) -> CliResult<(&str, &str)> {
    key.split_once('.')
        .filter(|(s, f)| !s.is_empty() && !f.is_empty() && !f.contains('.'))
        .ok_or_else(|| "expected SECTION.KEY, for example model.name".into())
}

fn typed_value(key: &str, input: &str) -> CliResult<Value> {
    Ok(match key {
        "workspace.enabled" | "model.vision" => Value::from(
            input
                .parse::<bool>()
                .map_err(|_| format!("{key} expects true or false"))?,
        ),
        "model.max_tokens" | "model.context_window" | "model.max_retries" => Value::from(
            input
                .parse::<i64>()
                .map_err(|_| format!("{key} expects an integer"))?,
        ),
        "model.temperature" => Value::from(
            input
                .parse::<f64>()
                .map_err(|_| "model.temperature expects a number")?,
        ),
        _ => Value::from(input),
    })
}

fn change(text: &str, key: &str, value: Option<&str>) -> CliResult<String> {
    let (section, field) = split_key(key)?;
    let mut doc = document(text)?;
    let table = doc
        .entry(section)
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| format!("expected a table for {section}"))?;
    if let Some(input) = value {
        let mut replacement = typed_value(key, input)?;
        if let Some(old) = table.get_mut(field).and_then(Item::as_value_mut) {
            // The suffix includes any explanation written after the setting.
            *replacement.decor_mut() = old.decor().clone();
            *old = replacement;
        } else {
            table.insert(field, Item::Value(replacement));
        }
    } else if table.remove(field).is_none() {
        return Err(format!("{key} is not set").into());
    }
    Ok(doc.to_string())
}

fn edit(text: &str) -> CliResult<String> {
    let editor = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(|var| env::var(var).ok())
        .find(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "vi".into());
    let args = shlex::split(&editor).ok_or("invalid editor command")?;
    let (program, flags) = args.split_first().ok_or("missing editor command")?;
    // Editors may save by replacing the file. Reopen by name after they exit.
    let mut temp = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.permissions(fs::Permissions::from_mode(0o700));
    }
    let dir = temp.tempdir()?;
    let draft = dir.path().join("config.toml");
    fs::write(&draft, text)?;
    let status = Command::new(program)
        .args(flags)
        .arg(&draft)
        .status()
        .map_err(|e| format!("could not start editor: {e}"))?;
    if !status.success() {
        return Err(format!("editor exited with {status}, configuration unchanged").into());
    }
    if draft.is_symlink() {
        return Err("the edited draft must be a regular file".into());
    }
    ConfigOptions::read_file(&draft)?.ok_or_else(|| "editor removed the draft".into())
}

fn save(path: &Path, previous: Option<&str>, updated: &str) -> CliResult<()> {
    let dir = path.parent().ok_or("expected a configuration file path")?;
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(dir)?;
    let mut next = NamedTempFile::new_in(dir)?;
    next.write_all(updated.as_bytes())?;
    next.as_file().sync_all()?;
    // Lock the directory across the comparison and rename. A file lock on the
    // old inode wouldn't protect the new file after an atomic replacement.
    #[cfg(unix)]
    let directory = fs::File::open(dir)?;
    #[cfg(unix)]
    directory.lock()?;
    if path.is_symlink() {
        return Err("refusing to replace a symlink. Use --config with its target path".into());
    }
    if let Some(original) = previous {
        if ConfigOptions::read_file(path)?.as_deref() != Some(original) {
            return Err("configuration changed during editing. Retry with the latest file".into());
        }
        next.persist(path)?;
    } else {
        next.persist_noclobber(path)?;
    }
    Ok(())
}
