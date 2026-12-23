use std::{
    collections::HashMap,
    ffi::OsStr,
    fs, io,
    io::{Seek, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex, OnceLock},
    thread,
};

type Result<T> = io::Result<T>;

static EXPLICIT_REPO: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();

pub fn use_explicit_repo(worktree: PathBuf, git_dir: PathBuf) -> Result<()> {
    EXPLICIT_REPO
        .set((worktree, git_dir))
        .map_err(|_| io::Error::other("A Git directory was already selected"))
}

pub fn command(path: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(path).args([
        "--no-pager",
        "--no-optional-locks",
        "-c",
        "core.fsmonitor=false",
    ]);
    clear_repo_environment(&mut command);
    if let Some((worktree, git_dir)) = EXPLICIT_REPO.get()
        && worktree == path
    {
        command
            .arg("--git-dir")
            .arg(git_dir)
            .arg("--work-tree")
            .arg(worktree);
    }
    command
}

pub fn shell_context(command: &mut Command, path: &Path) {
    clear_repo_environment(command);
    if let Some((worktree, git_dir)) = EXPLICIT_REPO.get()
        && worktree == path
    {
        command
            .env("GIT_DIR", git_dir)
            .env("GIT_WORK_TREE", worktree);
    }
}

fn clear_repo_environment(command: &mut Command) {
    // Select the repo and index from the working directory, even if yaan was
    // started from a Git hook with another repository's context exported.
    for variable in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_QUARANTINE_PATH",
        "GIT_LITERAL_PATHSPECS",
        "GIT_GLOB_PATHSPECS",
        "GIT_NOGLOB_PATHSPECS",
        "GIT_ICASE_PATHSPECS",
    ] {
        command.env_remove(variable);
    }
}

pub fn literal_command(path: &Path) -> Command {
    let mut command = command(path);
    command.arg("--literal-pathspecs");
    command
}

pub fn literal_text<const N: usize>(path: &Path, args: [&str; N]) -> Result<String> {
    let output = checked(literal_command(path).args(args).output()?)?;
    Ok(String::from_utf8_lossy(&output)
        .trim_end_matches('\n')
        .to_owned())
}

pub fn checked(output: Output) -> Result<Vec<u8>> {
    crate::diagnostics::record(format_args!("subprocess: {}", output.status));
    if output.status.success() {
        return Ok(output.stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let message = [stdout.trim(), stderr.trim()]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Err(io::Error::other(if message.is_empty() {
        format!("Git exited with {}", output.status)
    } else {
        message
    }))
}

pub fn check() -> Result<()> {
    checked(
        Command::new("git")
            .arg("--version")
            .output()
            .map_err(|error| io::Error::new(error.kind(), format!("cannot run git: {error}")))?,
    )?;
    Ok(())
}

pub fn worktree(path: &Path) -> Result<Option<PathBuf>> {
    let mut command = command(path);
    // Git translates its errors. Use a known locale to distinguish a non-repo
    // from failures such as a worktree Git refuses to open.
    let output = command
        .env("LC_ALL", "C")
        .args(["rev-parse", "--show-toplevel"])
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("not a git repository") || stderr.contains("must be run in a work tree")
        {
            return Ok(None);
        }
    }
    let root = checked(output)?;
    let root = root.strip_suffix(b"\n").unwrap_or(&root);
    Ok(Some(path_from_bytes(root)?))
}

fn path_from_bytes(bytes: &[u8]) -> Result<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(PathBuf::from(OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        let path = std::str::from_utf8(bytes).map_err(io::Error::other)?;
        Ok(PathBuf::from(path))
    }
}

pub fn git_path(root: &Path, name: &str) -> Result<PathBuf> {
    let path = output(
        root,
        ["rev-parse", "--path-format=absolute", "--git-path", name],
    )?;
    path_from_bytes(path.strip_suffix(b"\n").unwrap_or(&path))
}

pub fn config_paths(root: &Path) -> Result<(PathBuf, PathBuf)> {
    // One `rev-parse` answers both, a line each.
    let paths = output(
        root,
        [
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--absolute-git-dir",
        ],
    )?;
    let mut lines = paths
        .strip_suffix(b"\n")
        .unwrap_or(&paths)
        .split(|byte| *byte == b'\n');
    let mut next = || {
        path_from_bytes(
            lines
                .next()
                .ok_or_else(|| io::Error::other("rev-parse printed too few paths"))?,
        )
    };
    let common = next()?;
    let git_dir = next()?;
    if let Ok(mut dirs) = git_dirs().lock() {
        dirs.insert(root.to_owned(), git_dir.clone());
    }
    let worktree = if common == git_dir {
        root.to_owned()
    } else {
        let output = output(root, ["worktree", "list", "--porcelain", "-z"])?;
        let main = output
            .split(|byte| *byte == 0)
            .next()
            .and_then(|record| record.strip_prefix(b"worktree "))
            .ok_or_else(|| io::Error::other("Cannot locate the repository's main worktree"))?;
        path_from_bytes(main)?
    };
    Ok((worktree, common))
}

pub fn label(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() {
            result.extend(ch.escape_default());
        } else {
            result.push(ch);
        }
    }
    result
}

pub fn output<I, S>(path: &Path, args: I) -> Result<Vec<u8>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    checked(
        command(path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(args)
            .output()?,
    )
}

/// Remote-tracking branches `git fetch --prune` would delete: gone on the
/// remote, but still here since nothing pruned them. A dry run, so nothing
/// is fetched or deleted; `Ctrl+F` uses it to mark them instead.
pub fn stale_remote_branches(path: &Path) -> Result<Vec<String>> {
    let output = command(path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["fetch", "--all", "--dry-run", "--prune"])
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(stderr.trim().to_owned()));
    }
    Ok(String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter(|line| line.contains("[deleted]"))
        .filter_map(|line| line.rsplit_once("-> "))
        .map(|(_, name)| name.trim().to_owned())
        .collect())
}

pub fn text<I, S>(path: &Path, args: I) -> Result<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Ok(String::from_utf8_lossy(&output(path, args)?)
        .trim_end_matches('\n')
        .to_owned())
}

pub fn browser_url(path: &Path) -> Result<String> {
    let remote = text(path, ["remote", "get-url", "origin"]).or_else(|_| {
        let names = text(path, ["remote"])?;
        let name = names
            .lines()
            .next()
            .ok_or_else(|| io::Error::other("No Git remotes configured"))?;
        text(path, ["remote", "get-url", name])
    })?;
    let safe = remote_web_url(&remote)
        .ok_or_else(|| io::Error::other("Remote is not a browser-compatible Git URL"))?;
    Ok(safe)
}

pub(crate) fn remote_web_url(remote: &str) -> Option<String> {
    let (scheme, address) = if let Some((scheme, address)) = remote.split_once("://") {
        match scheme {
            "http" | "https" => (scheme, address.to_owned()),
            "ssh" | "git" => ("https", address.to_owned()),
            _ => return None,
        }
    } else {
        let (host, path) = remote.split_once(':')?;
        if host.contains('/') || host.len() < 2 {
            return None;
        }
        ("https", format!("{host}/{}", path.trim_start_matches('/')))
    };
    let (host, path) = address.split_once('/')?;
    let host = host.rsplit('@').next()?;
    let path = path.split(['?', '#']).next()?.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if host.is_empty()
        || path.is_empty()
        || host
            .chars()
            .chain(path.chars())
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return None;
    }
    Some(format!("{scheme}://{host}/{path}"))
}

pub fn preview(path: &Path) -> Result<String> {
    let mut preview = format!("{}\n", label(&path.to_string_lossy()));
    if let Ok(url) = browser_url(path) {
        preview.push_str(&format!("{url}\n"));
    }
    let status = text(path, ["status", "-sb", "--no-ahead-behind"])?;
    preview.push_str(&format!("\nStatus\n{status}\n"));
    if let Some(note) = operation_note(path) {
        preview.push_str(&format!("\n{note}\n"));
    }
    for (heading, revision) in [
        ("Unpushed commits", "@{u}..HEAD"),
        ("Recent commits", "HEAD"),
    ] {
        if let Ok(log) = text(
            path,
            [
                "log",
                "-5",
                "--graph",
                "--no-color",
                "--no-show-signature",
                "--format=%h %s",
                revision,
                "--",
            ],
        ) && !log.is_empty()
        {
            preview.push_str(&format!("\n{heading}\n{log}\n"));
        }
    }
    for (heading, side) in [
        ("Staged changes", "--cached"),
        ("Unstaged changes", "--no-renames"),
    ] {
        let stat = text(
            path,
            [
                "diff",
                side,
                "--stat=70",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
            ],
        )?;
        if !stat.is_empty() {
            preview.push_str(&format!("\n{heading}\n{stat}\n"));
        }
    }
    Ok(preview)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum DiffSide {
    Unstaged,
    Staged,
}

#[derive(Clone)]
pub struct Change {
    pub path: PathBuf,
    original: Option<PathBuf>,
    pub index: char,
    pub working: char,
}

impl Change {
    /// A file Git lists no change for, such as a conflict resolved to
    /// exactly the current branch.
    pub fn unchanged(path: PathBuf) -> Self {
        Self {
            path,
            original: None,
            index: '.',
            working: '.',
        }
    }

    pub fn previous_path(&self) -> Option<&Path> {
        self.original.as_deref()
    }

    pub fn untracked(&self) -> bool {
        self.index == '?'
    }

    /// Show what staging (`stage`) or unstaging the whole file leaves,
    /// before Git has done it. Renames and conflicts keep their state
    /// until Git reports it.
    pub fn assume_staged(&mut self, stage: bool) {
        if self.original.is_some() || self.conflicted() {
            return;
        }
        if stage {
            self.index = match (self.index, self.working) {
                ('?', _) => 'A',
                (_, 'D') => 'D',
                ('.', working) => working,
                (index, _) => index,
            };
            self.working = '.';
        } else {
            (self.index, self.working) = match (self.index, self.working) {
                ('A', _) => ('?', '?'),
                (index, '.') => ('.', index),
                (_, working) => ('.', working),
            };
        }
    }

    pub fn conflicted(&self) -> bool {
        matches!(
            (self.index, self.working),
            ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D')
        )
    }

    /// What kind of merge conflict this is, in words, or `None` if the
    /// file is not conflicted.
    pub fn conflict_kind(&self) -> Option<&'static str> {
        Some(match (self.index, self.working) {
            ('U', 'U') => "both changed",
            ('A', 'A') => "both added",
            ('D', 'D') => "both deleted",
            ('U', 'D') => "deleted by them",
            ('D', 'U') => "deleted by us",
            ('A', 'U') => "added by us",
            ('U', 'A') => "added by them",
            _ => return None,
        })
    }

    pub fn has_staged(&self) -> bool {
        !self.conflicted() && !matches!(self.index, '.' | '?')
    }

    pub fn name(&self) -> String {
        let path = label(&self.path.to_string_lossy());
        match &self.original {
            Some(original) => format!("{} → {path}", label(&original.to_string_lossy())),
            None => path,
        }
    }
}

pub struct Status {
    pub branch: String,
    pub has_head: bool,
    pub ahead: usize,
    pub behind: usize,
    pub changes: Vec<Change>,
    /// The combined insertions/deletions of every tracked change (staged and
    /// unstaged) against `HEAD`, for the files panel's summary. `None` when
    /// there is no `HEAD` yet, or nothing changed.
    pub shortstat: Option<ShortStat>,
}

/// A parsed `git diff --shortstat` line, e.g.
/// ` 3 files changed, 10 insertions(+), 2 deletions(-)`.
pub struct ShortStat {
    pub files: usize,
    pub insertions: usize,
    pub deletions: usize,
}

impl ShortStat {
    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let mut stat = Self {
            files: 0,
            insertions: 0,
            deletions: 0,
        };
        for part in text.split(", ") {
            let part = part.trim();
            if let Some(count) = part
                .strip_suffix(" file changed")
                .or_else(|| part.strip_suffix(" files changed"))
            {
                stat.files = count.trim().parse().ok()?;
            } else if let Some(count) = part
                .strip_suffix(" insertion(+)")
                .or_else(|| part.strip_suffix(" insertions(+)"))
            {
                stat.insertions = count.trim().parse().ok()?;
            } else if let Some(count) = part
                .strip_suffix(" deletion(-)")
                .or_else(|| part.strip_suffix(" deletions(-)"))
            {
                stat.deletions = count.trim().parse().ok()?;
            }
        }
        Some(stat)
    }
}

