use std::{
    collections::HashSet,
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
};

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::{
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Block, List, ListItem},
};

use crate::{Navigation, control, git, typed_character};

pub fn interactive(path: &Path, base: &str) -> io::Result<Command> {
    interactive_onto(path, base, None)
}

pub fn simple(path: &Path, base: &str, onto: Option<&str>) -> io::Result<Command> {
    let mut command = interactive_onto(path, base, onto)?;
    command
        .args(["--autostash", "--keep-empty", "--no-autosquash"])
        .env("YAAN_REBASE_NONINTERACTIVE", "1")
        .env("GIT_EDITOR", "true");
    Ok(command)
}

pub fn interactive_onto(path: &Path, base: &str, onto: Option<&str>) -> io::Result<Command> {
    let mut command = git::command(path);
    command.args(["rebase", "--interactive", "--rebase-merges"]);
    if let Some(onto) = onto {
        command.arg("--onto").arg(commit_id(path, onto)?);
    }
    if base == "--root" {
        command.arg("--root");
    } else {
        command.arg(commit_id(path, base)?);
    }
    command.env("GIT_SEQUENCE_EDITOR", helper("--internal-rebase-todo")?);
    command.env_remove("YAAN_REBASE_REWORD");
    command.env_remove("YAAN_REBASE_EDIT");
    command.env_remove("YAAN_REBASE_DROP");
    command.env_remove("YAAN_REBASE_FIXUP_BOUNDARY");
    command.env_remove("YAAN_REBASE_NONINTERACTIVE");
    command.env_remove("YAAN_REBASE_EXEC_AFTER");
    command.env_remove("YAAN_REBASE_EXEC");
    command.env_remove("YAAN_REBASE_SQUASH");
    command.env_remove("YAAN_REBASE_MOVE");
    command.env_remove("YAAN_TODO_STEP");
    track_stack(&mut command)?;
    Ok(command)
}

// Only the start entry needs the identifier. A later `git rebase --continue`
// can finish with Git's default reflog action, including outside yaan.
fn track_stack(command: &mut Command) -> io::Result<()> {
    let token = tempfile::Builder::new()
        .prefix("yaan-")
        .rand_bytes(24)
        .tempfile()?;
    let name = token.path().file_name().unwrap().to_string_lossy();
    command.env("GIT_REFLOG_ACTION", format!("rebase {name}"));
    Ok(())
}

pub fn stack_fixup(
    path: &Path,
    target: &str,
    config: &crate::config::Config,
) -> io::Result<Option<Command>> {
    if git::operation(path).is_some()
        || git::text(path, ["config", "--bool", "rebase.updateRefs"])
            .as_deref()
            .ok()
            != Some("true")
    {
        return Ok(None);
    }
    for main in crate::custom::main_refs(path, config) {
        if git::is_ancestor(path, target, &main)? {
            return Ok(None);
        }
    }
    let branches = git::text(
        path,
        [
            "for-each-ref",
            "--format=%(objectname)%00%(refname)%00%(worktreepath)",
            "refs/heads/",
        ],
    )?;
    let available: Vec<_> = branches
        .lines()
        .filter_map(|line| {
            let (id, rest) = line.split_once('\0')?;
            let (reference, worktree) = rest.split_once('\0')?;
            worktree.is_empty().then_some((id, reference))
        })
        .collect();
    let history = git::text(path, ["rev-list", "--first-parent", "--parents", "HEAD"])?;
    let mut commits = history.lines();
    let head = commits
        .next()
        .and_then(|line| line.split_whitespace().next());
    if head == Some(target) {
        return Ok(None);
    }
    let mut boundary = None;
    for line in commits {
        let mut fields = line.split_whitespace();
        let Some(id) = fields.next() else { break };
        let parent = fields.next().unwrap_or("--root");
        if available.iter().any(|(tip, _)| *tip == id) {
            boundary = Some((id, parent));
        }
        if id == target {
            let Some((id, base)) = boundary else {
                return Ok(None);
            };
            let copies: Vec<_> = available
                .iter()
                .filter_map(|(id, reference)| (Some(*id) == head).then_some(*reference))
                .collect();
            let mut command = simple(path, base, None)?;
            command
                .env("YAAN_REBASE_FIXUP_BOUNDARY", id)
                .env("YAAN_REBASE_FIXUP_COPIES", copies.join(" "));
            return Ok(Some(command));
        }
    }
    Ok(None)
}

pub fn commit_id(path: &Path, revision: &str) -> io::Result<String> {
    git::text(
        path,
        [
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{revision}^{{commit}}"),
        ],
    )
}

pub fn branch(path: &Path) -> io::Result<String> {
    git::text(path, ["symbolic-ref", "--short", "HEAD"])
        .map_err(|_| io::Error::other("Switch to a local branch first"))
}

fn helper(flag: &str) -> io::Result<String> {
    let binary = env::current_exe()?
        .into_os_string()
        .into_string()
        .map_err(|_| io::Error::other("The path to yaan is not UTF-8"))?;
    Ok(format!("{} {flag}", shell_words::quote(&binary)))
}

fn old_commit(path: &Path, target: &str) -> io::Result<(String, String)> {
    branch(path)?;
    let target = commit_id(path, target)?;
    git::output(path, ["merge-base", "--is-ancestor", &target, "HEAD"])
        .map_err(|_| io::Error::other("The selected commit is not an ancestor of HEAD"))?;
    let parents = git::text(
        path,
        ["rev-list", "--parents", "--max-count=1", &target, "--"],
    )?;
    let mut parents = parents.split_whitespace().skip(1);
    let base = parents.next().unwrap_or("--root");
    if parents.next().is_some() {
        return Err(io::Error::other(
            "Use interactive rebase to edit a merge commit",
        ));
    }
    Ok((target, base.to_owned()))
}

/// The first parent of `commit` when it is a merge.
fn merge_parent(path: &Path, commit: &str) -> io::Result<Option<String>> {
    let parents = git::text(
        path,
        ["rev-list", "--parents", "--max-count=1", commit, "--"],
    )?;
    let parents: Vec<_> = parents.split_whitespace().skip(1).collect();
    Ok((parents.len() > 1).then(|| parents[0].to_owned()))
}

