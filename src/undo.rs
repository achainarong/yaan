use std::{
    fs, io,
    io::{Seek, Write},
    path::{Path, PathBuf},
    process::Command,
};

use crate::{command_log::Log, git, rebase};

const STACK_RECORDS: &str = "yaan-stack-rewrites";

pub fn rebase_token(action: &str) -> Option<&str> {
    let token = action.strip_prefix("rebase yaan-")?;
    (token.len() == 24 && token.bytes().all(|byte| byte.is_ascii_alphanumeric())).then_some(token)
}

pub fn stack_record(todo: &Path, token: &str) -> io::Result<PathBuf> {
    let git_dir = todo
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| io::Error::other("Missing rebase Git directory"))?;
    Ok(std::path::absolute(git_dir)?
        .join(STACK_RECORDS)
        .join(token))
}

pub fn record_stack(state: &Path, record: &Path) -> io::Result<()> {
    let git_dir = record
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| io::Error::other("Missing rebase Git directory"))?;
    let head = git::checked(
        Command::new("git")
            .arg("--git-dir")
            .arg(git_dir)
            .args(["rev-parse", "--verify", "HEAD"])
            .output()?,
    )?;
    let refs = match fs::read(state) {
        Ok(refs) => refs,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let mut file = tempfile::NamedTempFile::new_in(git_dir.join(STACK_RECORDS))?;
    file.write_all(&head)?;
    file.write_all(&refs)?;
    file.persist(record).map_err(|error| error.error)?;
    Ok(())
}

struct RefChange {
    name: String,
    before: String,
    after: String,
}