impl Status {
    fn parse(bytes: &[u8]) -> Result<Self> {
        let mut status = Self {
            branch: String::new(),
            has_head: false,
            ahead: 0,
            behind: 0,
            changes: Vec::new(),
            shortstat: None,
        };
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid Git status output");
        let mut records = bytes.split(|byte| *byte == 0);
        while let Some(record) = records.next() {
            if let Some(branch) = record.strip_prefix(b"# branch.head ") {
                status.branch = label(&String::from_utf8_lossy(branch));
            } else if let Some(oid) = record.strip_prefix(b"# branch.oid ") {
                status.has_head = oid != b"(initial)";
            } else if let Some(counts) = record.strip_prefix(b"# branch.ab ") {
                let counts = std::str::from_utf8(counts).map_err(|_| invalid())?;
                let (ahead, behind) = counts.split_once(" -").ok_or_else(invalid)?;
                status.ahead = ahead
                    .trim_start_matches('+')
                    .parse()
                    .map_err(|_| invalid())?;
                status.behind = behind.parse().map_err(|_| invalid())?;
            } else if let Some(path) = record.strip_prefix(b"? ") {
                status.changes.push(Change {
                    path: path_from_bytes(path)?,
                    original: None,
                    index: '?',
                    working: '?',
                });
            } else if let [kind @ (b'1' | b'2' | b'u'), b' ', index, working, b' ', ..] = record {
                let field_count = match kind {
                    b'1' => 9,
                    b'2' => 10,
                    _ => 11,
                };
                let path = record
                    .splitn(field_count, |byte| *byte == b' ')
                    .nth(field_count - 1)
                    .ok_or_else(invalid)?;
                let original = if *kind == b'2' {
                    Some(path_from_bytes(records.next().ok_or_else(invalid)?)?)
                } else {
                    None
                };
                status.changes.push(Change {
                    path: path_from_bytes(path)?,
                    original,
                    index: char::from(*index),
                    working: char::from(*working),
                });
            }
        }
        Ok(status)
    }
}

pub fn status(path: &Path, individual_untracked: bool) -> Result<Status> {
    let untracked = if individual_untracked {
        "--untracked-files=all"
    } else {
        "--untracked-files=normal"
    };
    let output = command(path)
        .args([
            "status",
            "--porcelain=v2",
            "--branch",
            "--ahead-behind",
            "-z",
            untracked,
        ])
        .output()?;
    let mut status = Status::parse(&checked(output)?)?;
    if status.has_head {
        status.shortstat = literal_text(path, ["diff", "--shortstat", "HEAD"])
            .ok()
            .and_then(|text| ShortStat::parse(&text));
    }
    Ok(status)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Rebase,
    ApplyMail,
    CherryPick,
    Revert,
    Merge,
    Bisect,
}

impl Operation {
    pub fn label(self) -> &'static str {
        match self {
            Self::Rebase => "rebase in progress",
            Self::ApplyMail => "git am in progress",
            Self::CherryPick => "cherry-pick in progress",
            Self::Revert => "revert in progress",
            Self::Merge => "merge in progress",
            Self::Bisect => "bisect in progress",
        }
    }

    pub fn continuation(self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            Self::Rebase => ("rebase", "All conflicts resolved · continue rebase"),
            Self::ApplyMail => ("am", "All conflicts resolved · continue git am"),
            Self::CherryPick => (
                "cherry-pick",
                "All conflicts resolved · continue cherry-pick",
            ),
            Self::Revert => ("revert", "All conflicts resolved · continue revert"),
            Self::Merge => ("merge", "All conflicts resolved · continue merge"),
            Self::Bisect => return None,
        })
    }
}

/// Where yaan remembers the conflicts resolved during the current merge,
/// rebase, cherry-pick, or revert, so the files window can mark them.
fn resolved_file(root: &Path) -> Option<PathBuf> {
    git_dir(root).map(|dir| dir.join("yaan-resolved"))
}

/// The files yaan saw resolved during the current operation.
pub fn resolved_conflicts(root: &Path) -> Vec<PathBuf> {
    resolved_file(root)
        .and_then(|file| fs::read_to_string(file).ok())
        .map(|text| text.lines().map(PathBuf::from).collect())
        .unwrap_or_default()
}

/// The files that conflicted when the merge, cherry-pick, or revert
/// started: Git lists them under `# Conflicts:` in `MERGE_MSG`.
pub fn original_conflicts(root: &Path) -> Vec<PathBuf> {
    let Some(text) = git_dir(root).and_then(|dir| fs::read_to_string(dir.join("MERGE_MSG")).ok())
    else {
        return Vec::new();
    };
    text.lines()
        .skip_while(|line| line.trim() != "# Conflicts:")
        .skip(1)
        .map_while(|line| line.strip_prefix('#'))
        .filter_map(|line| line.strip_prefix('\t'))
        .filter(|path| !path.starts_with('"'))
        .map(PathBuf::from)
        .collect()
}

/// Remember the resolved files (`paths` is the whole list), or forget them
/// all when `paths` is empty.
pub fn set_resolved_conflicts(root: &Path, paths: &[PathBuf]) {
    let Some(file) = resolved_file(root) else {
        return;
    };
    if paths.is_empty() {
        let _ = fs::remove_file(file);
    } else {
        let text: String = paths
            .iter()
            .map(|path| format!("{}\n", path.to_string_lossy()))
            .collect();
        let _ = fs::write(file, text);
    }
}

/// Git directories already looked up, by the path they were asked for;
/// a repository's never moves while yaan runs.
fn git_dirs() -> &'static Mutex<HashMap<PathBuf, PathBuf>> {
    static DIRS: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();
    DIRS.get_or_init(Mutex::default)
}

/// The repository's Git directory (`rev-parse --absolute-git-dir`), read
/// once per path.
pub fn git_dir(path: &Path) -> Option<PathBuf> {
    if let Some(dir) = git_dirs().lock().ok()?.get(path) {
        return Some(dir.clone());
    }
    let git_dir = output(path, ["rev-parse", "--absolute-git-dir"]).ok()?;
    let git_dir = path_from_bytes(git_dir.strip_suffix(b"\n").unwrap_or(&git_dir)).ok()?;
    if let Ok(mut dirs) = git_dirs().lock() {
        dirs.insert(path.to_owned(), git_dir.clone());
    }
    Some(git_dir)
}

/// A rebase's progress, done and total steps, from Git's sequencer state;
/// works for rebases started by yaan or outside it.
pub fn rebase_progress(path: &Path) -> Option<(usize, usize)> {
    let git_dir = git_dir(path)?;
    for (dir, done, total) in [
        ("rebase-merge", "msgnum", "end"),
        ("rebase-apply", "next", "last"),
    ] {
        let read = |name: &str| -> Option<usize> {
            fs::read_to_string(git_dir.join(dir).join(name))
                .ok()?
                .trim()
                .parse()
                .ok()
        };
        if let (Some(done), Some(total)) = (read(done), read(total)) {
            return Some((done, total));
        }
    }
    None
}

/// The steps an interactive rebase still has to run, in order: the action
/// (`pick`, `edit`, ...), the commit, and the rest of the line.
pub fn rebase_todo(path: &Path) -> Vec<(String, String, String)> {
    let Some(git_dir) = git_dir(path) else {
        return Vec::new();
    };
    let Ok(todo) = fs::read_to_string(git_dir.join("rebase-merge/git-rebase-todo")) else {
        return Vec::new();
    };
    todo.lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let action = fields.next()?;
            let action = match action {
                "p" => "pick",
                "r" => "reword",
                "e" => "edit",
                "s" => "squash",
                "f" => "fixup",
                "d" => "drop",
                "x" => "exec",
                "b" => "break",
                "l" => "label",
                "t" => "reset",
                "m" => "merge",
                "u" => "update-ref",
                other => other,
            };
            let rest: Vec<_> = fields.collect();
            let (id, rest) = match (action, rest.as_slice()) {
                ("pick" | "reword" | "edit" | "squash" | "fixup" | "drop", [id, rest @ ..]) => {
                    ((*id).to_owned(), rest.join(" "))
                }
                ("merge", [flag, id, rest @ ..]) if matches!(*flag, "-C" | "-c") => {
                    ((*id).to_owned(), rest.join(" "))
                }
                _ => (String::new(), rest.join(" ")),
            };
            Some((action.to_owned(), id, rest))
        })
        .collect()
}

/// Authors of recent history, most frequent first, as `Name <email>`, for
/// author prompts (LazyGit's author suggestions).
pub fn authors(path: &Path) -> Vec<String> {
    let Ok(log) = text(
        path,
        [
            "log",
            "--all",
            "--max-count=5000",
            "--no-show-signature",
            "--format=%an <%ae>%n%cn <%ce>",
        ],
    ) else {
        return Vec::new();
    };
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for line in log.lines().filter(|line| !line.trim().is_empty()) {
        *counts.entry(line).or_default() += 1;
    }
    let mut authors: Vec<_> = counts.into_iter().collect();
    authors.sort_by(|(left, a), (right, b)| b.cmp(a).then(left.cmp(right)));
    authors
        .into_iter()
        .map(|(author, _)| label(author))
        .collect()
}