fn require_idle(path: &Path) -> io::Result<()> {
    if git::operation(path).is_some() {
        return Err(io::Error::other(
            "Finish the current Git operation before editing history",
        ));
    }
    Ok(())
}

fn history_rebase(path: &Path, base: &str) -> io::Result<Command> {
    let mut command = git::command(path);
    command
        .args(["rebase", "--interactive", "--rebase-merges", base])
        .env("GIT_SEQUENCE_EDITOR", helper("--internal-rebase-todo")?)
        .env_remove("YAAN_REBASE_FIXUP_BOUNDARY")
        .env_remove("YAAN_REBASE_DROP")
        .env_remove("YAAN_REBASE_REWORD")
        .env_remove("YAAN_REBASE_EDIT")
        .env_remove("YAAN_REBASE_EDITOR")
        .env_remove("YAAN_REBASE_EXEC_AFTER")
        .env_remove("YAAN_REBASE_EXEC")
        .env_remove("YAAN_REBASE_SQUASH")
        .env_remove("YAAN_REBASE_MOVE")
        .env_remove("YAAN_TODO_STEP");
    track_stack(&mut command)?;
    Ok(command)
}

/// The current branch's first-parent history, newest first, as
/// `(commit, first parent)`; the root commit's parent is `--root`.
fn first_parent_history(path: &Path) -> io::Result<Vec<(String, String, bool)>> {
    let history = git::text(path, ["rev-list", "--first-parent", "--parents", "HEAD"])?;
    Ok(history
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let id = fields.next()?.to_owned();
            let parent = fields.next().unwrap_or("--root").to_owned();
            Some((id, parent, fields.next().is_some()))
        })
        .collect())
}

/// Positions of `commits` in the first-parent history, which must form one
/// unbroken run of ordinary (non-merge) commits.
fn contiguous_run(
    history: &[(String, String, bool)],
    commits: &[String],
) -> io::Result<std::ops::RangeInclusive<usize>> {
    if commits.is_empty() {
        return Err(io::Error::other("Select at least one commit"));
    }
    let mut positions = Vec::new();
    for commit in commits {
        let position = history
            .iter()
            .position(|(id, _, _)| id == commit)
            .ok_or_else(|| {
                io::Error::other("Select commits on the current branch's first-parent history")
            })?;
        positions.push(position);
    }
    positions.sort_unstable();
    let (first, last) = (positions[0], positions[positions.len() - 1]);
    if last - first + 1 != positions.len() {
        return Err(io::Error::other("Select one unbroken range of commits"));
    }
    Ok(first..=last)
}

/// LazyGit's `s` and `f`: squash (keeping both messages) or fix up
/// (keeping the older message) the selected commits into the commit just
/// below them. Merges above the selection are recreated with their own
/// trees (see `replay_merge`), so their conflict resolutions survive.
pub fn squash(path: &Path, commits: &[String], fixup: bool) -> io::Result<Command> {
    require_idle(path)?;
    branch(path)?;
    let commits = commits
        .iter()
        .map(|commit| commit_id(path, commit))
        .collect::<io::Result<Vec<_>>>()?;
    let history = first_parent_history(path)?;
    let run = contiguous_run(&history, &commits)?;
    let (_, base, _) = history
        .get(run.end() + 1)
        .ok_or_else(|| io::Error::other("There is no commit below the selection to squash into"))?;
    if history[*run.start()..=*run.end() + 1]
        .iter()
        .any(|(_, _, merge)| *merge)
    {
        return Err(io::Error::other("Merge commits cannot be squashed"));
    }
    let mut command = history_rebase(path, base)?;
    command
        .args(["--no-autosquash", "--autostash"])
        .env(
            "YAAN_REBASE_SQUASH",
            format!(
                "{} {}",
                if fixup { "fixup" } else { "squash" },
                commits.join(" ")
            ),
        )
        // Squash keeps the combined message as Git writes it.
        .env("GIT_EDITOR", "true");
    Ok(command)
}

/// LazyGit's Ctrl+J and Ctrl+K: move the selected commits one step down
/// (older) or up (newer) in the branch.
pub fn move_commits(path: &Path, commits: &[String], down: bool) -> io::Result<Command> {
    require_idle(path)?;
    branch(path)?;
    let commits = commits
        .iter()
        .map(|commit| commit_id(path, commit))
        .collect::<io::Result<Vec<_>>>()?;
    let history = first_parent_history(path)?;
    let run = contiguous_run(&history, &commits)?;
    let (other, oldest) = if down {
        let other = run.end() + 1;
        if other >= history.len() {
            return Err(io::Error::other(
                "The selection is already the oldest commit",
            ));
        }
        (other, other)
    } else {
        let other = run
            .start()
            .checked_sub(1)
            .ok_or_else(|| io::Error::other("The selection is already the newest commit"))?;
        (other, *run.end())
    };
    if history[*run.start().min(&other)..=oldest]
        .iter()
        .any(|(_, _, merge)| *merge)
    {
        return Err(io::Error::other("Merge commits cannot be moved"));
    }
    let base = &history[oldest].1;
    let mut command = history_rebase(path, base)?;
    command
        .args(["--no-autosquash", "--autostash"])
        .env(
            "YAAN_REBASE_MOVE",
            format!(
                "{} {} {}",
                if down { "down" } else { "up" },
                history[other].0,
                commits.join(" ")
            ),
        )
        .env("GIT_EDITOR", "true");
    Ok(command)
}

/// LazyGit's `S`: squash every `fixup!` commit above the selected commit
/// into its target (autosquash).
pub fn apply_fixups(path: &Path, target: &str) -> io::Result<Command> {
    require_idle(path)?;
    branch(path)?;
    let target = commit_id(path, target)?;
    git::output(path, ["merge-base", "--is-ancestor", &target, "HEAD"])
        .map_err(|_| io::Error::other("The selected commit is not an ancestor of HEAD"))?;
    let parents = git::text(
        path,
        ["rev-list", "--parents", "--max-count=1", &target, "--"],
    )?;
    let base = parents
        .split_whitespace()
        .nth(1)
        .unwrap_or("--root")
        .to_owned();
    let mut command = history_rebase(path, &base)?;
    command
        .args(["--autosquash", "--autostash"])
        .env("YAAN_REBASE_NONINTERACTIVE", "1")
        .env("GIT_EDITOR", "true");
    Ok(command)
}

