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
        .env_remove("YAAN_REBASE_EXEC");
    track_stack(&mut command)?;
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
    if git::operation(path).is_some() || !git::status(path, true)?.changes.is_empty() {
        return Err(io::Error::other(
            "Finish Git operations and clean the index and worktree before dropping commits",
        ));
    }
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
        .arg("--no-autosquash")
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
        crate::patch::apply_bytes(path, patch, true, true)?;
        git::output(path, ["commit", "--amend", "--no-edit", "--allow-empty"])?;
        if let Some(subject) = subject {
            crate::patch::apply_bytes(path, patch, true, false)?;
            git::commit(path, subject)?;
        }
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

pub fn edit_todo(path: PathBuf) -> io::Result<()> {
    let todo = fs::read_to_string(&path)?;
    let mut lines: Vec<String> = todo.lines().map(str::to_owned).collect();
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
        let mut fields = lines[index].split_whitespace();
        if matches!(fields.next(), Some("pick" | "p"))
            && let Some(id) = fields.next()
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