fn stack_changes(path: &Path, action: &str, head: &Head) -> io::Result<Vec<RefChange>> {
    let Some(token) = action.strip_suffix(" (start)").and_then(rebase_token) else {
        return Ok(Vec::new());
    };
    let record = git::git_path(path, STACK_RECORDS)?.join(token);
    let data = match fs::read_to_string(record) {
        Ok(data) => data,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut lines = data.lines();
    if lines.next() != Some(&head.commit) {
        return Err(io::Error::other(
            "Stack rebase record does not match the final HEAD; undo stopped",
        ));
    }
    let valid_oid = |oid: &str| {
        oid.len() == head.commit.len() && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
    };
    let mut changes = Vec::new();
    while let Some(name) = lines.next() {
        let before = lines.next().unwrap_or_default();
        let after = lines.next().unwrap_or_default();
        if !name.starts_with("refs/heads/")
            || name
                .bytes()
                .any(|byte| byte.is_ascii_control() || byte == b' ')
            || !valid_oid(before)
            || !valid_oid(after)
        {
            return Err(io::Error::other(
                "Invalid stack rebase record; undo stopped",
            ));
        }
        if before != after && !after.bytes().all(|byte| byte == b'0') {
            changes.push(RefChange {
                name: name.into(),
                before: before.into(),
                after: after.into(),
            });
        }
    }
    Ok(changes)
}

fn move_stack(path: &Path, log: &mut Log, changes: &[RefChange], redo: bool) -> io::Result<()> {
    if changes.is_empty() {
        return Ok(());
    }
    let branches = git::text(
        path,
        [
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(symref)%00%(worktreepath)",
            "refs/heads/",
        ],
    )?;
    let mut input = tempfile::tempfile()?;
    for change in changes {
        let (old, new) = if redo {
            (&change.before, &change.after)
        } else {
            (&change.after, &change.before)
        };
        let branch = branches.lines().find_map(|line| {
            let (name, data) = line.split_once('\0')?;
            (name == change.name).then_some(data)
        });
        if branch != Some(&format!("{old}\0\0")) {
            return Err(io::Error::other(format!(
                "{} has moved or is checked out; stack change stopped",
                change.name
            )));
        }
        writeln!(input, "option no-deref\nupdate {} {new} {old}", change.name)?;
    }
    input.rewind()?;
    log.run_git(
        git::command(path)
            .args(["update-ref", "-m", "yaan stack undo/redo", "--stdin"])
            .stdin(input),
        "Restore lower stack refs",
    )?;
    Ok(())
}

#[derive(Clone, PartialEq, Eq)]
struct Head {
    branch: Option<String>,
    commit: String,
}

impl Head {
    fn read(path: &Path) -> io::Result<Self> {
        Ok(Self {
            branch: git::text(path, ["symbolic-ref", "-q", "HEAD"])
                .ok()
                .and_then(|reference| reference.strip_prefix("refs/heads/").map(str::to_owned)),
            commit: rebase::commit_id(path, "HEAD")?,
        })
    }

    fn previous(&self, commit: &str) -> Self {
        Self {
            branch: self.branch.clone(),
            commit: commit.into(),
        }
    }
}

enum Change {
    Checkout,
    Commit,
    Rewrite,
}

struct Step {
    before: Head,
    after: Head,
    change: Change,
    stack: Result<Vec<RefChange>, String>,
}

pub struct History {
    steps: Vec<Step>,
    position: usize,
    reflog_tip: String,
}

impl History {
    fn load(path: &Path, mut head: Head) -> io::Result<Self> {
        let log = git::text(path, ["reflog", "show", "--format=%H%x00%gs", "HEAD"])?;
        let entries: Vec<_> = log
            .lines()
            .filter_map(|line| line.split_once('\0'))
            .collect();
        let mut steps = Vec::new();
        let mut rebase_end: Option<bool> = None;
        if entries.first().is_none_or(|(id, _)| *id != head.commit) {
            return Err(io::Error::other("Current HEAD does not match the reflog"));
        }
        for pair in entries.windows(2) {
            let [(id, message), (previous, _)] = pair else {
                unreachable!("reflog windows always contain two entries");
            };
            let action = message.split(':').next().unwrap_or_default();
            let is_rebase = action.starts_with("rebase") || action.starts_with("pull");
            let mut stack = Ok(Vec::new());
            let change = if let Some(aborted) = rebase_end {
                if !is_rebase || !action.ends_with(" (start)") {
                    continue;
                }
                rebase_end = None;
                if !aborted {
                    stack = stack_changes(path, action, &head).map_err(|error| error.to_string());
                }
                if aborted || (head.commit == *previous && stack.as_ref().is_ok_and(Vec::is_empty))
                {
                    head.commit = (*previous).into();
                    continue;
                }
                Change::Rewrite
            } else if is_rebase && (action.ends_with(" (finish)") || action.ends_with(" (abort)")) {
                rebase_end = Some(action.ends_with(" (abort)"));
                continue;
            } else if let Some((from, to)) = message
                .strip_prefix("checkout: moving from ")
                .and_then(|names| names.split_once(" to "))
            {
                if let Some(branch) = &head.branch
                    && branch != to
                {
                    break;
                }
                let branch = (!matches!(from.len(), 40 | 64)
                    || !from.bytes().all(|byte| byte.is_ascii_hexdigit()))
                .then(|| from.to_owned());
                if branch == head.branch && *id == *previous {
                    continue;
                }
                let before = Head {
                    branch,
                    commit: (*previous).into(),
                };
                steps.push(Step {
                    before: before.clone(),
                    after: head,
                    change: Change::Checkout,
                    stack,
                });
                head = before;
                continue;
            } else if *id == *previous {
                continue;
            } else if action == "commit" || action.starts_with("commit (") {
                Change::Commit
            } else {
                Change::Rewrite
            };
            let before = head.previous(previous);
            steps.push(Step {
                before: before.clone(),
                after: head,
                change,
                stack,
            });
            head = before;
        }
        Ok(Self {
            steps,
            position: 0,
            reflog_tip: log.lines().next().unwrap_or_default().into(),
        })
    }

    pub fn run(
        history: &mut Option<Self>,
        path: &Path,
        log: &mut Log,
        redo: bool,
    ) -> io::Result<()> {
        if git::operation(path).is_some() {
            return Err(io::Error::other(
                "Finish the current Git operation before moving HEAD",
            ));
        }
        let head = Head::read(path)?;
        let reflog_tip = read_reflog_tip(path)?;
        if history.as_ref().is_none_or(|history| {
            history.reflog_tip != reflog_tip
                || history
                    .position
                    .checked_sub(1)
                    .and_then(|index| history.steps.get(index).map(|step| &step.before))
                    .or_else(|| history.steps.first().map(|step| &step.after))
                    != Some(&head)
        }) {
            if redo {
                return Err(io::Error::other(
                    "No yaan undo to redo for the current HEAD",
                ));
            }
            *history = Some(Self::load(path, head)?);
        }
        let history = history.as_mut().expect("undo history initialized");
        let step = if redo {
            history
                .position
                .checked_sub(1)
                .and_then(|index| history.steps.get(index))
                .ok_or_else(|| io::Error::other("No yaan undo to redo"))?
        } else {
            history
                .steps
                .get(history.position)
                .ok_or_else(|| io::Error::other("No earlier HEAD change to undo"))?
        };
        let target = if redo { &step.after } else { &step.before };
        let stack = step
            .stack
            .as_ref()
            .map_err(|error| io::Error::other(error.clone()))?;
        let mut command = git::command(path);
        if matches!(step.change, Change::Checkout) {
            if let Some(branch) = &target.branch {
                if rebase::commit_id(path, &format!("refs/heads/{branch}"))
                    .ok()
                    .as_ref()
                    != Some(&target.commit)
                {
                    return Err(io::Error::other(format!(
                        "{branch} has moved since checkout; undo stopped"
                    )));
                }
                command.args(["switch", "--no-guess", "--", branch]);
            } else {
                command.args(["switch", "--detach", &target.commit]);
            }
        } else if step.before != step.after {
            let reset = if matches!(step.change, Change::Commit)
                && (!redo || !index_matches(path, "HEAD")?)
            {
                // Retain the index from the undo, including any subsequent staging.
                "--soft"
            } else {
                if !matches!(step.change, Change::Commit) && !index_matches(path, "HEAD")? {
                    return Err(io::Error::other(
                        "Unstage changes or finish the conflict before moving HEAD",
                    ));
                }
                "--keep"
            };
            command.args(["reset", reset, &target.commit]);
        }
        // Check and move the lower refs as a batch before touching HEAD. Git
        // needs its own reset command to preserve local index/worktree state.
        move_stack(path, log, stack, redo)?;
        if step.before != step.after
            && let Err(error) = log.run_git(
                &mut command,
                if redo {
                    "Redo HEAD change"
                } else {
                    "Undo HEAD change"
                },
            )
        {
            if let Err(rollback) = move_stack(path, log, stack, !redo) {
                return Err(io::Error::other(format!(
                    "Could not move HEAD: {error}\nCould not restore lower stack refs: {rollback}"
                )));
            }
            return Err(error);
        }
        history.advance(redo);
        history.reflog_tip = read_reflog_tip(path).unwrap_or_default();
        Ok(())
    }

    fn advance(&mut self, redo: bool) {
        if redo {
            self.position -= 1;
        } else {
            self.position += 1;
        }
    }
}

fn read_reflog_tip(path: &Path) -> io::Result<String> {
    git::text(path, ["reflog", "show", "-1", "--format=%H%x00%gs", "HEAD"])
}

fn index_matches(path: &Path, revision: &str) -> io::Result<bool> {
    let result = git::command(path)
        .args(["diff", "--cached", "--quiet", revision, "--"])
        .output()?;
    match result.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => git::checked(result).map(|_| false),
    }
}