/// LazyGit's `e`: start a rebase that stops at the selected commit so it
/// can be changed, then continued from the menu.
pub fn edit_commit(path: &Path, target: &str) -> io::Result<Command> {
    require_idle(path)?;
    let target = commit_id(path, target)?;
    let history = first_parent_history(path)?;
    let (_, base, merge) = history
        .iter()
        .find(|(id, _, _)| *id == target)
        .ok_or_else(|| {
            io::Error::other("Select a commit on the current branch's first-parent history")
        })?;
    if *merge {
        return Err(io::Error::other(
            "Use interactive rebase to edit a merge commit",
        ));
    }
    let mut command = history_rebase(path, base)?;
    command
        .args(["--no-autosquash", "--autostash"])
        .env("YAAN_REBASE_EDIT", &target)
        .env("GIT_EDITOR", "true");
    Ok(command)
}

/// Amend an older commit with the staged changes through a fixup and
/// autosquash rebase.
pub fn amend_commit(path: &Path, target: &str) -> io::Result<()> {
    require_idle(path)?;
    let (target, base) = old_commit(path, target)?;
    let mut command = history_rebase(path, &base)?;
    command
        .args(["--autosquash", "--autostash"])
        .env("YAAN_REBASE_NONINTERACTIVE", "1");
    git::output(path, ["commit", "--fixup", &target])?;
    git::checked(command.output()?).map_err(|error| {
        io::Error::other(format!(
            "Fixup commit created; autosquash did not finish:\n{error}"
        ))
    })?;
    Ok(())
}

/// Build the command that replaces a commit's message. HEAD is amended in
/// place with `--only`, so staged and unstaged changes stay where they are.
/// Older commits are reworded through a rebase that also honors
/// `rebase.updateRefs`. With `editor`, Git's configured editor opens on the
/// supplied message before it is used.
pub fn reword(path: &Path, target: &str, message: &str, editor: bool) -> io::Result<Command> {
    require_idle(path)?;
    let target = commit_id(path, target)?;
    if commit_id(path, "HEAD")? == target {
        let mut command = git::command(path);
        command.args([
            "commit",
            "--amend",
            "--only",
            "--allow-empty",
            "--message",
            message,
        ]);
        if editor {
            command.arg("--edit");
        }
        return Ok(command);
    }
    if let Some(first_parent) = merge_parent(path, &target)? {
        // A merge is recreated from its original (so its conflict
        // resolutions survive) and then amended with the new message.
        branch(path)?;
        git::output(path, ["merge-base", "--is-ancestor", &target, "HEAD"])
            .map_err(|_| io::Error::other("The selected commit is not an ancestor of HEAD"))?;
        let mut command = history_rebase(path, &first_parent)?;
        command
            .args(["--no-autosquash", "--autostash"])
            .env("YAAN_REBASE_EXEC_AFTER", &target)
            .env(
                "YAAN_REBASE_EXEC",
                "git commit --amend --only --allow-empty --no-verify",
            )
            .env("GIT_EDITOR", helper("--internal-git-message")?)
            .env("YAAN_REBASE_MESSAGE", message);
        if editor {
            command.env(
                "YAAN_REBASE_EDITOR",
                git::text(path, ["var", "GIT_EDITOR"])?,
            );
        }
        return Ok(command);
    }
    let (target, base) = old_commit(path, &target)?;
    let mut command = history_rebase(path, &base)?;
    command
        .args(["--no-autosquash", "--autostash"])
        .env("YAAN_REBASE_REWORD", &target)
        .env_remove("YAAN_REBASE_NONINTERACTIVE")
        .env("GIT_EDITOR", helper("--internal-git-message")?)
        .env("YAAN_REBASE_MESSAGE", message);
    if editor {
        command.env(
            "YAAN_REBASE_EDITOR",
            git::text(path, ["var", "GIT_EDITOR"])?,
        );
    }
    Ok(command)
}

/// LazyGit's "Amend commit attribute" changes.
pub enum AuthorChange {
    Reset,
    Set(String),
    AddCoAuthor(String),
}

/// Amend the author or add a co-author trailer on each selected commit.
/// HEAD alone is amended in place with `--only`; otherwise a rebase runs the
/// amend after each selected commit, autostashing local changes and keeping
/// `rebase.updateRefs` behavior.
pub fn amend_author(path: &Path, commits: &[String], change: &AuthorChange) -> io::Result<Command> {
    require_idle(path)?;
    branch(path)?;
    if commits.is_empty() {
        return Err(io::Error::other("Select at least one commit"));
    }
    let mut amend = vec![
        "commit".to_owned(),
        "--amend".into(),
        "--allow-empty".into(),
        "--only".into(),
        "--no-edit".into(),
        "--no-verify".into(),
    ];
    match change {
        AuthorChange::Reset => amend.push("--reset-author".into()),
        AuthorChange::Set(author) => {
            amend.push(format!(
                "--author={}",
                crate::commit_form::identity(author)?
            ));
        }
        AuthorChange::AddCoAuthor(author) => {
            let author = crate::commit_form::identity(author)?;
            amend.push(format!("--trailer=Co-authored-by: {author}"));
        }
    }
    let head = commit_id(path, "HEAD")?;
    let targets = commits
        .iter()
        .map(|commit| commit_id(path, commit))
        .collect::<io::Result<Vec<_>>>()?;
    if targets == [head] {
        let mut command = git::command(path);
        command.args(&amend);
        return Ok(command);
    }
    let history = git::text(path, ["rev-list", "--first-parent", "--parents", "HEAD"])?;
    let mut remaining: HashSet<_> = targets.iter().map(String::as_str).collect();
    let mut base = "--root";
    for line in history.lines() {
        let mut fields = line.split_whitespace();
        if fields.next().is_some_and(|id| remaining.remove(id)) {
            // A merge is kept as it is and amended after it is recreated.
            base = fields.next().unwrap_or("--root");
            if remaining.is_empty() {
                break;
            }
        }
    }
    if !remaining.is_empty() {
        return Err(io::Error::other(
            "Select commits on the current branch's first-parent history",
        ));
    }
    let mut amend_command = vec!["git".to_owned()];
    amend_command.extend(amend);
    let mut command = history_rebase(path, base)?;
    command
        .args(["--no-autosquash", "--autostash"])
        .env("YAAN_REBASE_EXEC_AFTER", targets.join(" "))
        .env("YAAN_REBASE_EXEC", shell_words::join(amend_command))
        .env("GIT_EDITOR", "true");
    Ok(command)
}