/// The repository's remotes, by name.
pub fn remotes(root: &Path) -> Vec<String> {
    text(root, ["remote"])
        .unwrap_or_default()
        .lines()
        .filter(|remote| !remote.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The remote and the branch name on it that a branch reference stands
/// for: a local branch's upstream (`refs/heads/x`), or a remote-tracking
/// branch itself (`refs/remotes/origin/x`). `None` for a local branch
/// without an upstream on a remote.
pub fn remote_branch(root: &Path, reference: &str) -> Result<Option<(String, String)>> {
    if reference.starts_with("refs/heads/") {
        let line = text(
            root,
            [
                "for-each-ref",
                "--format=%(upstream:remotename)%09%(upstream:remoteref)",
                reference,
            ],
        )?;
        let (remote, merge) = line.split_once('\t').unwrap_or_default();
        let branch = merge.strip_prefix("refs/heads/").unwrap_or_default();
        // An upstream in the same repository (remote ".") is local.
        if remote.is_empty() || remote == "." || branch.is_empty() {
            return Ok(None);
        }
        return Ok(Some((remote.to_owned(), branch.to_owned())));
    }
    let Some(rest) = reference.strip_prefix("refs/remotes/") else {
        return Ok(None);
    };
    // Remote names may contain `/`: the longest remote that prefixes wins.
    Ok(remotes(root)
        .into_iter()
        .filter_map(|remote| {
            let branch = rest.strip_prefix(&format!("{remote}/"))?.to_owned();
            Some((remote, branch))
        })
        .filter(|(_, branch)| !branch.is_empty() && branch != "HEAD")
        .max_by_key(|(remote, _)| remote.len()))
}

/// Branches yaan never deletes on a remote: `main`, `master`, the
/// configured main branches, and the remote's default branch
/// (`refs/remotes/<remote>/HEAD`).
pub fn protected_remote_branch(
    root: &Path,
    remote: &str,
    branch: &str,
    main_branches: &[String],
) -> bool {
    if ["main", "master"].contains(&branch) || main_branches.iter().any(|main| main == branch) {
        return true;
    }
    text(
        root,
        [
            "symbolic-ref",
            "-q",
            "--short",
            &format!("refs/remotes/{remote}/HEAD"),
        ],
    )
    .is_ok_and(|default| default.strip_prefix(&format!("{remote}/")) == Some(branch))
}

/// Why an operation stopped and what to do next, for the status window.
/// Covers operations started outside yaan: Git's sequencer state says
/// whether a rebase stopped at a conflict, an `edit`, a `break`, or a
/// failed `exec`.
pub fn operation_note(path: &Path) -> Option<String> {
    let operation = operation(path)?;
    let conflicts = text(path, ["diff", "--name-only", "--diff-filter=U"])
        .map(|files| files.lines().count())
        .unwrap_or_default();
    let menu = "the m menu";
    if conflicts > 0 {
        let verb = operation
            .continuation()
            .map_or("continue", |(command, _)| command);
        return Some(format!(
            "{} stopped: {conflicts} conflicted file{}\n  Resolve them (Enter on a file), then continue {verb} from {menu}",
            capitalized(operation.label()),
            if conflicts == 1 { "" } else { "s" }
        ));
    }
    if operation != Operation::Rebase {
        return Some(format!(
            "{}\n  Continue, skip, or abort it from {menu}",
            capitalized(operation.label())
        ));
    }
    let dir = git_dir(path)?;
    if dir.join("rebase-apply").exists() {
        return Some(format!(
            "Rebase stopped (apply backend)\n  Continue, skip, or abort it from {menu}"
        ));
    }
    let state = dir.join("rebase-merge");
    let last = fs::read_to_string(state.join("done"))
        .ok()?
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .unwrap_or_default();
    let mut words = last.split_whitespace();
    let action = words.next().unwrap_or_default();
    let rest = label(&words.collect::<Vec<_>>().join(" "));
    let (why, next) = match action {
        _ if state.join("amend").exists() => (
            format!("Rebase stopped to edit {rest}"),
            "Change files and amend (A on the commit) or add commits, then continue",
        ),
        "break" | "b" => (
            "Rebase stopped at a break".to_owned(),
            "Look around, then continue",
        ),
        "exec" | "x" => (
            format!("Rebase stopped: exec failed: {rest}"),
            "Fix the cause, then continue (the command is not run again)",
        ),
        _ if fs::metadata(state.join("message")).is_ok()
            && fs::metadata(dir.join("REBASE_HEAD")).is_ok() =>
        {
            (
                format!("Rebase stopped after {rest}"),
                "Commit or stage the changes, then continue, or skip this commit",
            )
        }
        _ => (
            "Rebase in progress".to_owned(),
            "Continue, skip, or abort it",
        ),
    };
    Some(format!(
        "{why}\n  {next} from {menu}; s/f/d/e/p and Ctrl+J/K change the pending steps listed atop the commits"
    ))
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

pub fn operation(path: &Path) -> Option<Operation> {
    let git_dir = git_dir(path)?;
    [
        ("rebase-merge", Operation::Rebase),
        ("rebase-apply/applying", Operation::ApplyMail),
        ("rebase-apply", Operation::Rebase),
        ("CHERRY_PICK_HEAD", Operation::CherryPick),
        ("REVERT_HEAD", Operation::Revert),
        ("MERGE_HEAD", Operation::Merge),
        ("BISECT_LOG", Operation::Bisect),
    ]
    .into_iter()
    .find(|(marker, _)| git_dir.join(marker).exists())
    .map(|(_, operation)| operation)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct DiffOptions {
    pub ignore_whitespace: bool,
    pub context: Option<u32>,
    /// Show the whole file around the changes (Alt+F), up to
    /// `FULL_FILE_CONTEXT` lines on each side of a change, so a huge file
    /// stays a bounded read. Binary files stay "Binary files differ".
    pub full_file: bool,
}

/// Context lines around each change in full-file diffs.
pub const FULL_FILE_CONTEXT: u32 = 5000;

impl DiffOptions {
    pub fn apply(self, command: &mut Command) {
        if self.ignore_whitespace {
            command.arg("--ignore-all-space");
        }
        if self.full_file {
            command.arg(format!("--unified={FULL_FILE_CONTEXT}"));
        } else if let Some(context) = self.context {
            command.arg(format!("--unified={context}"));
        }
    }

    pub fn text<I, S>(self, path: &Path, program: &[&str], args: I) -> Result<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = literal_command(path);
        command.args(program);
        self.apply(&mut command);
        let output = checked(command.args(args).output()?)?;
        Ok(String::from_utf8_lossy(&output)
            .trim_end_matches('\n')
            .to_owned())
    }
}

pub fn diff(path: &Path, change: &Change, side: DiffSide, options: DiffOptions) -> Result<String> {
    if side == DiffSide::Staged && !change.has_staged() && !change.conflicted() {
        return Ok(String::new());
    }
    let mut command = literal_command(path);
    command.args(["diff", "--no-ext-diff", "--no-textconv", "--no-color"]);
    options.apply(&mut command);
    let output = if change.untracked() {
        command
            .args(["--no-index", "--", "/dev/null"])
            .arg(&change.path)
            .output()?
    } else {
        if side == DiffSide::Staged {
            command.arg("--cached");
        }
        command.arg("--").arg(&change.path);
        if let Some(original) = &change.original {
            command.arg(original);
        }
        command.output()?
    };
    let bytes =
        if change.untracked() && output.status.code() == Some(1) && !output.stdout.is_empty() {
            output.stdout
        } else {
            checked(output)?
        };
    Ok(diff_text(&bytes))
}

pub fn directory_diff(
    path: &Path,
    directory: &Path,
    side: DiffSide,
    options: DiffOptions,
) -> Result<String> {
    let mut command = literal_command(path);
    command.args(["diff", "--no-ext-diff", "--no-textconv", "--no-color"]);
    options.apply(&mut command);
    if side == DiffSide::Staged {
        command.arg("--cached");
    }
    if !directory.as_os_str().is_empty() {
        command.arg("--").arg(directory);
    }
    Ok(diff_text(&checked(command.output()?)?))
}

fn diff_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(|line| label(&line.replace('\t', "    ")))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn editable_diff(path: &Path, change: &Change, side: DiffSide) -> Result<Vec<u8>> {
    if change.conflicted() || change.original.is_some() {
        return Err(io::Error::other(
            "Stage conflicted or renamed paths as whole files",
        ));
    }
    if side == DiffSide::Staged && !change.has_staged() {
        return Ok(Vec::new());
    }
    let mut command = literal_command(path);
    command.args([
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--no-renames",
        "--no-indent-heuristic",
        "--diff-algorithm=myers",
        "--no-relative",
        "--unified=3",
        "--inter-hunk-context=0",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--output-indicator-new=+",
        "--output-indicator-old=-",
        "--output-indicator-context= ",
    ]);
    if side == DiffSide::Staged {
        command.args(["--cached", "-R"]);
    } else if change.untracked() {
        command
            .args(["--no-index", "--", "/dev/null"])
            .arg(&change.path);
        let output = command.output()?;
        if output.status.code() == Some(1) && !output.stdout.is_empty() {
            return Ok(output.stdout);
        }
        return checked(output);
    }
    checked(command.arg("--").arg(&change.path).output()?)
}

pub fn stage_command(path: &Path, changes: &[&Change], side: DiffSide) -> Result<Command> {
    if changes.is_empty() {
        return Err(io::Error::other("No files selected"));
    }
    let mut command = literal_command(path);
    match side {
        DiffSide::Unstaged => command.arg("add"),
        DiffSide::Staged => command.args(["reset", "--quiet"]),
    };
    let paths = changes.iter().flat_map(|change| {
        let status = match side {
            DiffSide::Unstaged => change.working,
            DiffSide::Staged => change.index,
        };
        let original = change
            .previous_path()
            .filter(|_| matches!(status, 'R' | 'C'));
        std::iter::once(change.path.as_path()).chain(original)
    });
    if changes.len() <= 1 {
        command.arg("--").args(paths);
    } else {
        // A single index update without relying on the OS argument length limit.
        let mut input = tempfile::tempfile()?;
        for path in paths {
            input.write_all(path.as_os_str().as_encoded_bytes())?;
            input.write_all(b"\0")?;
        }
        input.rewind()?;
        command
            .args(["--pathspec-from-file=-", "--pathspec-file-nul"])
            .stdin(Stdio::from(input));
    }
    Ok(command)
}

pub fn commit(path: &Path, subject: &str) -> Result<()> {
    checked(commit_command(path, subject).output()?)?;
    Ok(())
}

pub fn commit_command(path: &Path, subject: &str) -> Command {
    let mut command = command(path);
    command.args(["commit", "-m", subject]);
    command
}

pub struct Summary {
    pub path: PathBuf,
    pub branch: String,
    pub status: String,
    pub updated: String,
    pub subject: String,
    pub dirty: bool,
    /// A merge, rebase, cherry-pick, revert, or `git am` stopped midway.
    pub operation: Option<Operation>,
    /// Files with unresolved conflicts.
    pub conflicts: usize,
    timestamp: u64,
}

impl Summary {
    /// The repository waits for the user: conflicts, or an operation that
    /// stopped midway.
    pub fn needs_attention(&self) -> bool {
        self.conflicts > 0 || self.operation.is_some_and(|op| op != Operation::Bisect)
    }

    /// A short badge for an operation that stopped midway, such as
    /// `MERGING`; the conflict count is already in the status (`!3`).
    pub fn attention_badge(&self) -> Option<&'static str> {
        match self.operation? {
            Operation::Merge => Some("MERGING"),
            Operation::Rebase => Some("REBASING"),
            Operation::CherryPick => Some("PICKING"),
            Operation::Revert => Some("REVERTING"),
            Operation::ApplyMail => Some("AM"),
            Operation::Bisect => None,
        }
    }

    pub fn read(path: &Path) -> Result<Self> {
        let status = status(path, false)?;
        let mut parts = Vec::new();
        let counts = [
            ("↑", status.ahead),
            ("↓", status.behind),
            (
                "+",
                status
                    .changes
                    .iter()
                    .filter(|file| file.has_staged())
                    .count(),
            ),
            (
                "~",
                status
                    .changes
                    .iter()
                    .filter(|file| !file.untracked() && !file.conflicted() && file.working != '.')
                    .count(),
            ),
            (
                "?",
                status
                    .changes
                    .iter()
                    .filter(|file| file.untracked())
                    .count(),
            ),
            (
                "!",
                status
                    .changes
                    .iter()
                    .filter(|file| file.conflicted())
                    .count(),
            ),
        ];
        for (marker, count) in counts {
            if count > 0 {
                parts.push(format!("{marker}{count}"));
            }
        }
        let (timestamp, updated, subject) = if status.has_head {
            let log = checked(
                command(path)
                    .args([
                        "log",
                        "-1",
                        "--no-color",
                        "--no-notes",
                        "--no-decorate",
                        "--no-show-signature",
                        "--format=%ct%x00%cr%x00%s",
                    ])
                    .output()?,
            )?;
            let log = String::from_utf8_lossy(&log);
            let mut fields = log.trim_end_matches('\n').splitn(3, '\0');
            (
                fields
                    .next()
                    .and_then(|seconds| seconds.parse().ok())
                    .unwrap_or_default(),
                label(fields.next().unwrap_or_default()),
                label(fields.next().unwrap_or_default()),
            )
        } else {
            (0, "never".into(), "No commits".into())
        };
        let dirty = !parts.is_empty();
        let conflicts = status
            .changes
            .iter()
            .filter(|file| file.conflicted())
            .count();
        Ok(Self {
            operation: operation(path),
            conflicts,
            path: path.to_owned(),
            branch: status.branch,
            status: if dirty {
                parts.join(" ")
            } else {
                "clean".into()
            },
            updated,
            subject,
            dirty,
            timestamp,
        })
    }
}

fn marker(path: &Path) -> bool {
    path.join(".git")
        .metadata()
        .is_ok_and(|entry| entry.is_dir() || entry.is_file())
}

fn discover(
    path: &Path,
    recursive: Option<usize>,
    max_depth: usize,
    issues: &mut Vec<String>,
) -> Vec<PathBuf> {
    let mut repos = Vec::new();
    // The shallow pass only checks the root and visible immediate children.
    if recursive.is_none() {
        if marker(path) {
            repos.push(path.to_owned());
        }
        repos.extend(children(path, issues).into_iter().filter(|child| {
            !child
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .starts_with('.')
                && marker(child)
        }));
        if !repos.is_empty() {
            return repos;
        }
    }
    let mut pending = vec![(path.to_owned(), recursive.unwrap_or(max_depth))];
    while let Some((directory, depth)) = pending.pop() {
        if depth == 0 {
            continue;
        }
        if marker(&directory) {
            repos.push(directory.clone());
        }
        if depth > 1 {
            pending.extend(
                children(&directory, issues)
                    .into_iter()
                    .map(|child| (child, depth - 1)),
            );
        }
    }
    repos
}

fn children(path: &Path, issues: &mut Vec<String>) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    let mut read = || -> Result<()> {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            if entry.file_name() != ".git" && entry.file_type()?.is_dir() {
                directories.push(entry.path());
            }
        }
        Ok(())
    };
    if let Err(error) = read() {
        issues.push(format!("{}: {error}", path.display()));
    }
    directories
}

