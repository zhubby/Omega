//! Shared opt-in coding tools for Omega hosts.
//!
//! File access is limited to a workspace. Named checks execute trusted code
//! with the invoking user's OS permissions. Run untrusted projects in isolation.

mod checks;

use checks::Checks;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use omega::{Builder, CodingTools, RestrictedWorkspace, SearchPattern};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

/// A shared tool catalog. The host retains control of policy and approvals.
pub struct CodingHost {
    cwd: PathBuf,
    files: CodingTools,
    checks: Option<Checks>,
}

impl CodingHost {
    /// Enable workspace listing, search, file reads and line pages.
    pub fn new(cwd: impl AsRef<Path>) -> Result<Self, String> {
        let cwd = cwd.as_ref().canonicalize().map_err(|e| e.to_string())?;
        let workspace = RestrictedWorkspace::new(&cwd)?;
        Ok(Self {
            cwd,
            files: CodingTools::new(workspace)
                .extended()
                .with_search_patterns(Some(Pattern::compile))
                .with_discovery_filter(discovery),
            checks: None,
        })
    }

    /// Enable file creation, replacement and prepared single-file patches.
    pub fn allow_write(mut self) -> Self {
        self.files = self.files.allow_write();
        self
    }

    /// Allow `edit_file` to prepare a patch for files up to 4 MiB.
    /// Still requires `allow_write` to register the tool.
    pub fn allow_large_edits(mut self) -> Self {
        self.files = self.files.allow_large_edits();
        self
    }

    /// Restore the v1.9 literal-only search catalog for pending sessions.
    pub fn legacy_search(mut self) -> Self {
        self.files = self.files.with_search_patterns(None);
        self
    }

    /// Register only the named programs and declared arguments in a host-owned
    /// JSON file outside the workspace. Checks can modify files or use the
    /// network even when the separate file editing tools are disabled.
    pub fn with_checks_file(mut self, path: impl AsRef<Path>) -> Result<Self, String> {
        self.checks = Some(Checks::load(&self.cwd, path.as_ref(), &self.cwd)?);
        Ok(self)
    }

    /// For hosts allowing multiple working directories under a common root,
    /// reject checks and programs inside any writable sibling directory.
    pub fn with_checks_file_for_root(
        mut self,
        path: impl AsRef<Path>,
        workspace_root: impl AsRef<Path>,
    ) -> Result<Self, String> {
        let root = workspace_root
            .as_ref()
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if !self.cwd.starts_with(&root) {
            return Err("check directory must be inside the authorized workspace".into());
        }
        self.checks = Some(Checks::load(&self.cwd, path.as_ref(), &root)?);
        Ok(self)
    }

    pub fn register(self, builder: Builder) -> Builder {
        let builder = self.files.register(builder);
        match self.checks {
            Some(checks) => checks.register(builder),
            None => builder,
        }
    }
}

struct Pattern {
    glob: Option<globset::GlobMatcher>,
    query: String,
    regex: Option<regex::Regex>,
}

impl Pattern {
    fn compile(args: &Value) -> Result<Box<dyn SearchPattern>, String> {
        let glob = args["glob"]
            .as_str()
            .map(|s| {
                globset::GlobBuilder::new(s)
                    .literal_separator(true)
                    .build()
                    .map(|g| g.compile_matcher())
                    .map_err(|e| format!("invalid path glob: {e}"))
            })
            .transpose()?;
        let query = args["query"].as_str().unwrap_or_default().to_owned();
        let regex = if args["regex"] == true {
            Some(
                regex::RegexBuilder::new(&query)
                    .size_limit(1024 * 1024)
                    .dfa_size_limit(1024 * 1024)
                    .build()
                    .map_err(|e| format!("invalid regular expression: {e}"))?,
            )
        } else {
            None
        };
        Ok(Box::new(Self { glob, query, regex }))
    }
}

impl SearchPattern for Pattern {
    fn matches_path(&self, path: &str) -> bool {
        self.glob.as_ref().is_none_or(|g| g.is_match(path))
    }
    fn find(&self, line: &str) -> Option<usize> {
        match &self.regex {
            Some(r) => r.find(line).map(|m| m.start()),
            None => line.find(&self.query),
        }
    }
}

// Per-scan cache. Resolve .gitignore through the same workspace capability
// as every other read. Never consult global git config or walk above cwd.
fn discovery() -> impl FnMut(&RestrictedWorkspace, &Path, bool) -> Result<bool, String> {
    let mut cache = HashMap::<PathBuf, Gitignore>::new();
    let mut budget = 256 * 1024;
    move |workspace, path, directory| {
        for parent in path.ancestors().skip(1) {
            if !cache.contains_key(parent) {
                let file = parent.join(".gitignore");
                let name = file.to_str().ok_or("expected UTF-8 directory")?;
                let rules = workspace
                    .read_optional_limited(name, budget.min(65_536))
                    .map_err(|e| format!("cannot load {name} within the ignore rule limits: {e}"))?
                    .unwrap_or_default();
                budget -= rules.len();
                let mut builder = GitignoreBuilder::new(".");
                for line in std::str::from_utf8(&rules)
                    .map_err(|_| format!("expected UTF-8 in {name}"))?
                    .lines()
                {
                    builder
                        .add_line(None, line)
                        .map_err(|e| format!("{name}: {e}"))?;
                }
                cache.insert(
                    parent.to_owned(),
                    builder.build().map_err(|e| e.to_string())?,
                );
            }
            // Closest matching rule wins. Pruned parents are never visited.
            let relative = path.strip_prefix(parent).map_err(|e| e.to_string())?;
            let matched = cache[parent].matched(relative, directory);
            if !matched.is_none() {
                return Ok(matched.is_whitelist());
            }
        }
        Ok(true)
    }
}

/// File mutation tools share the prepared before/after recovery format.
pub fn is_write_tool(name: &str) -> bool {
    matches!(name, "create_file" | "replace_text" | "edit_file")
}

/// Whether the name can be registered by CodingHost. The actual catalog is
/// determined by `allow_write` and `with_checks_file`.
pub fn is_coding_tool(name: &str) -> bool {
    is_write_tool(name)
        || matches!(
            name,
            "read_file" | "read_lines" | "list_files" | "search_text" | "run_check"
        )
}