pub fn drop_commits(path: &Path, commits: &[String]) -> io::Result<Command> {
    branch(path)?;
    require_idle(path)?;
    if commits.is_empty() {
        return Err(io::Error::other("Select at least one commit to drop"));
    }
    let history = git::text(path, ["rev-list", "--first-parent", "--parents", "HEAD"])?;
    let mut remaining: HashSet<_> = commits.iter().map(String::as_str).collect();
    let mut base = "--root";
    for line in history.lines() {
        let mut fields = line.split_whitespace();
        if fields.next().is_some_and(|id| remaining.remove(id)) {
            base = fields.next().unwrap_or("--root");
            if fields.next().is_some() {
                return Err(io::Error::other(
                    "Use interactive rebase to edit a merge commit",
                ));
            }
            if remaining.is_empty() {
                break;
            }
        }
    }
    if !remaining.is_empty() {
        return Err(io::Error::other(
            "Drop requires commits on the current branch's first-parent history",
        ));
    }
    let mut command = interactive(path, base)?;
    command
        .args(["--no-autosquash", "--autostash"])
        .env("YAAN_REBASE_DROP", commits.join(" "))
        .env("GIT_EDITOR", "true");
    Ok(command)
}

pub fn remove_or_split_patch(
    path: &Path,
    revision: &str,
    patch: &[u8],
    subject: Option<&str>,
) -> io::Result<()> {
    edit_commit_with(path, revision, |path| {
        crate::patch::apply_bytes(path, patch, true, true)?;
        git::output(path, ["commit", "--amend", "--no-edit", "--allow-empty"])?;
        if let Some(subject) = subject {
            crate::patch::apply_bytes(path, patch, true, false)?;
            git::commit(path, subject)?;
        }
        Ok(())
    })
}

/// LazyGit's "Move patch out into index": take the patch out of its commit
/// and leave it staged.
pub fn move_patch_to_index(path: &Path, revision: &str, patch: &[u8]) -> io::Result<()> {
    remove_or_split_patch(path, revision, patch, None)?;
    crate::patch::apply_bytes(path, patch, true, false).map_err(|error| {
        io::Error::other(format!(
            "The patch was removed from its commit but could not be staged: {error}"
        ))
    })
}

/// LazyGit's "Move patch to selected commit": take the patch out of `from`
/// and add it to `to`, older or newer, on a linear branch.
pub fn move_patch(path: &Path, from: &str, to: &str, patch: &[u8]) -> io::Result<()> {
    let (from, _) = old_commit(path, from)?;
    let (to, _) = old_commit(path, to)?;
    if from == to {
        return Err(io::Error::other(
            "Choose a different commit to move the patch to",
        ));
    }
    // Removing the patch rewrites the commits above `from`; find `to` again
    // by its distance from HEAD.
    let distance = git::text(
        path,
        [
            "rev-list",
            "--count",
            "--first-parent",
            &format!("{to}..HEAD"),
            "--",
        ],
    )?;
    let distance: usize = distance
        .trim()
        .parse()
        .map_err(|_| io::Error::other("Could not count commits above the target"))?;
    remove_or_split_patch(path, &from, patch, None)?;
    let to = commit_id(path, &format!("HEAD~{distance}"))?;
    edit_commit_with(path, &to, |path| {
        crate::patch::apply_bytes(path, patch, true, false)?;
        git::output(path, ["commit", "--amend", "--no-edit", "--allow-empty"])?;
        Ok(())
    })
}

/// Stop a rebase at `revision`, run `change` there, and continue.
fn edit_commit_with(
    path: &Path,
    revision: &str,
    change: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let (revision, base) = old_commit(path, revision)?;
    if !git::status(path, true)?.changes.is_empty() || git::operation(path).is_some() {
        return Err(io::Error::other(
            "Finish Git operations and clean the index and worktree before rewriting history",
        ));
    }
    let mut command = git::command(path);
    command
        .args([
            "rebase",
            "--interactive",
            "--rebase-merges",
            "--no-autosquash",
            &base,
        ])
        .env("GIT_SEQUENCE_EDITOR", helper("--internal-rebase-todo")?)
        .env_remove("YAAN_REBASE_REWORD")
        .env_remove("YAAN_REBASE_FIXUP_BOUNDARY")
        .env_remove("YAAN_REBASE_DROP")
        .env_remove("YAAN_REBASE_NONINTERACTIVE")
        .env("YAAN_REBASE_EDIT", &revision);
    track_stack(&mut command)?;
    git::checked(command.output()?)?;
    let result = (|| -> io::Result<()> {
        if commit_id(path, "REBASE_HEAD").ok().as_deref() != Some(&revision) {
            return Err(io::Error::other(
                "Rebase did not stop at the selected commit",
            ));
        }
        change(path)?;
        let output = git::command(path)
            .args(["rebase", "--continue"])
            .env("GIT_EDITOR", "true")
            .output()?;
        git::checked(output)?;
        Ok(())
    })();
    result.map_err(|error| io::Error::other(format!("History edit stopped. Inspect the worktree and use the rebase menu to continue or abort:\n{error}")))
}

pub fn replace_message(path: &Path) -> io::Result<()> {
    let message = env::var("YAAN_REBASE_MESSAGE")
        .ok()
        .filter(|message| !message.trim().is_empty())
        .ok_or_else(|| io::Error::other("No rebase message supplied"))?;
    fs::write(path, format!("{message}\n"))?;
    let Some(editor) = env::var_os("YAAN_REBASE_EDITOR") else {
        return Ok(());
    };
    // Run the editor the way Git does: through the shell, with the message
    // file as its argument.
    let mut script = editor;
    script.push(" \"$@\"");
    let status = Command::new("sh")
        .arg("-c")
        .arg(script)
        .arg("editor")
        .arg(path)
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!("The editor exited with {status}")));
    }
    Ok(())
}