#[derive(Clone, Copy)]
pub struct Scan {
    pub recursive: Option<usize>,
    pub max_depth: usize,
    pub jobs: usize,
}

/// Run `operation` on the repositories under `path`, or on `listed` (a
/// repository group) when given; a listed folder that is no repository any
/// more becomes an issue.
fn for_repos<T: Send>(
    path: &Path,
    scan: Scan,
    listed: Option<&[PathBuf]>,
    issues: &mut Vec<String>,
    operation: impl Fn(&Path) -> T + Sync,
) -> Vec<(PathBuf, T)> {
    let mut paths = match listed {
        Some(listed) => listed
            .iter()
            .filter(|repo| {
                let found = marker(repo);
                if !found {
                    issues.push(format!(
                        "{}: not a Git repository (moved or deleted?)",
                        repo.display()
                    ));
                }
                found
            })
            .cloned()
            .collect(),
        None => discover(path, scan.recursive, scan.max_depth, issues),
    };
    paths.sort_unstable();
    paths.dedup();
    parallel(paths, scan.jobs, operation)
}

/// Run `operation` on every path with up to `jobs` threads, keeping the
/// order of `paths`.
fn parallel<T: Send>(
    paths: Vec<PathBuf>,
    jobs: usize,
    operation: impl Fn(&Path) -> T + Sync,
) -> Vec<(PathBuf, T)> {
    // Workers take the next repository as they finish one, so a slow
    // repository does not hold up a fixed share of the others.
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = jobs.max(1).min(paths.len().max(1));
    let mut results = thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let (operation, next, paths) = (&operation, &next, &paths);
                scope.spawn(move || {
                    let mut done = Vec::new();
                    loop {
                        let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(path) = paths.get(index) else {
                            break done;
                        };
                        done.push((index, path.clone(), operation(path)));
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().expect("Git worker panicked"))
            .collect::<Vec<_>>()
    });
    results.sort_unstable_by_key(|(index, _, _)| *index);
    results
        .into_iter()
        .map(|(_, path, result)| (path, result))
        .collect()
}

pub fn scan(path: &Path, scan: Scan) -> (Vec<Summary>, Vec<String>) {
    scan_in(path, scan, None)
}

/// [`scan`], or with `listed` the repositories of a group instead.
pub fn scan_in(path: &Path, scan: Scan, listed: Option<&[PathBuf]>) -> (Vec<Summary>, Vec<String>) {
    let mut issues = Vec::new();
    let results = for_repos(path, scan, listed, &mut issues, Summary::read);
    let mut summaries = Vec::new();
    for (path, result) in results {
        match result {
            Ok(summary) => summaries.push(summary),
            Err(error) => issues.push(format!("{}: {error}", path.display())),
        }
    }
    // Repositories waiting on a merge or conflicts come first, then dirty
    // ones, then the most recently changed.
    summaries.sort_by(|left, right| {
        right
            .needs_attention()
            .cmp(&left.needs_attention())
            .then_with(|| right.dirty.cmp(&left.dirty))
            .then_with(|| right.timestamp.cmp(&left.timestamp))
            .then_with(|| left.path.cmp(&right.path))
    });
    (summaries, issues)
}

/// Folders never searched for repositories, by name, on macOS and Linux:
/// caches, package and plugin stores, toolchains, editor servers, build
/// output, and app data with many files inside.
const NEVER_SEARCHED: &[&str] = &[
    ".Trash",
    ".android",
    ".asdf",
    ".bun",
    ".cache",
    ".cargo",
    ".cocoapods",
    ".colima",
    ".conda",
    ".cursor-server",
    ".deno",
    ".docker",
    ".dotnet",
    ".gem",
    ".ghcup",
    ".gradle",
    ".julia",
    ".m2",
    ".mozilla",
    ".npm",
    ".nuget",
    ".nvm",
    ".opam",
    ".orbstack",
    ".pnpm-store",
    ".pyenv",
    ".rustup",
    ".sdkman",
    ".stack",
    ".steam",
    ".venv",
    ".vscode-server",
    ".wine",
    ".yarn",
    "DerivedData",
    "Pods",
    "__pycache__",
    "node_modules",
    "target",
    "venv",
];

/// Folders directly in the home folder that are never searched: app data
/// on macOS, Snap, Flatpak and Conda installs on Linux, and stores of
/// tools' own clones.
const NEVER_SEARCHED_IN_HOME: &[&str] = &[
    "Library",
    "Applications",
    ".local/share",
    ".var",
    "snap",
    "anaconda3",
    "miniconda3",
    "go/pkg",
];

/// Search `home` for repositories, `max_depth` folders deep, skipping
/// caches and tool stores (`NEVER_SEARCHED`, `NEVER_SEARCHED_IN_HOME`),
/// app bundles, and other filesystems mounted inside it (network shares,
/// sshfs, cloud drives), which are slow to read. Each level of folders is
/// read by up to `jobs` threads; `folders` counts the folders read, for
/// progress. Repositories inside repositories (worktrees, nested clones)
/// are found too.
pub fn find_repositories(
    home: &Path,
    max_depth: usize,
    jobs: usize,
    folders: &std::sync::atomic::AtomicUsize,
) -> Vec<PathBuf> {
    let skipped_paths: Vec<PathBuf> = NEVER_SEARCHED_IN_HOME
        .iter()
        .map(|path| home.join(path))
        .collect();
    let device = device(home);
    let mut repos = Vec::new();
    let mut level = vec![home.to_owned()];
    for depth in 0..=max_depth {
        if level.is_empty() {
            break;
        }
        let deeper = depth < max_depth;
        let read = parallel(std::mem::take(&mut level), jobs, |directory| {
            folders.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut children = Vec::new();
            if deeper && let Ok(entries) = fs::read_dir(directory) {
                for entry in entries.flatten() {
                    // Symbolic links are not followed, so nothing is visited
                    // twice.
                    if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                        continue;
                    }
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    let bundle = [".app", ".photoslibrary", ".musiclibrary", ".xcarchive"]
                        .iter()
                        .any(|suffix| name.ends_with(suffix));
                    if name == ".git" || bundle || NEVER_SEARCHED.contains(&name.as_ref()) {
                        continue;
                    }
                    let path = entry.path();
                    if skipped_paths.contains(&path) {
                        continue;
                    }
                    // Another filesystem mounted here: a network share,
                    // sshfs or a cloud drive, slow to read.
                    let here = entry.metadata().ok().as_ref().and_then(file_device);
                    if device.is_some() && here != device {
                        continue;
                    }
                    children.push(path);
                }
            }
            (marker(directory) && !linked_worktree(directory), children)
        });
        for (directory, (repository, children)) in read {
            if repository {
                repos.push(directory);
            }
            level.extend(children);
        }
    }
    repos.sort_unstable();
    repos
}

/// Whether `path` is a linked worktree (made by `git worktree add`): its
/// `.git` is a file naming a folder in the main repository's `worktrees`.
/// It shares that repository's local configuration, so the profiles view
/// lists the main repository only.
fn linked_worktree(path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path.join(".git")) else {
        return false;
    };
    text.trim()
        .strip_prefix("gitdir:")
        .map(|gitdir| Path::new(gitdir.trim()))
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .is_some_and(|name| name == "worktrees")
}

/// The filesystem a folder is on, where the platform tells.
fn device(path: &Path) -> Option<u64> {
    file_device(&fs::metadata(path).ok()?)
}

#[cfg(unix)]
fn file_device(metadata: &fs::Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(metadata.dev())
}

#[cfg(not(unix))]
fn file_device(_: &fs::Metadata) -> Option<u64> {
    None
}

/// The identity Git uses in each repository, with up to `jobs` at once.
pub fn identities_of(
    paths: Vec<PathBuf>,
    jobs: usize,
) -> (Vec<(PathBuf, crate::identity::Identity)>, Vec<String>) {
    let mut found = Vec::new();
    let mut issues = Vec::new();
    for (repo, result) in parallel(paths, jobs, crate::identity::read) {
        match result {
            Ok(identity) => found.push((repo, identity)),
            Err(error) => issues.push(format!("{}: {error}", repo.display())),
        }
    }
    (found, issues)
}

/// What a workspace batch does in each repository.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Batch {
    /// Fetch and prune.
    Fetch,
    /// Fetch, then fast-forward or push the current branch.
    Sync,
    /// Fetch origin, then fast-forward the main branch from it.
    Main,
}

#[cfg(test)]
fn batch(path: &Path, scan: Scan, mode: Batch, main_branches: &[String]) -> Vec<String> {
    batch_in(path, scan, None, mode, main_branches)
}