/// Change one pending step of a stopped rebase: `pick`, `squash`,
/// `fixup`, `edit`, or `drop` it, or move it `down` (older) or `up`
/// (newer). `step` and `id` name it as `git::rebase_todo` listed it; if the
/// plan changed since, nothing is changed.
pub fn edit_step(path: &Path, step: usize, id: &str, change: &str) -> io::Result<Command> {
    if git::operation(path) != Some(git::Operation::Rebase) {
        return Err(io::Error::other("No rebase is in progress"));
    }
    let id = if id.is_empty() { "-" } else { id };
    let mut command = git::command(path);
    command
        .args(["rebase", "--edit-todo"])
        .env("GIT_SEQUENCE_EDITOR", helper("--internal-rebase-todo")?)
        .env("YAAN_TODO_STEP", format!("{change} {step} {id}"));
    Ok(command)
}

/// Open the plan editor on a stopped rebase's remaining steps.
pub fn edit_plan(path: &Path) -> io::Result<Command> {
    if git::operation(path) != Some(git::Operation::Rebase) || git::rebase_todo(path).is_empty() {
        return Err(io::Error::other("No interactive rebase is stopped"));
    }
    let mut command = git::command(path);
    command
        .args(["rebase", "--edit-todo"])
        .env("GIT_SEQUENCE_EDITOR", helper("--internal-rebase-todo")?)
        .env("YAAN_TODO_STEP", "plan");
    Ok(command)
}

fn change_step(lines: &mut [String], spec: &str) -> io::Result<()> {
    let mut words = spec.split_whitespace();
    let (Some(action), Some(step), Some(id)) = (words.next(), words.next(), words.next()) else {
        return Err(io::Error::other("Invalid rebase step"));
    };
    let step: usize = step
        .parse()
        .map_err(|_| io::Error::other("Invalid rebase step"))?;
    let steps: Vec<_> = (0..lines.len())
        .filter(|&index| {
            let line = lines[index].trim();
            !line.is_empty() && !line.starts_with('#')
        })
        .collect();
    let index = steps
        .get(step)
        .copied()
        // `--edit-todo` shows abbreviated hashes; the plan on disk has full ones.
        .filter(|&index| {
            id == "-"
                || lines[index].split_whitespace().any(|field| {
                    field.len() >= 4 && (id.starts_with(field) || field.starts_with(id))
                })
        })
        .ok_or_else(|| io::Error::other("The rebase plan changed; refresh and try again"))?;
    let movable = |line: &str| editable(line) || update_ref(line);
    match action {
        "down" | "up" => {
            let other = if action == "down" {
                step.checked_sub(1)
            } else {
                step.checked_add(1)
            }
            .and_then(|other| steps.get(other).copied())
            .ok_or_else(|| io::Error::other("The step cannot move further"))?;
            if !movable(&lines[index]) || !movable(&lines[other]) {
                return Err(io::Error::other("Only commits and branch updates can move"));
            }
            lines.swap(index, other);
        }
        "pick" | "squash" | "fixup" | "edit" | "drop" if editable(&lines[index]) => {
            change(&mut lines[index], action);
        }
        _ => {
            return Err(io::Error::other(format!(
                "A {} step cannot be changed to {action}",
                lines[index].split_whitespace().next().unwrap_or_default()
            )));
        }
    }
    Ok(())
}

pub fn edit_todo(path: PathBuf) -> io::Result<()> {
    let todo = fs::read_to_string(&path)?;
    let mut lines: Vec<String> = todo.lines().map(str::to_owned).collect();
    if let Ok(spec) = env::var("YAAN_TODO_STEP") {
        // `git rebase --edit-todo`: change one step, or edit the plan, and
        // nothing else.
        if spec == "plan" {
            let mut terminal = ratatui::try_init()?;
            let result = run_editor(&mut terminal, &mut lines);
            let restore = ratatui::try_restore();
            result?;
            restore?;
        } else {
            change_step(&mut lines, &spec)?;
        }
        let mut file = fs::File::create(path)?;
        for line in lines {
            writeln!(file, "{line}")?;
        }
        return Ok(());
    }
    // Branches that shared the original tip are copies, not lower stack
    // boundaries. Keep them on the old history unless explicitly rebased.
    if let Some(last_commit) = lines.iter().rposition(|line| {
        editable(line) || matches!(line.split_whitespace().next(), Some("merge" | "m"))
    }) {
        let mut index = 0;
        lines.retain(|line| {
            let keep = index <= last_commit || !update_ref(line);
            index += 1;
            keep
        });
    }
    let automatic = env::var("YAAN_REBASE_REWORD")
        .map(|target| (target, "reword"))
        .or_else(|_| env::var("YAAN_REBASE_EDIT").map(|target| (target, "edit")));
    if let Ok(targets) = env::var("YAAN_REBASE_DROP") {
        change_todos(&mut lines, targets.split_whitespace(), "drop")?;
    } else if let Ok(spec) = env::var("YAAN_REBASE_SQUASH") {
        let mut words = spec.split_whitespace();
        let action = words
            .next()
            .filter(|action| matches!(*action, "squash" | "fixup"))
            .ok_or_else(|| io::Error::other("Invalid squash request"))?;
        let ids: Vec<_> = words.collect();
        let span = squash_span(&lines, &ids)?;
        change_todos(&mut lines, ids.iter().copied(), action)?;
        replay_merges_after(&mut lines, *span.end())?;
    } else if let Ok(spec) = env::var("YAAN_REBASE_MOVE") {
        let span = commit_span(&lines, spec.split_whitespace().skip(1))?;
        move_todos(&mut lines, &spec)?;
        replay_merges_after(&mut lines, *span.end())?;
    } else if let Ok(targets) = env::var("YAAN_REBASE_EXEC_AFTER") {
        let command = env::var("YAAN_REBASE_EXEC")
            .map_err(|_| io::Error::other("No rebase command supplied"))?;
        exec_after(&mut lines, targets.split_whitespace(), &command)?;
    } else if let Ok(boundary) = env::var("YAAN_REBASE_FIXUP_BOUNDARY") {
        place_stack_fixup(&mut lines, &boundary)?;
    } else if let Ok((target, action)) = automatic {
        change_todos(&mut lines, std::iter::once(target.as_str()), action)?;
    } else if env::var_os("YAAN_REBASE_NONINTERACTIVE").is_none() {
        let mut terminal = ratatui::try_init()?;
        let result = run_editor(&mut terminal, &mut lines);
        let restore = ratatui::try_restore();
        result?;
        restore?;
    }
    if lines.iter().any(|line| update_ref(line))
        && let Ok(action) = env::var("GIT_REFLOG_ACTION")
        && let Some(id) = crate::undo::rebase_token(&action)
    {
        let state = std::path::absolute(path.with_file_name("update-refs"))?;
        let record = crate::undo::stack_record(&path, id)?;
        fs::create_dir_all(
            record
                .parent()
                .ok_or_else(|| io::Error::other("Missing Git directory"))?,
        )?;
        fs::File::create_new(&record)?;
        // Git removes its sequencer state after applying these updates. Read
        // the actual before/after pairs after all todo instructions have run.
        lines.push(format!(
            "exec {} {} {}",
            helper("--internal-rebase-refs")?,
            shell_path(&state)?,
            shell_path(&record)?
        ));
    }
    let mut file = fs::File::create(path)?;
    for line in lines {
        writeln!(file, "{line}")?;
    }
    Ok(())
}

fn shell_path(path: &Path) -> io::Result<String> {
    path.to_str()
        .map(|path| shell_words::quote(path).into_owned())
        .ok_or_else(|| io::Error::other("The rebase state path is not UTF-8"))
}

fn place_stack_fixup(lines: &mut Vec<String>, boundary: &str) -> io::Result<()> {
    let copies = env::var("YAAN_REBASE_FIXUP_COPIES").unwrap_or_default();
    let fixup = env::var("YAAN_REBASE_FIXUP_COMMIT").unwrap_or_default();
    lines.retain(|line| {
        !update_ref(line)
            || !line
                .split_whitespace()
                .nth(1)
                .is_some_and(|reference| copies.split_whitespace().any(|copy| copy == reference))
    });
    let old = lines
        .iter()
        .position(|line| todo_commit(line, &fixup))
        .ok_or_else(|| io::Error::other("Fixup commit was not found in the rebase plan"))?;
    let new = lines
        .iter()
        .position(|line| todo_commit(line, boundary))
        .map(|index| index + 1)
        .filter(|&index| {
            index <= old
                && lines[index..]
                    .iter()
                    .find(|line| !line.trim().is_empty())
                    .is_some_and(|line| update_ref(line))
        })
        .ok_or_else(|| io::Error::other("Stack boundary was not found in the rebase plan"))?;
    let line = lines.remove(old);
    lines.insert(new, line);
    Ok(())
}

fn todo_commit(line: &str, target: &str) -> bool {
    let mut fields = line.split_whitespace();
    let id = match fields.next() {
        Some("pick" | "p") => fields.next(),
        Some("merge" | "m") if matches!(fields.next(), Some("-C" | "-c")) => fields.next(),
        _ => None,
    };
    id.is_some_and(|id| id.len() >= 4 && target.starts_with(id))
}