/// [`batch`], or with `listed` on the repositories of a group instead.
pub fn batch_in(
    path: &Path,
    scan: Scan,
    listed: Option<&[PathBuf]>,
    mode: Batch,
    main_branches: &[String],
) -> Vec<String> {
    let mut issues = Vec::new();
    let locks = Mutex::new(HashMap::new());
    let results = for_repos(path, scan, listed, &mut issues, |repo| {
        let common = output(
            repo,
            ["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        let common = path_from_bytes(common.strip_suffix(b"\n").unwrap_or(&common))?;
        let lock = {
            let mut locks = locks
                .lock()
                .map_err(|_| io::Error::other("Batch lock is unavailable"))?;
            Arc::clone(
                locks
                    .entry(common)
                    .or_insert_with(|| Arc::new(Mutex::new(()))),
            )
        };
        let _repository = lock
            .lock()
            .map_err(|_| io::Error::other("Another operation on this Git directory failed"))?;
        if mode == Batch::Main {
            return sync_main(repo, main_branches);
        }
        let names = text(repo, ["remote"])?;
        if names.is_empty() {
            return Ok("Skipped (no remote)".into());
        }
        output(repo, ["fetch", "--prune"])?;
        if mode == Batch::Fetch {
            return Ok("Fetched".into());
        }
        let status = status(repo, false)?;
        match (status.ahead, status.behind) {
            (0, 0) => Ok("Fetched (no upstream changes)".into()),
            (0, _) if status.changes.is_empty() => {
                output(repo, ["merge", "--ff-only", "@{upstream}"])?;
                Ok("Fast-forwarded".into())
            }
            (0, _) => Ok("Skipped fast-forward (working tree has changes)".into()),
            (_, 0) => {
                push_upstream(repo, &status.branch)?;
                Ok("Pushed".into())
            }
            (_, _) => Ok("Skipped (branches diverged)".into()),
        }
    });
    issues.extend(
        results
            .into_iter()
            .map(|(repo, result): (_, Result<String>)| {
                let result = result.unwrap_or_else(|error| error.to_string());
                format!(
                    "{}: {result}",
                    repo.strip_prefix(path)
                        .ok()
                        .filter(|relative| !relative.as_os_str().is_empty())
                        .unwrap_or(&repo)
                        .display()
                )
            }),
    );
    issues
}

/// Fast-forward the first of `main_branches` that origin has. Checked out,
/// local changes (untracked files too) are stashed around the merge;
/// otherwise only the branch ref moves.
fn sync_main(repo: &Path, main_branches: &[String]) -> Result<String> {
    if output(repo, ["remote", "get-url", "origin"]).is_err() {
        return Ok("Skipped (no origin)".into());
    }
    output(repo, ["fetch", "--prune", "origin"])?;
    let exists = |reference: &str| output(repo, ["rev-parse", "--verify", "-q", reference]).is_ok();
    let Some(branch) = main_branches
        .iter()
        .find(|name| exists(&format!("refs/remotes/origin/{name}")))
    else {
        return Ok("Skipped (origin has no main branch)".into());
    };
    let local = format!("refs/heads/{branch}");
    let remote = format!("refs/remotes/origin/{branch}");
    if !exists(&local) {
        return Ok(format!("Skipped (no local {branch})"));
    }
    let old = text(repo, ["rev-parse", &local])?;
    if old == text(repo, ["rev-parse", &remote])? {
        return Ok(format!("{branch} up to date"));
    }
    if output(repo, ["merge-base", "--is-ancestor", &local, &remote]).is_err() {
        return Ok(format!("Skipped ({branch} has local commits)"));
    }
    let current = text(repo, ["symbolic-ref", "--short", "-q", "HEAD"]).unwrap_or_default();
    if current != *branch {
        let worktree = text(repo, ["for-each-ref", "--format=%(worktreepath)", &local])?;
        if !worktree.is_empty() {
            return Ok(format!("Skipped ({branch} is checked out in {worktree})"));
        }
        let message = format!("yaan: fast-forward {branch} from origin");
        output(repo, ["update-ref", "-m", &message, &local, &remote, &old])?;
        return Ok(format!("Fast-forwarded {branch}"));
    }
    let dirty = !status(repo, true)?.changes.is_empty();
    if dirty {
        let message = format!("yaan: autostash before syncing {branch}");
        output(
            repo,
            ["stash", "push", "--include-untracked", "-m", &message],
        )?;
    }
    if let Err(error) = output(repo, ["merge", "--ff-only", "--no-edit", &remote]) {
        if dirty {
            let _ = output(repo, ["stash", "pop", "--index"]);
        }
        return Err(error);
    }
    if !dirty {
        return Ok(format!("Fast-forwarded {branch}"));
    }
    match output(repo, ["stash", "pop", "--index"]) {
        Ok(_) => Ok(format!("Fast-forwarded {branch}; local changes restored")),
        Err(_) => Ok(format!(
            "Fast-forwarded {branch}; local changes conflicted, kept in stash@{{0}}"
        )),
    }
}

pub fn push_upstream(path: &Path, branch: &str) -> Result<()> {
    checked(push_upstream_command(path, branch, false)?.output()?)?;
    Ok(())
}

pub fn auto_forward_branches(path: &Path, only: Option<&[String]>) -> Result<Option<Command>> {
    let rows = output(
        path,
        [
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(upstream)%00%(upstream:remotename)%00%(upstream:trackshort)%00%(worktreepath)",
            "refs/heads/",
        ],
    )?;
    let mut refspecs = Vec::new();
    for row in rows.split(|&byte| byte == b'\n') {
        let fields: Vec<_> = row.split(|&byte| byte == 0).collect();
        let [branch, old, upstream, remote, b"<", b""] = fields.as_slice() else {
            continue;
        };
        if *remote == b"." || remote.is_empty() {
            continue;
        }
        let (Ok(branch), Ok(upstream)) =
            (std::str::from_utf8(branch), std::str::from_utf8(upstream))
        else {
            continue;
        };
        if only.is_some_and(|names| {
            !names
                .iter()
                .any(|name| branch.strip_prefix("refs/heads/") == Some(name))
        }) {
            continue;
        }
        let new = text(path, ["rev-parse", "--verify", upstream])?;
        // The tracking ref may have changed since for-each-ref ran.
        let old = std::str::from_utf8(old).map_err(io::Error::other)?;
        if is_ancestor(path, old, &new)? && old != new {
            refspecs.push(format!("{new}:{branch}"));
        }
    }
    if refspecs.is_empty() {
        return Ok(None);
    }
    let source = EXPLICIT_REPO
        .get()
        .filter(|(worktree, _)| worktree == path)
        .map_or_else(|| Path::new("."), |(_, git_dir)| git_dir.as_path());
    let mut command = command(path);
    // Let Git recheck fast-forward and worktree safety when updating the branches.
    command
        .args([
            "fetch",
            "--atomic",
            "--no-force",
            "--no-tags",
            "--no-prune",
            "--no-prune-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--",
        ])
        .arg(source)
        .args(refspecs);
    Ok(Some(command))
}

pub(crate) fn is_ancestor(path: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    let result = command(path)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .output()?;
    match result.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => checked(result).map(|_| false),
    }
}

pub fn split_stacked_branch(path: &Path, name: &str) -> Result<()> {
    if operation(path).is_some() {
        return Err(io::Error::other(
            "Finish the current Git operation before moving commits",
        ));
    }
    let branch = text(path, ["symbolic-ref", "-q", "HEAD"])
        .map_err(|_| io::Error::other("Switch to a local branch before moving commits"))?;
    let tip = crate::rebase::commit_id(path, &branch)?;
    let base = crate::rebase::commit_id(path, "@{upstream}")
        .map_err(|_| io::Error::other("Configure and fetch the branch's upstream first"))?;
    if tip == base || !is_ancestor(path, &base, &tip)? {
        return Err(io::Error::other(
            "The current branch must be ahead of its upstream without diverging",
        ));
    }
    let name = name.trim().replace(' ', "-");
    output(path, ["check-ref-format", &format!("refs/heads/{name}")])?;
    // Both branches initially point at the same commit, so the switch keeps the
    // index and worktree intact. Rewind the old ref only after the new tip is safe.
    output(path, ["switch", "--no-track", "-c", &name, &tip])?;
    let rewind = || -> Result<()> {
        let row = output(path, ["for-each-ref", "--format=%(worktreepath)", &branch])?;
        if row != b"\n" {
            return Err(io::Error::other(
                "The original branch is checked out or missing",
            ));
        }
        output(
            path,
            [
                "update-ref",
                "-m",
                "yaan: move unpushed commits",
                &branch,
                &base,
                &tip,
            ],
        )?;
        Ok(())
    };
    rewind().map_err(|error| {
        io::Error::other(format!(
            "Created and switched to {name}, but could not rewind {branch}: {error}"
        ))
    })
}

pub fn upstream_push_lease(path: &Path, branch: &str) -> Result<Option<(String, Command)>> {
    let (remote, reference) = push_destination(path, branch)?;
    let local_ref = format!("refs/heads/{branch}");
    let tracking_ref = text(path, ["for-each-ref", "--format=%(upstream)", &local_ref])?;
    let Ok(expected) = text(
        path,
        ["rev-parse", "--verify", "--end-of-options", &tracking_ref],
    ) else {
        return Ok(None);
    };
    let source = text(path, ["rev-parse", "--verify", &local_ref])?;
    if is_ancestor(path, &expected, &source)? {
        return Ok(None);
    }
    // Pin both ends before confirmation; a concurrent fetch must not renew this lease.
    let mut command = command(path);
    command.args([
        "push",
        "--no-mirror",
        &format!("--force-with-lease={reference}:{expected}"),
        "--",
        &remote,
        &format!("{source}:{reference}"),
    ]);
    let destination = reference.strip_prefix("refs/heads/").unwrap_or(&reference);
    Ok(Some((format!("{remote}/{destination}"), command)))
}

pub fn push_upstream_command(
    path: &Path,
    branch: &str,
    honor_follow_tags: bool,
) -> Result<Command> {
    let (remote, reference) = push_destination(path, branch)?;
    let refspec = format!("refs/heads/{branch}:{reference}");
    let mut command = command(path);
    command.args(["push", "--no-force", "--no-mirror"]);
    if !honor_follow_tags {
        command.arg("--no-follow-tags");
    }
    command.args(["--", &remote, &refspec]);
    Ok(command)
}

/// For a branch without an upstream, the `remote branch` to suggest when
/// pushing it: `None` when the branch already has an upstream remote.
/// The remote is the branch's pushRemote, then remote.pushDefault, then
/// `origin`, then the first remote.
pub fn suggested_upstream(path: &Path, branch: &str) -> Result<Option<String>> {
    if branch == "(detached)" || branch.is_empty() {
        return Err(io::Error::other("Switch to a branch before pushing"));
    }
    let config = |key: &str| text(path, ["config", "--get", key]).ok();
    if config(&format!("branch.{branch}.remote")).is_some() {
        return Ok(None);
    }
    let remotes: Vec<String> = text(path, ["remote"])?.lines().map(str::to_owned).collect();
    let remote = config(&format!("branch.{branch}.pushRemote"))
        .or_else(|| config("remote.pushDefault"))
        .filter(|remote| remotes.contains(remote))
        .or_else(|| remotes.iter().find(|remote| *remote == "origin").cloned())
        // Several remotes and none preferred: suggest the first; it stays editable.
        .or_else(|| remotes.first().cloned())
        .ok_or_else(|| io::Error::other("No remotes configured; add one first"))?;
    Ok(Some(format!("{remote} {branch}")))
}

fn push_destination(path: &Path, branch: &str) -> Result<(String, String)> {
    if branch == "(detached)" || branch.is_empty() {
        return Err(io::Error::other("Switch to a branch before pushing"));
    }
    let get = |key| text(path, ["config", "--get", &format!("branch.{branch}.{key}")]);
    let remote = get("remote").map_err(|_| io::Error::other("No upstream remote configured"))?;
    let reference = get("merge").map_err(|_| io::Error::other("No upstream branch configured"))?;
    if remote == "." || !reference.starts_with("refs/heads/") {
        return Err(io::Error::other("Upstream is not a remote branch"));
    }
    Ok((remote, reference))
}

/// Style diff text for the right pane: colored changes, dimmed metadata,
/// bold file headers, and a padded rule across `width` between files.
/// Whether diff panes wrap long lines (`W`); off until toggled.
static WRAP_DIFFS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn wrap_diffs() -> bool {
    WRAP_DIFFS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Turn wrapping of long diff lines on or off; returns the new setting.
pub fn toggle_wrap_diffs() -> bool {
    !WRAP_DIFFS.fetch_xor(true, std::sync::atomic::Ordering::Relaxed)
}

/// Split `line` into rows at most `width` columns wide, keeping each
/// span's style.
fn wrap_line(
    line: ratatui::text::Line<'static>,
    width: usize,
) -> Vec<ratatui::text::Line<'static>> {
    use ratatui::text::{Line, Span};
    use unicode_width::UnicodeWidthChar;
    if line.width() <= width {
        return vec![line];
    }
    let mut rows = Vec::new();
    let mut row: Vec<Span<'static>> = Vec::new();
    let mut column = 0;
    for span in line.spans {
        let mut text = String::new();
        for ch in span.content.chars() {
            let ch_width = ch.width().unwrap_or(0);
            if column + ch_width > width && column > 0 {
                if !text.is_empty() {
                    row.push(Span::styled(std::mem::take(&mut text), span.style));
                }
                rows.push(Line::from(std::mem::take(&mut row)).style(line.style));
                column = 0;
            }
            text.push(ch);
            column += ch_width;
        }
        if !text.is_empty() {
            row.push(Span::styled(text, span.style));
        }
    }
    if !row.is_empty() {
        rows.push(Line::from(row).style(line.style));
    }
    rows
}

/// Rendered diff rows, kept until the text, the width, or wrapping changes,
/// so scrolling a large diff does not color and wrap it on every frame.
#[derive(Default)]
pub struct RenderedDiff {
    /// Text version, width, wrapping, and syntax theme.
    key: Option<(u64, u16, bool, usize)>,
    rows: Vec<ratatui::text::Line<'static>>,
    /// Whether each row continues the line above (a wrapped long line).
    continued: Vec<bool>,
}

impl RenderedDiff {
    /// The rows of the text with `version`, rendering them only when the
    /// version, the width, or wrapping differ from the last call.
    pub fn rows<'a, I>(
        &mut self,
        version: u64,
        width: u16,
        text: impl FnOnce() -> I,
    ) -> &[ratatui::text::Line<'static>]
    where
        I: IntoIterator<Item = &'a str>,
    {
        let key = (version, width, wrap_diffs(), crate::syntax::palette_index());
        if self.key != Some(key) {
            let lines = styled_diff_lines(text(), width);
            self.rows.clear();
            self.continued.clear();
            for line in lines {
                let rows = if wrap_diffs() && width > 1 {
                    wrap_line(line, usize::from(width))
                } else {
                    vec![line]
                };
                for (index, row) in rows.into_iter().enumerate() {
                    self.rows.push(row);
                    self.continued.push(index > 0);
                }
            }
            self.key = Some(key);
        }
        &self.rows
    }

    /// The text of rows `from..=to` (as last rendered) for the clipboard:
    /// wrapped rows are joined back into their line, and inside a hunk the
    /// `+`/`-`/space column is dropped so the code pastes as code.
    pub fn copy_text(&self, from: usize, to: usize) -> String {
        let text = |row: &ratatui::text::Line<'_>| {
            row.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        };
        let to = to.min(self.rows.len().saturating_sub(1));
        if self.rows.is_empty() || from > to {
            return String::new();
        }
        // Whether `from` is inside a hunk: the nearest header above decides.
        let mut in_hunk = false;
        for row in self.rows[..from].iter().rev() {
            let line = text(row);
            if line.starts_with("@@") {
                in_hunk = true;
                break;
            }
            if hunk_ends(&line) {
                break;
            }
        }
        let mut lines: Vec<String> = Vec::new();
        for index in from..=to {
            let row = text(&self.rows[index]);
            if self.continued.get(index) == Some(&true) && !lines.is_empty() {
                if let Some(last) = lines.last_mut() {
                    last.push_str(&row);
                }
                continue;
            }
            if row.starts_with("@@") {
                in_hunk = true;
                lines.push(row);
                continue;
            }
            if hunk_ends(&row) {
                in_hunk = false;
            }
            let row = match row.chars().next() {
                Some('+' | '-' | ' ') if in_hunk => row[1..].to_owned(),
                // Git's "\ No newline at end of file" is not code.
                Some('\\') if in_hunk => continue,
                _ => row,
            };
            lines.push(row);
        }
        let lines: Vec<&str> = lines.iter().map(|line| line.trim_end()).collect();
        lines.join("\n")
    }
}

/// A row that ends a hunk: the next file's header or the rule between files.
fn hunk_ends(row: &str) -> bool {
    row.starts_with("diff --git ") || row.starts_with("diff --cc ") || row.starts_with('─')
}

/// The file a `diff --git a/… b/…` or `diff --cc …` header is about.
fn diff_header_path(line: &str) -> Option<&str> {
    if let Some(rest) = line
        .strip_prefix("diff --cc ")
        .or(line.strip_prefix("diff --combined "))
    {
        return Some(rest.trim_matches('"'));
    }
    let rest = line.strip_prefix("diff --git ")?;
    let (_, new) = rest
        .rsplit_once(" b/")
        .or_else(|| rest.rsplit_once(" \"b/"))?;
    Some(new.trim_end_matches('"'))
}

/// Syntax colors for the hunks of one file: the old side (context and
/// removed lines) and the new side (context and added lines) each carry
/// their own state, so a comment opened on one side stays on that side.
struct DiffSyntax {
    language: &'static crate::syntax::Language,
    old: crate::syntax::Highlighter,
    new: crate::syntax::Highlighter,
    /// Change columns before the text: 1, or one per parent in a merge.
    prefix: usize,
}

impl DiffSyntax {
    fn hunk(&mut self, header: &str) {
        self.old = crate::syntax::Highlighter::new(self.language);
        self.new = crate::syntax::Highlighter::new(self.language);
        self.prefix = header
            .bytes()
            .take_while(|b| *b == b'@')
            .count()
            .saturating_sub(1)
            .max(1);
    }

    /// A hunk line as spans, or `None` for a line that is not one.
    fn line(&mut self, text: &str, width: u16) -> Option<ratatui::text::Line<'static>> {
        use ratatui::{
            style::{Color, Style},
            text::{Line, Span},
        };
        let marks = text.get(..self.prefix)?;
        if !marks.bytes().all(|b| matches!(b, b' ' | b'+' | b'-')) {
            return None;
        }
        let body = &text[self.prefix..];
        let (added, removed) = crate::syntax::palette().diff_backgrounds()?;
        let (base, mark_color) = if marks.contains('-') {
            (Style::new().bg(removed), Color::Red)
        } else if marks.contains('+') {
            (Style::new().bg(added), Color::Green)
        } else {
            (Style::new(), Color::DarkGray)
        };
        let mut spans = vec![Span::styled(marks.to_owned(), base.fg(mark_color))];
        if marks.contains('-') {
            spans.extend(self.old.spans(body, base));
        } else {
            if !marks.contains('+') {
                // Context belongs to both sides.
                self.old.tokens(body);
            }
            spans.extend(self.new.spans(body, base));
        }
        let mut line = Line::from(spans);
        let used = line.width();
        if base.bg.is_some() && used < usize::from(width) {
            line.spans
                .push(Span::styled(" ".repeat(usize::from(width) - used), base));
        }
        Some(line)
    }
}

/// The row to scroll to for the next (`forward`) or previous file of a
/// rendered diff: the next `diff --git` header below the top row `current`,
/// or the start of this file or the one before. A header near the end can
/// only scroll as far as the last page (`page` rows), so one already reached
/// that way counts as passed. `None` when there is no file further that way.
pub fn file_header_row(
    rows: &[ratatui::text::Line],
    current: usize,
    page: usize,
    forward: bool,
) -> Option<usize> {
    let max = rows.len().saturating_sub(page);
    let mut headers = rows.iter().enumerate().filter_map(|(index, row)| {
        let text = row.spans.first().map(|span| span.content.as_ref())?;
        ["diff --git ", "diff --cc ", "diff --combined "]
            .iter()
            .any(|prefix| text.starts_with(prefix))
            .then_some(index.min(max))
    });
    if forward {
        headers.find(|&row| row > current)
    } else {
        headers.rfind(|&row| row < current)
    }
}

/// The row to scroll to for the next (`forward`) or previous changed block
/// of a rendered diff: the first `+`/`-` row of a contiguous run below (or
/// above) `current`, such as the one `F` (show the whole file) leaves
/// scattered far apart. A block near the end can only scroll as far as the
/// last page (`page` rows), so one already reached that way counts as
/// passed. `None` when there is no change further that way.
pub fn change_row(
    rows: &[ratatui::text::Line],
    current: usize,
    page: usize,
    forward: bool,
) -> Option<usize> {
    let max = rows.len().saturating_sub(page);
    let mut in_hunk = false;
    let mut was_change = false;
    let mut starts = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let text = row.spans.first().map_or("", |span| span.content.as_ref());
        if hunk_ends(text) {
            in_hunk = false;
            was_change = false;
            continue;
        }
        if text.starts_with("@@") {
            in_hunk = true;
            was_change = false;
            continue;
        }
        let is_change = in_hunk && text.starts_with(['+', '-']);
        if is_change && !was_change {
            starts.push(index.min(max));
        }
        was_change = is_change;
    }
    if forward {
        starts.into_iter().find(|&row| row > current)
    } else {
        starts.into_iter().rev().find(|&row| row < current)
    }
}

/// A `--stat` row (` src/a.rs | 5 ++---`, ` img.png | Bin 0 -> 12 bytes`)
/// with its `+`/`-` bar colored, or its closing `N files changed` line.
/// Commit messages are indented further, so they never match.
fn stat_line(text: &str) -> Option<ratatui::text::Line<'static>> {
    use ratatui::{
        style::{Color, Modifier, Style},
        text::{Line, Span},
    };
    if !text.starts_with(' ') || text.starts_with("  ") {
        return None;
    }
    if text.contains(" changed") && (text.contains(" file changed") || text.contains(" files changed")) {
        return Some(Line::styled(
            text.to_owned(),
            Style::new().add_modifier(Modifier::BOLD),
        ));
    }
    let (path, rest) = text.rsplit_once(" | ")?;
    let count = rest.trim_start();
    let digits = count.bytes().take_while(u8::is_ascii_digit).count();
    let bar = &count[digits..];
    let binary = count.starts_with("Bin");
    if !binary && (digits == 0 || !bar.trim_start().bytes().all(|b| matches!(b, b'+' | b'-'))) {
        return None;
    }
    let mut spans = vec![
        Span::raw(path.to_owned()),
        Span::styled(" | ", Style::new().fg(Color::DarkGray)),
    ];
    if binary {
        spans.push(Span::styled(rest.to_owned(), Style::new().fg(Color::DarkGray)));
    } else {
        let lead = rest.len() - count.len();
        spans.push(Span::raw(rest[..lead + digits].to_owned()));
        let bar_text = bar.trim_start();
        spans.push(Span::raw(bar[..bar.len() - bar_text.len()].to_owned()));
        let plus = bar_text.bytes().take_while(|b| *b == b'+').count();
        spans.push(Span::styled(bar_text[..plus].to_owned(), Style::new().fg(Color::Green)));
        spans.push(Span::styled(bar_text[plus..].to_owned(), Style::new().fg(Color::Red)));
    }
    Some(Line::from(spans))
}

pub fn diff_lines<'a>(
    lines: impl IntoIterator<Item = &'a str>,
    width: u16,
) -> Vec<ratatui::text::Line<'static>> {
    let output = styled_diff_lines(lines, width);
    if wrap_diffs() && width > 1 {
        return output
            .into_iter()
            .flat_map(|line| wrap_line(line, usize::from(width)))
            .collect();
    }
    output
}

/// `diff_lines` before wrapping: one styled line per line of text (plus the
/// rule between files).
fn styled_diff_lines<'a>(
    lines: impl IntoIterator<Item = &'a str>,
    width: u16,
) -> Vec<ratatui::text::Line<'static>> {
    use ratatui::{
        style::{Color, Modifier, Style},
        text::Line,
    };
    let mut output = Vec::new();
    let mut files = 0;
    // The current file's language, once a hunk starts.
    let mut syntax: Option<DiffSyntax> = None;
    let mut in_hunk = false;
    let mut language = None;
    for line in lines {
        let text = label(line);
        if line.starts_with("diff --git ") || line.starts_with("diff --cc ") {
            if files > 0 || !output.is_empty() {
                output.push(Line::default());
                output.push(Line::styled(
                    "─".repeat(usize::from(width)),
                    Style::new().fg(Color::DarkGray),
                ));
                output.push(Line::default());
            }
            files += 1;
            in_hunk = false;
            syntax = None;
            language = diff_header_path(line).and_then(|path| crate::syntax::detect(path, None));
            output.push(Line::styled(
                text,
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ));
            continue;
        }
        // Above the first file: a branch's log graph, or `git show`'s header.
        if files == 0 {
            if let Some(colored) = stat_line(&text) {
                output.push(colored);
                continue;
            }
            if let Some(colored) = crate::log_colors::log_line(&text) {
                output.push(colored);
                continue;
            }
            if let Some(hash) = text.strip_prefix("commit ")
                && hash.split(' ').next().is_some_and(|hash| {
                    hash.len() >= 7 && hash.bytes().all(|b| b.is_ascii_hexdigit())
                })
            {
                output.push(Line::styled(text, Style::new().fg(crate::log_colors::HASH)));
                continue;
            }
        }
        if line.starts_with("@@") {
            in_hunk = files > 0;
            if let Some(language) = language.filter(|_| in_hunk) {
                let syntax = syntax.get_or_insert_with(|| DiffSyntax {
                    language,
                    old: crate::syntax::Highlighter::new(language),
                    new: crate::syntax::Highlighter::new(language),
                    prefix: 1,
                });
                syntax.hunk(line);
            }
            output.push(Line::styled(text, Style::new().fg(Color::Cyan)));
            continue;
        }
        if in_hunk
            && let Some(syntax) = &mut syntax
            && let Some(colored) = syntax.line(&text, width)
        {
            output.push(colored);
            continue;
        }
        let header = !in_hunk
            && (line.starts_with("+++") || line.starts_with("---") || line.starts_with("index "));
        let style = if header {
            Style::new().fg(Color::DarkGray)
        } else {
            match line.as_bytes().first() {
                Some(b'+') => Style::new().fg(Color::Green),
                Some(b'-') => Style::new().fg(Color::Red),
                Some(b'@') => Style::new().fg(Color::Cyan),
                Some(b'\\') if in_hunk => Style::new().fg(Color::DarkGray),
                _ => Style::new(),
            }
        };
        output.push(Line::styled(text, style));
    }
    output
}