fn change_todos<'a>(
    lines: &mut [String],
    targets: impl IntoIterator<Item = &'a str>,
    action: &str,
) -> io::Result<()> {
    let mut remaining: HashSet<_> = targets.into_iter().collect();
    if remaining.is_empty()
        || remaining.iter().any(|id| {
            !matches!(id.len(), 40 | 64) || !id.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    {
        return Err(io::Error::other("Invalid rebase commit"));
    }
    for line in lines {
        let mut fields = line.split_whitespace();
        if matches!(fields.next(), Some("pick" | "p"))
            && let Some(id) = fields.next()
            && id.len() >= 4
            && let Some(target) = remaining.iter().copied().find(|hash| hash.starts_with(id))
        {
            remaining.remove(target);
            change(line, action);
        }
    }
    if !remaining.is_empty() {
        return Err(io::Error::other(
            "Selected commits were not found in the rebase plan",
        ));
    }
    Ok(())
}

/// Insert `exec <command>` after each target's pick line.
fn exec_after<'a>(
    lines: &mut Vec<String>,
    targets: impl IntoIterator<Item = &'a str>,
    command: &str,
) -> io::Result<()> {
    let mut remaining: HashSet<_> = targets.into_iter().collect();
    let mut index = 0;
    while index < lines.len() {
        if let Some(id) = todo_id(&lines[index])
            && id.len() >= 4
            && let Some(target) = remaining.iter().copied().find(|hash| hash.starts_with(id))
        {
            remaining.remove(target);
            lines.insert(index + 1, format!("exec {command}"));
            index += 1;
        }
        index += 1;
    }
    if !remaining.is_empty() {
        return Err(io::Error::other(
            "Selected commits were not found in the rebase plan",
        ));
    }
    Ok(())
}

/// The commit a `pick` or `merge -C`/`-c` todo line names.
fn todo_id(line: &str) -> Option<&str> {
    let mut fields = line.split_whitespace();
    match fields.next() {
        Some("pick" | "p") => fields.next(),
        Some("merge" | "m") if matches!(fields.next(), Some("-C" | "-c")) => fields.next(),
        _ => None,
    }
}

/// The todo lines naming `ids`, from the first to the last. Between them
/// may only be picks and branch updates: a `label` or `reset` means a side
/// branch starts inside the run, and moving or squashing would cut it off.
fn commit_span<'a>(
    lines: &[String],
    ids: impl IntoIterator<Item = &'a str>,
) -> io::Result<std::ops::RangeInclusive<usize>> {
    let missing = || io::Error::other("Selected commits were not found in the rebase plan");
    let positions = ids
        .into_iter()
        .map(|target| {
            lines.iter().position(|line| {
                todo_id(line).is_some_and(|id| id.len() >= 4 && target.starts_with(id))
            })
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(missing)?;
    let start = *positions.iter().min().ok_or_else(missing)?;
    let end = *positions.iter().max().ok_or_else(missing)?;
    require_plain(&lines[start..=end])?;
    Ok(start..=end)
}

/// `commit_span` of the commits to squash, widened to the pick they squash
/// into.
fn squash_span(lines: &[String], ids: &[&str]) -> io::Result<std::ops::RangeInclusive<usize>> {
    let span = commit_span(lines, ids.iter().copied())?;
    let target = (0..*span.start())
        .rev()
        .find(|&index| !skippable(&lines[index]))
        .filter(|&index| matches!(lines[index].split_whitespace().next(), Some("pick" | "p")))
        .ok_or_else(|| {
            io::Error::other(
                "A side branch starts at the commit below the selection; use interactive rebase instead",
            )
        })?;
    require_plain(&lines[target..=*span.end()])?;
    Ok(target..=*span.end())
}

/// Blank lines, comments, and branch updates, which squashes and moves pass
/// over.
fn skippable(line: &str) -> bool {
    let line = line.trim();
    line.is_empty() || line.starts_with('#') || update_ref(line)
}

fn require_plain(lines: &[String]) -> io::Result<()> {
    if lines.iter().all(|line| skippable(line) || editable(line)) {
        Ok(())
    } else {
        Err(io::Error::other(
            "A side branch starts inside the selection; use interactive rebase instead",
        ))
    }
}

/// Recreate the merges after line `end` with `replay_merge` instead of
/// merging again, which would bring back their conflicts.
fn replay_merges_after(lines: &mut [String], end: usize) -> io::Result<()> {
    let replay = helper("--internal-replay-merge")?;
    for line in lines.iter_mut().skip(end + 1) {
        let mut fields = line.split_whitespace();
        if !matches!(fields.next(), Some("merge" | "m"))
            || !matches!(fields.next(), Some("-C" | "-c"))
        {
            continue;
        }
        let Some(merge) = fields.next() else {
            continue;
        };
        let labels: Vec<_> = fields.take_while(|field| !field.starts_with('#')).collect();
        if labels.is_empty() {
            continue;
        }
        *line = format!(
            "exec {replay} {} {}",
            shell_words::quote(merge),
            shell_words::join(labels)
        );
    }
    Ok(())
}

/// Recreate `merge` during a rebase, after a squash or move below it. Those
/// leave every later tree as it was, so when each new parent has its
/// original parent's tree, the merge keeps its own tree, message, and
/// author, and with them any conflict resolution. Otherwise the `merge`
/// line goes back to the top of the todo, and Git merges again.
pub fn replay_merge(merge: &str, labels: &[String]) -> io::Result<()> {
    let path = Path::new(".");
    let tree = |revision: &str| {
        git::text(
            path,
            ["rev-parse", "--verify", &format!("{revision}^{{tree}}")],
        )
    };
    let original: Vec<String> = git::text(
        path,
        ["rev-list", "--parents", "--max-count=1", merge, "--"],
    )?
    .split_whitespace()
    .skip(1)
    .map(str::to_owned)
    .collect();
    let mut parents = vec![commit_id(path, "HEAD")?];
    for label in labels {
        parents.push(
            commit_id(path, &format!("refs/rewritten/{label}"))
                .or_else(|_| commit_id(path, label))?,
        );
    }
    let unchanged = original.len() == parents.len()
        && original
            .iter()
            .zip(&parents)
            .all(|(old, new)| matches!((tree(old), tree(new)), (Ok(old), Ok(new)) if old == new));
    if !unchanged {
        let todo = git::text(
            path,
            ["rev-parse", "--git-path", "rebase-merge/git-rebase-todo"],
        )?;
        let rest = fs::read_to_string(&todo)?;
        let mut line = vec!["merge".to_owned(), "-C".to_owned(), merge.to_owned()];
        line.extend(labels.iter().cloned());
        // Git reads the todo again after an `exec` that changed it.
        fs::write(&todo, format!("{}\n{rest}", line.join(" ")))?;
        return Ok(());
    }
    let identity = git::text(
        path,
        [
            "show",
            "--no-patch",
            "--no-show-signature",
            "--format=%an%x00%ae%x00%ad",
            "--date=raw",
            merge,
        ],
    )?;
    let [name, email, date] = identity.splitn(3, '\0').collect::<Vec<_>>()[..] else {
        return Err(io::Error::other("Could not read the merge's author"));
    };
    let message = git::output(
        path,
        [
            "show",
            "--no-patch",
            "--no-show-signature",
            "--format=%B",
            merge,
        ],
    )?;
    let mut file = tempfile::NamedTempFile::new()?;
    file.write_all(&message)?;
    let mut command = git::command(path);
    command
        .arg("commit-tree")
        .arg(tree(merge)?)
        .env("GIT_AUTHOR_NAME", name)
        .env("GIT_AUTHOR_EMAIL", email)
        .env("GIT_AUTHOR_DATE", date);
    for parent in &parents {
        command.args(["-p", parent]);
    }
    command.arg("-F").arg(file.path());
    let commit = String::from_utf8_lossy(&git::checked(command.output()?)?)
        .trim()
        .to_owned();
    git::output(path, ["checkout", "--quiet", "--detach", &commit])?;
    Ok(())
}

/// `down <other> <ids>` moves the commit `other` (just older than the
/// selection) to after it; `up <other> <ids>` moves `other` (just newer)
/// before it. The todo lists oldest first.
fn move_todos(lines: &mut Vec<String>, spec: &str) -> io::Result<()> {
    let mut words = spec.split_whitespace();
    let direction = words.next();
    let other = words
        .next()
        .ok_or_else(|| io::Error::other("Invalid move request"))?;
    let ids: Vec<_> = words.collect();
    let find = |lines: &[String], target: &str| {
        lines.iter().position(|line| {
            todo_id(line).is_some_and(|id| id.len() >= 4 && target.starts_with(id))
        })
    };
    let missing = || io::Error::other("Selected commits were not found in the rebase plan");
    let positions = ids
        .iter()
        .map(|id| find(lines, id))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(missing)?;
    let (start, end) = (
        *positions.iter().min().ok_or_else(missing)?,
        *positions.iter().max().ok_or_else(missing)?,
    );
    let from = find(lines, other).ok_or_else(missing)?;
    let line = lines.remove(from);
    match direction {
        // `other` sits before the block; put it after the block's end.
        Some("down") if from < start => lines.insert(end, line),
        // `other` sits after the block; put it before the block's start.
        Some("up") if from > end => lines.insert(start, line),
        _ => return Err(io::Error::other("Invalid move request")),
    }
    Ok(())
}

fn editable(line: &str) -> bool {
    matches!(
        line.split_whitespace().next(),
        Some(
            "pick"
                | "p"
                | "reword"
                | "r"
                | "edit"
                | "e"
                | "squash"
                | "s"
                | "fixup"
                | "f"
                | "drop"
                | "d"
        )
    )
}

fn update_ref(line: &str) -> bool {
    let mut fields = line.split_whitespace();
    matches!(fields.next(), Some("update-ref" | "u"))
        && fields
            .next()
            .is_some_and(|name| name.starts_with("refs/heads/"))
}

fn change(line: &mut String, action: &str) {
    if let Some((_, rest)) = line.split_once(' ') {
        let rest = rest.trim_start();
        let rest = rest
            .strip_prefix("-C ")
            .or_else(|| rest.strip_prefix("-c "))
            .unwrap_or(rest);
        *line = format!("{action} {rest}");
    }
}

fn run_editor(terminal: &mut ratatui::DefaultTerminal, lines: &mut Vec<String>) -> io::Result<()> {
    let mut nav = Navigation::default();
    nav.select(0, lines.len());
    loop {
        terminal.draw(|frame| {
            let [body, footer] = Layout::vertical([Constraint::Fill(1), Constraint::Length(2)]).areas(frame.area());
            let items = lines.iter().map(|line| ListItem::new(Line::raw(git::label(line))));
            nav.set_page(body.height);
            frame.render_stateful_widget(
                List::new(items).block(Block::bordered().title("Interactive rebase · Git todo"))
                    .highlight_symbol("› ").highlight_style(Style::new().add_modifier(Modifier::REVERSED)),
                body, &mut nav.state,
            );
            frame.render_widget(Line::styled(" j/k move · J/K reorder · p pick · r reword · e edit · s squash · f fixup · d drop commit/ref update", Color::Cyan), footer);
            frame.render_widget(Line::raw(" Enter start rebase · Esc cancel"), footer.rows().nth(1).unwrap_or_default());
        })?;
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        match key.code {
            KeyCode::Enter => return Ok(()),
            KeyCode::Esc => return Err(io::Error::other("Rebase canceled")),
            _ if control(key, 'c') => return Err(io::Error::other("Rebase canceled")),
            _ => {}
        }
        let index = nav.state.selected().unwrap_or_default();
        if matches!(typed_character(key), Some('J' | 'K')) {
            let other = if typed_character(key) == Some('J') {
                (index + 1..lines.len()).find(|&next| !lines[next].trim().is_empty())
            } else {
                (0..index)
                    .rev()
                    .find(|&next| !lines[next].trim().is_empty())
            };
            if let Some(other) = other
                && let Some(line) = lines.get(index)
                && (editable(line) || update_ref(line))
                && (editable(&lines[other]) || update_ref(&lines[other]))
            {
                lines.swap(index, other);
                nav.select(other, lines.len());
            }
        } else if typed_character(key) == Some('d')
            && lines.get(index).is_some_and(|line| update_ref(line))
        {
            lines.remove(index);
            nav.select(index, lines.len());
        } else if !nav.handle(key, lines.len())
            && let Some(line) = lines.get_mut(index)
            && editable(line)
        {
            let action = match typed_character(key) {
                Some('p') => "pick",
                Some('r') => "reword",
                Some('e') => "edit",
                Some('s') => "squash",
                Some('f') => "fixup",
                Some('d') => "drop",
                _ => continue,
            };
            change(line, action);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn todo(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn squash_and_move_recreate_later_merges_and_refuse_side_branch_starts() {
        let lines = todo(
            "label onto\nreset onto\npick 1111aaaa S1\nlabel side\nreset onto\n\
             pick 2222bbbb B\npick 3333cccc C\nmerge -C 4444dddd side # M\npick 5555eeee D",
        );
        let span = squash_span(&lines, &["3333cccc00"]).unwrap();
        assert_eq!(span, 5..=6);
        let mut edited = lines.clone();
        replay_merges_after(&mut edited, *span.end()).unwrap();
        assert!(edited[7].starts_with("exec "));
        assert!(edited[7].ends_with("--internal-replay-merge 4444dddd side"));
        assert_eq!(edited[8], "pick 5555eeee D");

        // A side branch starting at B: squashing C into B would cut it off.
        let forked = todo("reset onto\npick 2222bbbb B\nlabel fork\npick 3333cccc C");
        assert!(squash_span(&forked, &["3333cccc00"]).is_err());
        assert!(commit_span(&forked, ["2222bbbb00", "3333cccc00"]).is_err());
        // Branch updates in between are fine.
        let stacked = todo("pick 2222bbbb B\nupdate-ref refs/heads/x\npick 3333cccc C");
        assert_eq!(squash_span(&stacked, &["3333cccc00"]).unwrap(), 0..=2);
    }

    #[test]
    fn pending_steps_change_or_move_and_stale_steps_are_refused() {
        let mut lines = todo("pick aaaa1111 A\n# comment\n\npick bbbb2222 B\nexec make");
        change_step(&mut lines, "fixup 1 bbbb2222ffff").unwrap();
        assert_eq!(lines[3], "fixup bbbb2222 B");
        change_step(&mut lines, "up 0 aaaa1111").unwrap();
        assert_eq!(
            (lines[0].as_str(), lines[3].as_str()),
            ("fixup bbbb2222 B", "pick aaaa1111 A")
        );
        assert!(
            change_step(&mut lines, "drop 1 bbbb2222").is_err(),
            "stale id"
        );
        assert!(
            change_step(&mut lines, "drop 2 -").is_err(),
            "exec is not a commit"
        );
        assert!(
            change_step(&mut lines, "up 2 -").is_err(),
            "exec cannot move"
        );
    }
}