/// Mark each case-insensitive occurrence of `query` in a rendered line.
pub fn highlight(line: ratatui::text::Line<'static>, query: &str) -> ratatui::text::Line<'static> {
    use ratatui::{
        style::{Color, Style},
        text::{Line, Span},
    };
    let mark = Style::new().fg(Color::Black).bg(Color::Yellow);
    let mut spans = Vec::new();
    for span in line.spans {
        let text = span.content.to_string();
        let lower = text.to_lowercase();
        // Lowercasing can change byte lengths; only split when it doesn't.
        if lower.len() != text.len() || !lower.contains(query) {
            spans.push(span);
            continue;
        }
        let mut start = 0;
        for (index, _) in lower.match_indices(query) {
            if index > start {
                spans.push(Span::styled(text[start..index].to_owned(), span.style));
            }
            spans.push(Span::styled(
                text[index..index + query.len()].to_owned(),
                mark,
            ));
            start = index + query.len();
        }
        if start < text.len() {
            spans.push(Span::styled(text[start..].to_owned(), span.style));
        }
    }
    Line::from(spans).style(line.style)
}

/// Rows of rendered lines containing `query` (already lowercase).
pub fn matching_rows(lines: &[ratatui::text::Line<'_>], query: &str) -> Vec<usize> {
    lines
        .iter()
        .enumerate()
        .filter(|(_, line)| {
            let text: String = line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect();
            text.to_lowercase().contains(query)
        })
        .map(|(row, _)| row)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copied_diff_rows_drop_the_markers_inside_hunks() {
        let diff = [
            "diff --git a/x.rs b/x.rs",
            "--- a/x.rs",
            "+++ b/x.rs",
            "@@ -1,3 +1,3 @@",
            " fn main() {",
            "-    old();",
            "+    new();",
            "\\ No newline at end of file",
        ];
        let mut rendered = RenderedDiff::default();
        let rows = rendered.rows(1, 80, || diff).len();
        assert_eq!(
            rendered.copy_text(4, rows - 1),
            "fn main() {\n    old();\n    new();"
        );
        // Headers outside a hunk keep their text.
        assert_eq!(rendered.copy_text(1, 2), "--- a/x.rs\n+++ b/x.rs");
    }
    use tempfile::tempdir;

    fn git(path: &Path, args: &[&str]) {
        checked(command(path).args(args).output().unwrap()).unwrap();
    }

    /// The discard menu offers only the choices that differ for the files
    /// selected: an untracked file can only be deleted, and "unstaged only"
    /// needs both staged and unstaged changes.
    #[test]
    fn discard_kind_follows_the_selected_changes() {
        use crate::actions::DiscardKind;
        let status = Status::parse(
            b"? new.txt\0? other.txt\0\
              1 .M N... 100644 100644 100644 0000 0000 edited.txt\0\
              1 M. N... 100644 100644 100644 0000 0000 staged.txt\0\
              1 MM N... 100644 100644 100644 0000 0000 both.txt\0",
        )
        .unwrap();
        let [new, other, edited, staged, both] = &status.changes[..] else {
            panic!("five changes");
        };
        let kind = |changes: &[&Change]| DiscardKind::of(changes);
        assert_eq!(kind(&[new]), DiscardKind::Untracked { several: false });
        assert_eq!(
            kind(&[new, other]),
            DiscardKind::Untracked { several: true }
        );
        assert_eq!(kind(&[edited]), DiscardKind::Single);
        assert_eq!(kind(&[staged]), DiscardKind::Single);
        assert_eq!(kind(&[both]), DiscardKind::Both);
        assert_eq!(kind(&[staged, edited]), DiscardKind::Both);
        assert_eq!(kind(&[staged, new]), DiscardKind::Both);
        assert_eq!(kind(&[edited, new]), DiscardKind::Single);
        assert_eq!(kind(&[]), DiscardKind::Single);
    }

    fn init(path: &Path) {
        fs::create_dir_all(path).unwrap();
        git(path, &["init", "--initial-branch=main"]);
        git(path, &["config", "user.name", "Yaan Test"]);
        git(path, &["config", "user.email", "test@example.invalid"]);
        git(path, &["config", "commit.gpgsign", "false"]);
        git(path, &["config", "core.hooksPath", ".git/hooks"]);
        git(path, &["config", "status.renames", "true"]);
    }

    #[test]
    fn finds_remote_branches_and_protects_main_ones() {
        let repo = tempdir().unwrap();
        let root = &repo.path().join("work");
        let bare = repo.path().join("remote.git");
        init(root);
        git(repo.path(), &["init", "--bare", "remote.git"]);
        git(root, &["commit", "--allow-empty", "-m", "one"]);
        git(root, &["remote", "add", "origin", bare.to_str().unwrap()]);
        git(root, &["push", "-u", "origin", "main"]);
        git(root, &["branch", "feature"]);
        git(root, &["push", "-u", "origin", "feature:shared/feature"]);
        git(root, &["branch", "local-only"]);
        git(root, &["remote", "set-head", "origin", "main"]);
        let pair = |remote: &str, branch: &str| Some((remote.to_owned(), branch.to_owned()));
        // A local branch stands for its upstream, under the upstream's name.
        assert_eq!(
            remote_branch(root, "refs/heads/feature").unwrap(),
            pair("origin", "shared/feature")
        );
        assert_eq!(remote_branch(root, "refs/heads/local-only").unwrap(), None);
        assert_eq!(
            remote_branch(root, "refs/remotes/origin/shared/feature").unwrap(),
            pair("origin", "shared/feature")
        );
        assert_eq!(
            remote_branch(root, "refs/remotes/origin/HEAD").unwrap(),
            None
        );
        let protected = |branch: &str, mains: &[&str]| {
            let mains: Vec<String> = mains.iter().map(|main| (*main).to_owned()).collect();
            protected_remote_branch(root, "origin", branch, &mains)
        };
        assert!(protected("main", &[]));
        assert!(protected("master", &[]));
        assert!(protected("develop", &["develop"]));
        assert!(!protected("shared/feature", &[]));
        // The remote's default branch is protected whatever its name.
        git(root, &["remote", "set-head", "origin", "shared/feature"]);
        assert!(protected("shared/feature", &[]));
    }

    #[test]
    fn finds_branches_deleted_on_the_remote_without_pruning_them() {
        let repo = tempdir().unwrap();
        let root = &repo.path().join("work");
        let bare = repo.path().join("remote.git");
        init(root);
        git(repo.path(), &["init", "--bare", "remote.git"]);
        git(root, &["commit", "--allow-empty", "-m", "one"]);
        git(root, &["remote", "add", "origin", bare.to_str().unwrap()]);
        git(root, &["push", "-u", "origin", "main"]);
        git(root, &["branch", "feature"]);
        git(root, &["push", "-u", "origin", "feature"]);
        assert!(stale_remote_branches(root).unwrap().is_empty());
        // Deleted directly on the remote, as another clone would do it.
        git(&bare, &["branch", "-D", "feature"]);
        assert_eq!(
            stale_remote_branches(root).unwrap(),
            vec!["origin/feature".to_owned()]
        );
        // A plain fetch leaves the stale ref alone: nothing is pruned.
        git(root, &["fetch"]);
        assert!(
            output(
                root,
                ["rev-parse", "--verify", "-q", "refs/remotes/origin/feature"],
            )
            .is_ok(),
            "fetch without --prune should not remove the stale ref"
        );
    }

    #[test]
    fn suggests_an_upstream_only_for_a_branch_without_one() {
        let repo = tempdir().unwrap();
        let root = repo.path();
        init(root);
        assert!(suggested_upstream(root, "feature").is_err(), "no remotes");
        git(
            root,
            &["remote", "add", "fork", "https://example.invalid/fork"],
        );
        assert_eq!(
            suggested_upstream(root, "feature").unwrap().as_deref(),
            Some("fork feature")
        );
        git(
            root,
            &["remote", "add", "origin", "https://example.invalid/o"],
        );
        assert_eq!(
            suggested_upstream(root, "feature").unwrap().as_deref(),
            Some("origin feature")
        );
        git(root, &["config", "remote.pushDefault", "fork"]);
        assert_eq!(
            suggested_upstream(root, "feature").unwrap().as_deref(),
            Some("fork feature")
        );
        git(root, &["config", "branch.feature.remote", "origin"]);
        assert_eq!(suggested_upstream(root, "feature").unwrap(), None);
    }

    #[test]
    fn stages_and_unstages_literal_paths_and_commits_on_an_unborn_branch() {
        let repo = tempdir().unwrap();
        let root = repo.path();
        init(root);
        let unusual = ":(glob)one [two]\nthree";
        fs::write(root.join(unusual), "hello from an untracked file\n").unwrap();
        let untracked = status(root, true).unwrap();
        assert!(!untracked.has_head);
        let [file] = untracked.changes.as_slice() else {
            panic!("expected exactly one untracked file");
        };
        assert_eq!(file.path, Path::new(unusual));
        assert!(file.untracked());
        assert!(
            diff(root, file, DiffSide::Unstaged, DiffOptions::default())
                .unwrap()
                .contains("+hello from an untracked file")
        );
        checked(
            stage_command(root, &[file], DiffSide::Unstaged)
                .unwrap()
                .output()
                .unwrap(),
        )
        .unwrap();

        let staged = status(root, true).unwrap();
        assert!(staged.changes[0].has_staged());
        assert!(
            diff(
                root,
                &staged.changes[0],
                DiffSide::Staged,
                DiffOptions::default()
            )
            .unwrap()
            .contains("+hello from an untracked file")
        );
        checked(
            stage_command(root, &[&staged.changes[0]], DiffSide::Staged)
                .unwrap()
                .output()
                .unwrap(),
        )
        .unwrap();
        assert!(status(root, true).unwrap().changes[0].untracked());
        assert_eq!(
            fs::read_to_string(root.join(unusual)).unwrap(),
            "hello from an untracked file\n"
        );

        checked(
            stage_command(
                root,
                &[&status(root, true).unwrap().changes[0]],
                DiffSide::Unstaged,
            )
            .unwrap()
            .output()
            .unwrap(),
        )
        .unwrap();
        commit(root, "first commit").unwrap();
        let clean = status(root, true).unwrap();
        assert!(clean.has_head);
        assert!(clean.changes.is_empty());
        assert_eq!(
            text(root, ["log", "-1", "--format=%s"]).unwrap(),
            "first commit"
        );
    }

    #[test]
    fn unstaging_a_rename_preserves_the_working_tree_and_other_staged_files() {
        let repo = tempdir().unwrap();
        let root = repo.path();
        init(root);
        fs::write(root.join("old"), "original data\n").unwrap();
        git(root, &["add", "--", "old"]);
        commit(root, "original").unwrap();
        git(root, &["mv", "old", "new"]);
        fs::write(root.join("separate"), "keep staged\n").unwrap();
        git(root, &["add", "--", "separate"]);

        let staged = status(root, true).unwrap();
        let renamed = staged
            .changes
            .iter()
            .find(|file| file.path == Path::new("new"))
            .unwrap();
        assert_eq!(renamed.index, 'R');
        assert_eq!(renamed.original.as_deref(), Some(Path::new("old")));
        assert!(
            diff(root, renamed, DiffSide::Staged, DiffOptions::default())
                .unwrap()
                .contains("rename to new")
        );
        checked(
            stage_command(root, &[renamed], DiffSide::Staged)
                .unwrap()
                .output()
                .unwrap(),
        )
        .unwrap();

        let files = status(root, true).unwrap().changes;
        let staged: Vec<_> = files
            .iter()
            .filter(|file| file.has_staged())
            .map(|file| file.path.as_path())
            .collect();
        assert_eq!(staged, [Path::new("separate")]);
        assert!(!root.join("old").exists());
        assert_eq!(
            fs::read_to_string(root.join("new")).unwrap(),
            "original data\n"
        );
    }

    #[test]
    fn colors_the_stat_summary_but_not_the_message() {
        let text = |line: &ratatui::text::Line| -> String {
            line.spans.iter().map(|span| span.content.as_ref()).collect()
        };
        let row = stat_line(" src/a.rs (new) |  12 ++++++++----").unwrap();
        assert_eq!(text(&row), " src/a.rs (new) |  12 ++++++++----");
        let colored: Vec<_> = row
            .spans
            .iter()
            .filter(|span| span.style.fg.is_some())
            .map(|span| (span.content.as_ref(), span.style.fg))
            .collect();
        assert!(colored.contains(&("++++++++", Some(ratatui::style::Color::Green))));
        assert!(colored.contains(&("----", Some(ratatui::style::Color::Red))));
        assert!(stat_line(" img.png | Bin 0 -> 12 bytes").is_some());
        assert!(stat_line(" src/{a => b}.rs | 0").is_some());
        assert!(stat_line(" 3 files changed, 10 insertions(+), 2 deletions(-)").is_some());
        assert!(stat_line(" 1 file changed, 1 deletion(-)").is_some());
        // Message lines are indented by four spaces.
        assert!(stat_line("    a | 5 ++").is_none());
        assert!(stat_line("    1 file changed").is_none());
        assert!(stat_line(" table | 5 rows").is_none());
        assert!(stat_line("commit abc").is_none());
    }

    #[test]
    fn parses_a_shortstat_line_in_any_combination() {
        let stat = ShortStat::parse(" 3 files changed, 10 insertions(+), 2 deletions(-)").unwrap();
        assert_eq!((stat.files, stat.insertions, stat.deletions), (3, 10, 2));
        let stat = ShortStat::parse(" 1 file changed, 1 insertion(+)").unwrap();
        assert_eq!((stat.files, stat.insertions, stat.deletions), (1, 1, 0));
        let stat = ShortStat::parse(" 1 file changed, 3 deletions(-)").unwrap();
        assert_eq!((stat.files, stat.insertions, stat.deletions), (1, 0, 3));
        assert!(ShortStat::parse("").is_none());
    }

    #[test]
    fn change_row_jumps_between_blocks_skipping_headers() {
        let text = "diff --git a/file b/file\n\
             index 111..222 100644\n\
             --- a/file\n\
             +++ b/file\n\
             @@ -1,7 +1,8 @@\n\
             \u{20}unchanged1\n\
             -old line\n\
             +new line\n\
             \u{20}unchanged2\n\
             \u{20}unchanged3\n\
             +added line\n\
             \u{20}unchanged4";
        let rows = styled_diff_lines(text.lines(), 80);
        assert_eq!(change_row(&rows, 0, 0, true), Some(6));
        assert_eq!(change_row(&rows, 6, 0, true), Some(10));
        assert_eq!(change_row(&rows, 10, 0, true), None);
        assert_eq!(change_row(&rows, 11, 0, false), Some(10));
        assert_eq!(change_row(&rows, 10, 0, false), Some(6));
        assert_eq!(change_row(&rows, 6, 0, false), None);
    }

    #[test]
    fn finds_repositories_everywhere_but_in_caches_and_tool_stores() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        for repo in [
            "work/app",
            "work/app/nested",
            "deep/a/b/c/d/project",
            ".mate/companions/example",
            "work/app/node_modules/dependency",
            "Library/Caches/clone",
            ".local/share/nvim/lazy/plugin",
            "snap/tool/clone",
            ".var/app/clone",
            ".cache/clone",
            "Example.app/Contents/clone",
            "too/deep/a/b/c/d/e/f/g/h/project",
        ] {
            fs::create_dir_all(home.join(repo).join(".git")).unwrap();
        }
        // A linked worktree shares its main repository's configuration; a
        // submodule-style `.git` file is a repository of its own.
        fs::create_dir_all(home.join("work/app-feature")).unwrap();
        fs::write(
            home.join("work/app-feature/.git"),
            format!(
                "gitdir: {}\n",
                home.join("work/app/.git/worktrees/app-feature").display()
            ),
        )
        .unwrap();
        fs::create_dir_all(home.join("work/module")).unwrap();
        fs::write(
            home.join("work/module/.git"),
            "gitdir: ../app/.git/modules/module\n",
        )
        .unwrap();
        fs::create_dir_all(home.join("linked")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(home.join("work"), home.join("linked/work")).unwrap();
        let folders = std::sync::atomic::AtomicUsize::new(0);
        let found: Vec<_> = find_repositories(home, 8, 4, &folders)
            .into_iter()
            .map(|path| path.strip_prefix(home).unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            found,
            [
                ".mate/companions/example",
                "deep/a/b/c/d/project",
                "work/app",
                "work/app/nested",
                "work/module"
            ]
        );
        assert!(folders.load(std::sync::atomic::Ordering::Relaxed) > 10);
    }

    #[test]
    fn scans_at_the_legacy_depth_and_sorts_diverged_worktrees_first() {
        let scan = |path, recursive| {
            super::scan(
                path,
                Scan {
                    recursive,
                    max_depth: 3,
                    jobs: 4,
                },
            )
        };
        let workspace = tempdir().unwrap();
        let workspace = workspace.path().canonicalize().unwrap();
        let clean = workspace.join("clean");
        let diverged = workspace.join("group/diverged");
        init(&clean);
        init(&diverged);
        git(&diverged, &["commit", "--allow-empty", "-m", "base"]);
        git(&diverged, &["branch", "upstream"]);
        git(&diverged, &["branch", "--set-upstream-to=upstream"]);
        git(&diverged, &["config", "status.aheadBehind", "false"]);
        git(&diverged, &["commit", "--allow-empty", "-m", "ahead"]);
        let linked = workspace.join("group/linked");
        git(
            &diverged,
            &["worktree", "add", linked.to_str().unwrap(), "upstream"],
        );
        git(&linked, &["commit", "--allow-empty", "-m", "behind"]);

        assert_eq!(worktree(&workspace).unwrap(), None);
        assert_eq!(worktree(&linked).unwrap(), Some(linked.clone()));
        assert_eq!(scan(&workspace, None).0.len(), 1);
        assert_eq!(scan(&workspace, Some(2)).0.len(), 1);
        let (repos, issues) = scan(&workspace, Some(3));
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(repos.len(), 3);
        assert_eq!(repos[0].path, diverged);
        assert_eq!(repos[0].status, "↑1 ↓1");
        assert_eq!(repos[0].subject, "ahead");
        assert!(repos[0].dirty);
        assert!(!repos[1].dirty);

        let collection = workspace.join("collection");
        let nested = collection.join("group/nested");
        init(&nested);
        let (fallback, issues) = scan(&collection, None);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].path, nested);
    }

    #[test]
    fn workspace_main_batch_stashes_on_main_and_moves_main_elsewhere() {
        let parent = tempdir().unwrap();
        let bare = parent.path().join("remote.git");
        let workspaces = parent.path().join("workspace");
        let local = workspaces.join("local");
        let peer = parent.path().join("peer");
        fs::create_dir(&bare).unwrap();
        git(&bare, &["init", "--bare", "--initial-branch=main"]);
        for root in [&local, &peer] {
            init(root);
            git(root, &["remote", "add", "origin", bare.to_str().unwrap()]);
        }
        git(&local, &["commit", "--allow-empty", "-m", "origin"]);
        git(&local, &["push", "-u", "origin", "main"]);
        git(&peer, &["fetch", "origin"]);
        git(&peer, &["reset", "--hard", "origin/main"]);
        let advance = |message: &str| {
            git(&peer, &["commit", "--allow-empty", "-m", message]);
            git(&peer, &["push", "origin", "main"]);
        };
        let settings = Scan {
            recursive: None,
            max_depth: 3,
            jobs: 2,
        };
        let mains = ["master".to_owned(), "main".to_owned()];
        let main_subject = || text(&local, ["log", "-1", "--format=%s", "main"]).unwrap();

        assert_eq!(
            batch(&workspaces, settings, Batch::Main, &mains),
            ["local: main up to date"]
        );

        advance("on main");
        fs::write(local.join("untracked"), "preserve this").unwrap();
        assert_eq!(
            batch(&workspaces, settings, Batch::Main, &mains),
            ["local: Fast-forwarded main; local changes restored"]
        );
        assert_eq!(main_subject(), "on main");
        assert_eq!(
            fs::read_to_string(local.join("untracked")).unwrap(),
            "preserve this"
        );
        assert!(text(&local, ["stash", "list"]).unwrap().is_empty());

        git(&local, &["switch", "-c", "feature"]);
        advance("on feature");
        assert_eq!(
            batch(&workspaces, settings, Batch::Main, &mains),
            ["local: Fast-forwarded main"]
        );
        assert_eq!(main_subject(), "on feature");
        assert_eq!(
            text(&local, ["symbolic-ref", "--short", "HEAD"]).unwrap(),
            "feature"
        );

        git(&local, &["switch", "main"]);
        git(&local, &["commit", "--allow-empty", "-m", "local only"]);
        advance("diverged");
        assert_eq!(
            batch(&workspaces, settings, Batch::Main, &mains),
            ["local: Skipped (main has local commits)"]
        );
        assert_eq!(main_subject(), "local only");
    }

    #[test]
    fn workspace_batch_fast_forwards_and_pushes_without_rewriting_history() {
        let parent = tempdir().unwrap();
        let bare = parent.path().join("remote.git");
        let workspaces = parent.path().join("workspace");
        let local = workspaces.join("local");
        let peer = parent.path().join("peer");
        fs::create_dir(&bare).unwrap();
        git(&bare, &["init", "--bare", "--initial-branch=main"]);
        for root in [&local, &peer] {
            init(root);
            git(root, &["remote", "add", "origin", bare.to_str().unwrap()]);
        }
        git(&local, &["commit", "--allow-empty", "-m", "origin"]);
        git(&local, &["push", "-u", "origin", "main"]);
        git(&peer, &["fetch", "origin"]);
        git(&peer, &["reset", "--hard", "origin/main"]);
        git(&peer, &["commit", "--allow-empty", "-m", "from peer"]);
        git(&peer, &["push", "origin", "main"]);
        let settings = Scan {
            recursive: None,
            max_depth: 3,
            jobs: 2,
        };

        assert_eq!(
            batch(&workspaces, settings, Batch::Fetch, &[]),
            ["local: Fetched"]
        );
        assert_eq!(status(&local, false).unwrap().behind, 1);
        fs::write(local.join("untracked"), "preserve this").unwrap();
        assert_eq!(
            batch(&workspaces, settings, Batch::Sync, &[]),
            ["local: Skipped fast-forward (working tree has changes)"]
        );
        fs::remove_file(local.join("untracked")).unwrap();
        assert_eq!(
            batch(&workspaces, settings, Batch::Sync, &[]),
            ["local: Fast-forwarded"]
        );
        assert_eq!(
            text(&local, ["log", "-1", "--format=%s"]).unwrap(),
            "from peer"
        );

        git(&local, &["commit", "--allow-empty", "-m", "from local"]);
        assert_eq!(
            batch(&workspaces, settings, Batch::Sync, &[]),
            ["local: Pushed"]
        );
        assert_eq!(
            text(&bare, ["log", "-1", "--format=%s"]).unwrap(),
            "from local"
        );

        git(&peer, &["fetch"]);
        git(&peer, &["reset", "--hard", "origin/main"]);
        git(&peer, &["commit", "--allow-empty", "-m", "remote changes"]);
        git(&peer, &["push", "origin", "main"]);
        git(&local, &["commit", "--allow-empty", "-m", "local changes"]);
        assert_eq!(
            batch(&workspaces, settings, Batch::Sync, &[]),
            ["local: Skipped (branches diverged)"]
        );
        assert_eq!(
            text(&local, ["log", "-1", "--format=%s"]).unwrap(),
            "local changes"
        );
        assert_eq!(
            text(&bare, ["log", "-1", "--format=%s"]).unwrap(),
            "remote changes"
        );
    }

    #[test]
    fn web_urls_remove_user_info_and_accept_ssh_remotes() {
        assert_eq!(
            remote_web_url("git@example.org:project/repo.git").as_deref(),
            Some("https://example.org/project/repo")
        );
        assert_eq!(
            remote_web_url("https://user:test@example.org/project/repo.git?token=test").as_deref(),
            Some("https://example.org/project/repo")
        );
        assert!(remote_web_url("file:///private/project").is_none());
    }
}


