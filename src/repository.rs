use std::{
    collections::HashMap,
    env,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
};

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, List, ListItem, Paragraph},
};

use crate::{
    actions::{self, Actions, Operation, Request},
    command_log::Log,
    config::Config,
    conflicts::{self, Conflict},
    control,
    custom::{self, Form},
    files::Files,
    git,
    git_ui::{self, HistoryFilter, Item, Panel, View},
    patch::{self, Patch},
    rebase, typed_character,
};
use git::{DiffSide, Status};

#[derive(Clone, Copy, Default, clap::ValueEnum)]
pub enum ScreenMode {
    #[default]
    Normal,
    Half,
    Full,
}

impl ScreenMode {
    fn cycle(self, forward: bool) -> Self {
        match (self, forward) {
            (Self::Normal, true) | (Self::Full, false) => Self::Half,
            (Self::Half, true) | (Self::Normal, false) => Self::Full,
            (Self::Half, false) | (Self::Full, true) => Self::Normal,
        }
    }

    fn layout(self, size: Rect) -> Layout {
        let detail = match self {
            Self::Normal => {
                if size.width >= 90 {
                    60
                } else {
                    50
                }
            }
            Self::Half => 75,
            Self::Full => 100,
        };
        let constraints = [
            Constraint::Percentage(100 - detail),
            Constraint::Percentage(detail),
        ];
        if size.width >= 90 {
            Layout::horizontal(constraints)
        } else {
            Layout::vertical(constraints)
        }
    }
}

pub struct Repository {
    root: PathBuf,
    config: Rc<Config>,
    screen: ScreenMode,
    active_operation: Option<git::Operation>,
    status: Option<Status>,
    files: Files,
    history: String,
    side: DiffSide,
    diff_options: git::DiffOptions,
    diff: Vec<String>,
    offset: usize,
    page: usize,
    commit_form: Option<crate::commit_form::Form>,
    shell_input: Option<(String, Option<usize>)>,
    shell_history: Vec<String>,
    message: Option<(String, Color)>,
    patch: Option<Patch>,
    conflict: Option<Conflict>,
    patch_commit: Option<String>,
    historical_selection: Option<Vec<u8>>,
    panel: Option<Panel>,
    parent_panels: Vec<Panel>,
    panel_selections: HashMap<View, String>,
    actions: Option<Actions>,
    custom: Option<Form>,
    custom_output: Option<(String, String, u16)>,
    command_log: Log,
    foreground: Option<(Command, String)>,
    forward_after_fetch: bool,
    foreground_commit: Option<crate::commit_form::Form>,
    history_filter: Option<HistoryFilter>,
    undo: Option<crate::undo::History>,
    cherry_queue: Vec<String>,
    rebase_base: Option<String>,
}

impl Repository {
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn reload_config(&mut self, base: &Rc<Config>, switching: bool) -> bool {
        let next = match base.for_repository(&self.root) {
            Ok(Some(config)) => Rc::new(config),
            Ok(None) => Rc::clone(base),
            Err(error) => {
                if switching {
                    self.set_config(Rc::clone(base));
                }
                self.config_error(error);
                return false;
            }
        };
        if *next != *self.config {
            self.set_config(next);
        }
        true
    }

    pub fn background_error(&mut self, error: io::Error) {
        if self.message.is_none() {
            self.message = Some((error.to_string(), Color::Yellow));
        }
    }

    pub fn config_error(&mut self, error: io::Error) {
        self.message = Some((format!("Config reload: {error}"), Color::Yellow));
    }

    pub fn set_config(&mut self, config: Rc<Config>) {
        if self.config.diff_options != config.diff_options {
            self.diff_options = config.diff_options;
        }
        for panel in self.parent_panels.iter_mut().chain(self.panel.iter_mut()) {
            panel.set_config(Rc::clone(&config), self.diff_options);
        }
        if self.config.show_file_tree != config.show_file_tree {
            self.files.tree = config.show_file_tree;
            self.files.clear_range();
            self.rebuild_files();
        }
        self.config = config;
    }

    pub fn new(
        root: PathBuf,
        view: Option<View>,
        history_filter: Option<PathBuf>,
        config: Rc<Config>,
        screen: ScreenMode,
    ) -> Self {
        let (config, config_error) = match config.for_repository(&root) {
            Ok(Some(local)) => (Rc::new(local), None),
            Ok(None) => (config, None),
            Err(error) => (config, Some(error)),
        };
        let mut repository = Self {
            root,
            diff_options: config.diff_options,
            files: Files::new(config.show_file_tree),
            config,
            screen,
            active_operation: None,
            status: None,
            history: String::new(),
            side: DiffSide::Unstaged,
            diff: Vec::new(),
            offset: 0,
            page: 1,
            commit_form: None,
            shell_input: None,
            shell_history: Vec::new(),
            message: None,
            patch: None,
            conflict: None,
            patch_commit: None,
            historical_selection: None,
            panel: None,
            parent_panels: Vec::new(),
            panel_selections: HashMap::new(),
            actions: None,
            custom: None,
            custom_output: None,
            command_log: Log::default(),
            foreground: None,
            forward_after_fetch: false,
            foreground_commit: None,
            history_filter: history_filter.map(HistoryFilter::Path),
            undo: None,
            cherry_queue: Vec::new(),
            rebase_base: None,
        };
        repository.refresh();
        if let Some(view) = view {
            repository.open_panel(view);
        }
        if let Some(error) = config_error {
            repository.config_error(error);
        }
        repository
    }

    fn selected(&self) -> Option<&git::Change> {
        self.status
            .as_ref()?
            .changes
            .get(self.files.selected()?.change?)
    }

    fn refresh(&mut self) {
        let previous_operation = self.active_operation;
        let had_conflicts = self
            .status
            .as_ref()
            .is_some_and(|status| status.changes.iter().any(git::Change::conflicted));
        let selected_conflict = self.selected().is_some_and(git::Change::conflicted);
        let path = self.selected().map(|change| change.path.clone());
        let previous = self
            .files
            .selected()
            .and_then(|row| row.change)
            .unwrap_or_default();
        match git::status(&self.root, true) {
            Ok(status) => {
                let index = path
                    .as_ref()
                    .and_then(|path| status.changes.iter().position(|file| &file.path == path))
                    .unwrap_or(previous);
                let next_conflict = if selected_conflict
                    && !status
                        .changes
                        .get(index)
                        .is_some_and(git::Change::conflicted)
                    && let Some((next, _)) = status
                        .changes
                        .iter()
                        .enumerate()
                        .skip(index)
                        .chain(status.changes.iter().enumerate().take(index))
                        .find(|(_, change)| change.conflicted())
                {
                    Some(status.changes[next].path.as_path())
                } else {
                    None
                };
                self.files.rebuild(&status.changes, next_conflict);
                self.history = if status.has_head {
                    git::history(&self.root)
                        .unwrap_or_else(|error| format!("Cannot read history: {error}"))
                } else {
                    "No commits yet".into()
                };
                self.status = Some(status);
                self.active_operation = git::operation(&self.root);
            }
            Err(error) => {
                self.status = None;
                self.active_operation = None;
                self.files.rebuild(&[], None);
                self.history.clear();
                self.message = Some((format!("Cannot read repository: {error}"), Color::Red));
            }
        }
        if self.selected().map(|change| change.path.as_path()) != path.as_deref()
            || (selected_conflict && !self.selected().is_some_and(git::Change::conflicted))
        {
            self.choose_diff_side();
        }
        self.show_diff();
        if let Some(panel) = &mut self.panel {
            panel.refresh(&self.root, self.history_filter.as_ref());
        }
        if had_conflicts
            && let Some(operation) = self.active_operation
            && Some(operation) == previous_operation
            && self
                .status
                .as_ref()
                .is_some_and(|status| !status.changes.iter().any(git::Change::conflicted))
            && self.actions.is_none()
        {
            self.actions = Actions::continue_after_conflicts(operation, Rc::clone(&self.config));
        }
    }

    pub fn paste(&mut self, text: &str) {
        if self.command_log.visible
            || self.running_command()
            || self.custom_output.is_some()
            || self.conflict.is_some()
        {
            return;
        }
        if let Some(form) = &mut self.custom {
            form.paste(text);
        } else if let Some(actions) = &mut self.actions {
            actions.paste(text);
        } else if let Some((input, cursor)) = &mut self.shell_input {
            *cursor = None;
            crate::append_paste(input, text);
        } else if let Some(form) = &mut self.commit_form {
            form.paste(text);
        } else if let Some(panel) = &mut self.panel {
            panel.paste(&self.root, text);
        }
    }

    fn open_panel(&mut self, view: View) {
        self.message = None;
        if let Some(panel) = self.panel.take() {
            self.remember_selection(&panel);
        }
        for panel in std::mem::take(&mut self.parent_panels) {
            self.remember_selection(&panel);
        }
        self.panel = Some(Panel::new(
            &self.root,
            view,
            self.history_filter.as_ref(),
            Rc::clone(&self.config),
            self.diff_options,
        ));
    }

    fn remember_selection(&mut self, panel: &Panel) {
        if let Some(item) = panel.selected() {
            self.panel_selections.insert(panel.view, item.id.clone());
        } else {
            self.panel_selections.remove(&panel.view);
        }
    }

    fn open_menu(&mut self) {
        self.actions = Some(match &self.panel {
            Some(panel) => Actions::new(
                Some(panel.view),
                panel.selected().cloned(),
                Rc::clone(&self.config),
            )
            .with_commits(panel.selected_commits()),
            None => Actions::new(
                None,
                self.selected().and_then(|change| Item::file(&change.path)),
                Rc::clone(&self.config),
            ),
        });
    }

    fn open_child_panel(&mut self, panel: Panel) {
        self.parent_panels.extend(self.panel.replace(panel));
    }

    fn open_scoped_panel(&mut self, view: View) {
        if let Some(panel) = self
            .panel
            .as_ref()
            .and_then(|panel| panel.scoped(&self.root, view, self.history_filter.as_ref()))
        {
            self.open_child_panel(panel);
        }
    }

    fn open_history_filter(&mut self) {
        let selected_author = self.panel.as_ref().is_some_and(|panel| {
            matches!(panel.view, View::Commits | View::SubCommits | View::Reflog)
                && panel.selected().is_some()
        });
        let target = match &self.panel {
            Some(panel) if panel.view == View::CommitFiles || selected_author => {
                panel.selected().cloned()
            }
            None => self.selected().and_then(|change| Item::file(&change.path)),
            _ => None,
        };
        self.actions = Some(Actions::history_filter(
            target,
            selected_author,
            self.history_filter.is_some(),
            Rc::clone(&self.config),
        ));
    }

    fn set_history_filter(&mut self, filter: HistoryFilter) {
        self.history_filter = Some(filter);
        self.open_panel(View::Commits);
    }

    pub fn take_foreground(&mut self) -> Option<(Command, String)> {
        self.foreground.take()
    }

    pub fn finish_foreground(&mut self, result: io::Result<()>, success: &str) {
        if let Some(mut form) = self.foreground_commit.take() {
            self.finish_commit(&mut form, result);
            return;
        }
        let forward = std::mem::take(&mut self.forward_after_fetch);
        let result = if forward {
            result.and_then(|()| self.auto_forward_branches())
        } else {
            result
        };
        self.finish(result, success);
    }

    fn auto_forward_branches(&mut self) -> io::Result<()> {
        use crate::config::AutoForwardBranches;
        let only = match self.config.auto_forward_branches {
            AutoForwardBranches::None => return Ok(()),
            AutoForwardBranches::OnlyMain => Some(self.config.main_branches.as_slice()),
            AutoForwardBranches::All => None,
        };
        if let Some(mut command) = git::auto_forward_branches(&self.root, only)? {
            self.command_log
                .run_git(&mut command, "Auto-forward branches")?;
        }
        Ok(())
    }

    pub fn finish_background_fetch(&mut self) {
        if let Err(error) = self.auto_forward_branches() {
            self.background_error(error);
        }
        self.refresh_if_idle();
    }

    pub fn editing(&self) -> bool {
        self.custom.as_ref().is_some_and(Form::editing)
            || self.commit_form.is_some()
            || self.shell_input.is_some()
            || self.actions.as_ref().is_some_and(Actions::editing)
            || self.panel.as_ref().is_some_and(Panel::editing)
    }

    pub fn running_command(&self) -> bool {
        self.command_log.running()
    }

    pub fn tick_command_log(&mut self) {
        if let Some(completion) = self.command_log.tick() {
            self.custom_output = completion.popup.map(|(title, text)| (title, text, 0));
            self.finish(completion.result, "Custom command finished");
            if completion.check_for_conflicts
                && self
                    .status
                    .as_ref()
                    .is_some_and(|status| status.changes.iter().any(git::Change::conflicted))
            {
                self.panel = None;
                self.parent_panels.clear();
                self.command_log.visible = false;
                self.message = Some((
                    "Resolve merge conflicts in the changed files panel".into(),
                    Color::Yellow,
                ));
            }
        }
    }

    pub fn cancel_command(&mut self) {
        self.command_log.cancel();
    }

    pub fn refresh_if_idle(&mut self) {
        if !self.running_command()
            && self.commit_form.is_none()
            && self.shell_input.is_none()
            && self.actions.is_none()
            && self.patch.is_none()
            && self.conflict.is_none()
            && self.custom.is_none()
        {
            let offset = self.offset;
            self.refresh();
            self.offset = offset;
        }
    }

    fn activate(&mut self, view: View, item: Item) {
        match view {
            View::Branches if item.head => {}
            View::Branches | View::RemoteBranches => {
                let args = if item.id.starts_with("refs/remotes/") {
                    vec!["switch", "--track", "--", &item.name]
                } else {
                    vec!["switch", "--", &item.name]
                };
                let result = self
                    .command_log
                    .run_git(
                        git::command(&self.root)
                            .args(args)
                            .env("GIT_TERMINAL_PROMPT", "0"),
                        "Switch branch",
                    )
                    .map(|_| ());
                self.finish(result, "Switched branch");
            }
            View::Worktrees => {
                let path = PathBuf::from(&item.id);
                match git::worktree(&path) {
                    Ok(Some(root)) if root == path => {
                        self.root = root;
                        self.undo = None;
                        self.cherry_queue.clear();
                        self.rebase_base = None;
                        self.history_filter = None;
                        self.status = None;
                        self.files = Files::new(self.files.tree);
                        self.active_operation = None;
                        self.panel = None;
                        self.parent_panels.clear();
                        self.panel_selections.clear();
                        self.message = None;
                        self.refresh();
                    }
                    Ok(_) => {
                        self.message =
                            Some(("Worktree directory is unavailable".into(), Color::Yellow))
                    }
                    Err(error) => self.message = Some((error.to_string(), Color::Red)),
                }
            }
            View::Commits | View::SubCommits | View::Reflog | View::Tags | View::Stash => {
                if let Some(panel) = &self.panel
                    && let Some(files) = panel.files(
                        &self.root,
                        self.history_filter.as_ref().and_then(HistoryFilter::path),
                    )
                {
                    self.open_child_panel(files);
                }
            }
            View::Remotes => self.open_scoped_panel(View::RemoteBranches),
            _ => self.open_menu(),
        }
    }

    fn run_action(&mut self, request: Request) {
        let result = self.execute_action(&request);
        match result {
            Ok(Some(text)) if !text.is_empty() => {
                self.message = Some((text, Color::Green));
                self.refresh();
            }
            Ok(_)
                if self.foreground.is_some()
                    || self.custom.is_some()
                    || self.actions.is_some()
                    || self.commit_form.is_some() => {}
            Ok(_) => self.finish(Ok(()), &request.label),
            Err(error) => self.finish(Err(error), &request.label),
        }
    }

    fn execute_action(&mut self, request: &Request) -> io::Result<Option<String>> {
        let target = request.target.as_ref();
        match request.operation {
            Operation::FilterHistory => {
                let path = if request.value.is_empty() {
                    target
                        .map(|item| item.id.as_str())
                        .ok_or_else(|| io::Error::other("Enter a path or select a file"))?
                } else {
                    request.value.as_str()
                };
                let path = PathBuf::from(path);
                if path.is_absolute()
                    || path
                        .components()
                        .any(|component| component == std::path::Component::ParentDir)
                {
                    return Err(io::Error::other(
                        "Enter a path within the current repository",
                    ));
                }
                self.set_history_filter(HistoryFilter::Path(path));
            }
            Operation::FilterAuthor { selected } => {
                let pattern = if selected {
                    let id = &target
                        .ok_or_else(|| io::Error::other("Select a commit"))?
                        .id;
                    git::text(
                        &self.root,
                        [
                            "show",
                            "--no-patch",
                            "--no-show-signature",
                            "--format=%an <%ae>",
                            id,
                            "--",
                        ],
                    )?
                } else {
                    request.value.trim().to_owned()
                };
                if pattern.is_empty() {
                    return Err(io::Error::other(
                        "Enter an author name, email, or Git pattern",
                    ));
                }
                self.set_history_filter(HistoryFilter::Author {
                    pattern,
                    literal: selected,
                });
            }
            Operation::ClearHistoryFilter => {
                self.history_filter = None;
            }
            Operation::ContinueAfterConflicts(operation) => {
                let (command, _) = operation
                    .continuation()
                    .ok_or_else(|| io::Error::other("This operation has no continuation"))?;
                if git::operation(&self.root) != Some(operation) {
                    return Err(io::Error::other(
                        "The Git operation changed; refresh and review it",
                    ));
                }
                if git::status(&self.root, true)?
                    .changes
                    .iter()
                    .any(git::Change::conflicted)
                {
                    return Err(io::Error::other(
                        "Resolve the remaining conflicts before continuing",
                    ));
                }
                let output = self.command_log.run_git(
                    git::command(&self.root)
                        .args([command, "--continue"])
                        .env("GIT_EDITOR", "true"),
                    &request.label,
                )?;
                return Ok(Some(String::from_utf8_lossy(&output).trim().to_owned()));
            }
            Operation::Git(tokens) => {
                let args = request.args(tokens)?;
                if (tokens.starts_with(&["worktree", "remove"])
                    || tokens.starts_with(&["worktree", "move"]))
                    && target.is_some_and(|item| self.root == std::path::Path::new(&item.id))
                {
                    return Err(io::Error::other(
                        "Switch away from the worktree before moving or removing it",
                    ));
                }
                let mut command = if tokens.contains(&"$ref")
                    && matches!(
                        tokens[0],
                        "restore" | "checkout" | "clean" | "mergetool" | "submodule"
                    ) {
                    git::literal_command(&self.root)
                } else {
                    git::command(&self.root)
                };
                command.args(args).env("GIT_EDITOR", "true");
                if tokens[0] == "pull" {
                    command.env("GIT_SEQUENCE_EDITOR", "true");
                }
                if matches!(
                    tokens[0],
                    "fetch" | "pull" | "push" | "mergetool" | "submodule"
                ) {
                    self.forward_after_fetch = tokens[0] == "fetch";
                    self.foreground = Some((command, request.label.clone()));
                    return Ok(None);
                }
                let output = self.command_log.run_git(&mut command, &request.label)?;
                let output = String::from_utf8_lossy(&output).trim().to_owned();
                return Ok(Some(output));
            }
            Operation::Push => {
                let branch = rebase::branch(&self.root)?;
                if let Some((destination, command)) = git::upstream_push_lease(&self.root, &branch)?
                {
                    if self.config.disable_force_pushing {
                        return Err(io::Error::other(
                            "Force pushing is disabled by git.disableForcePushing",
                        ));
                    }
                    self.actions = Some(Actions::force_push(
                        destination,
                        command,
                        Rc::clone(&self.config),
                    ));
                    return Ok(None);
                }
                let command = git::push_upstream_command(&self.root, &branch, true)?;
                self.foreground = Some((command, request.label.clone()));
            }
            Operation::PushSetUpstream | Operation::PullSetUpstream => {
                let branch = rebase::branch(&self.root)?;
                let words: Vec<_> = request.value.split_whitespace().collect();
                let [remote, destination] = words.as_slice() else {
                    return Err(io::Error::other(
                        "Enter a remote and branch, e.g. origin main",
                    ));
                };
                let reference = format!("refs/heads/{destination}");
                git::output(&self.root, ["check-ref-format", &reference])?;
                git::output(&self.root, ["remote", "get-url", "--", remote])
                    .map_err(|_| io::Error::other("Select a configured remote"))?;
                let mut command = git::command(&self.root);
                if matches!(request.operation, Operation::PushSetUpstream) {
                    let refspec = format!("refs/heads/{branch}:{reference}");
                    command.args([
                        "push",
                        "--no-force",
                        "--no-mirror",
                        "--set-upstream",
                        "--",
                        remote,
                        &refspec,
                    ]);
                } else {
                    command
                        .args([
                            "pull",
                            "--no-edit",
                            "--set-upstream",
                            "--",
                            remote,
                            &reference,
                        ])
                        .env("GIT_EDITOR", "true")
                        .env("GIT_SEQUENCE_EDITOR", "true");
                }
                self.foreground = Some((command, request.label.clone()));
            }
            Operation::InteractiveRebase => {
                let base = if request.value.is_empty() {
                    target
                        .map(|item| item.id.as_str())
                        .ok_or_else(|| io::Error::other("Select a base revision"))?
                } else {
                    request.value.trim()
                };
                let label = "Rebase command finished";
                self.foreground = Some((rebase::interactive(&self.root, base)?, label.into()));
            }
            Operation::SimpleRebase => {
                let onto = target.ok_or_else(|| io::Error::other("Select a destination branch"))?;
                let mut command = match &self.rebase_base {
                    Some(base) => {
                        if !git::is_ancestor(&self.root, base, "HEAD")? {
                            return Err(io::Error::other(
                                "Marked base is not an ancestor of the current branch",
                            ));
                        }
                        rebase::simple(&self.root, base, Some(&onto.id))?
                    }
                    None => rebase::simple(&self.root, &onto.id, None)?,
                };
                self.command_log.run_git(&mut command, &request.label)?;
                self.rebase_base = None;
            }
            Operation::SplitStack => {
                git::split_stacked_branch(&self.root, &request.value)?;
            }
            Operation::CreateFixup => {
                let target = target.ok_or_else(|| io::Error::other("Select a commit"))?;
                let plan = rebase::stack_fixup(&self.root, &target.id, &self.config)?;
                self.command_log.run_git(
                    git::command(&self.root).args(["commit", "--fixup", &target.id]),
                    &request.label,
                )?;
                if let Some(mut command) = plan {
                    let fixup = rebase::commit_id(&self.root, "HEAD")?;
                    command.env("YAAN_REBASE_FIXUP_COMMIT", fixup);
                    self.command_log
                        .run_git(&mut command, "Place fixup in branch stack")
                        .map_err(|error| {
                            io::Error::other(format!(
                                "Fixup commit created; stack placement did not finish:\n{error}"
                            ))
                        })?;
                }
            }
            Operation::RebaseEdit(action) => {
                let id = target
                    .map(|item| item.id.as_str())
                    .ok_or_else(|| io::Error::other("Select a commit"))?;
                rebase::edit_commit(&self.root, id, action, request.value.trim())?;
            }
            Operation::DropCommits => {
                let mut command = rebase::drop_commits(&self.root, &request.commits)?;
                self.command_log.run_git(&mut command, &request.label)?;
            }
            Operation::RevertCommits => {
                if request.commits.is_empty() {
                    return Err(io::Error::other("Select at least one commit"));
                }
                let mut command = git::command(&self.root);
                command
                    .args(["revert", "--no-edit", "--"])
                    .args(&request.commits)
                    .env("GIT_EDITOR", "true");
                self.command_log.run_git(&mut command, &request.label)?;
            }
            Operation::RestoreHead => self.undo(false)?,
            Operation::RedoHead => self.undo(true)?,
            Operation::GithubPr => {
                let branch = target
                    .map(|item| item.name.as_str())
                    .ok_or_else(|| io::Error::other("Select a local branch"))?;
                let mut command = Command::new("gh");
                command.current_dir(&self.root);
                command.args(["pr", "view", "--web", "--", branch]);
                self.foreground = Some((command, request.label.clone()));
            }
            Operation::CreatePullRequest { targeted } => {
                let branch = target.ok_or_else(|| io::Error::other("Select a local branch"))?;
                let target = if targeted {
                    let mut words = request.value.split_whitespace();
                    let (Some(remote), Some(branch), None) =
                        (words.next(), words.next(), words.next())
                    else {
                        return Err(io::Error::other(
                            "Enter a remote and branch, e.g. upstream main",
                        ));
                    };
                    Some((remote, branch))
                } else {
                    None
                };
                let url =
                    crate::hosting::review_url(&self.root, &self.config, &branch.name, target)?;
                self.foreground = Some((
                    self.config.open_link(&self.root, &url),
                    request.label.clone(),
                ));
            }
            Operation::OpenCommitInBrowser => {
                let commit = target.ok_or_else(|| io::Error::other("Select a commit"))?;
                let url = crate::hosting::commit_url(&self.root, &self.config, &commit.id)?;
                self.foreground = Some((
                    self.config.open_link(&self.root, &url),
                    request.label.clone(),
                ));
            }
            Operation::BranchDivergence { upstream } => {
                let branch = target.ok_or_else(|| io::Error::other("Select a local branch"))?;
                let other = if upstream {
                    git::text(
                        &self.root,
                        [
                            "rev-parse",
                            "--symbolic-full-name",
                            "--verify",
                            &format!("{}@{{upstream}}", branch.name),
                        ],
                    )
                    .map_err(|_| {
                        io::Error::other("Configure and fetch the branch's upstream first")
                    })?
                } else {
                    let mut closest = None;
                    for reference in custom::main_refs(&self.root, &self.config) {
                        if reference == branch.id {
                            continue;
                        }
                        if let Ok(base) =
                            git::text(&self.root, ["merge-base", &branch.id, &reference])
                        {
                            let distance = git::text(
                                &self.root,
                                [
                                    "rev-list",
                                    "--count",
                                    &format!("{base}..{}", branch.id),
                                    "--",
                                ],
                            )?
                            .parse::<usize>()
                            .map_err(io::Error::other)?;
                            if closest.as_ref().is_none_or(|(best, _)| distance < *best) {
                                closest = Some((distance, reference));
                            }
                        }
                    }
                    closest.map(|(_, reference)| reference).ok_or_else(|| {
                        io::Error::other("Could not determine a configured base branch")
                    })?
                };
                let panel = self
                    .panel
                    .as_ref()
                    .ok_or_else(|| io::Error::other("Open branches first"))?;
                self.open_child_panel(panel.divergence(&self.root, branch.id.clone(), other)?);
            }
            Operation::CommitEditor => {
                let mut command = git::command(&self.root);
                command.arg("commit");
                self.foreground = Some((command, request.label.clone()));
            }
            Operation::CommitWithoutHooks => self.open_commit_form(true)?,
            Operation::AddCoAuthor => {
                self.commit_form
                    .as_mut()
                    .ok_or_else(|| io::Error::other("Open the commit form first"))?
                    .add_coauthor(&self.root, &request.value)?;
                self.message = None;
            }
            Operation::PasteCommitMessage => {
                let mut command = if let Some(script) = &self.config.read_from_clipboard {
                    crate::custom::shell(&self.root, script)
                } else if cfg!(target_os = "macos") {
                    Command::new("pbpaste")
                } else {
                    let mut command = Command::new("wl-paste");
                    command.arg("--no-newline");
                    command
                };
                let message = git::checked(command.output()?)?;
                let message = String::from_utf8(message).map_err(io::Error::other)?;
                if message.trim().is_empty() {
                    return Err(io::Error::other("The clipboard is empty"));
                }
                self.commit_form
                    .as_mut()
                    .ok_or_else(|| io::Error::other("Open the commit form first"))?
                    .replace_message(&message);
                self.message = None;
            }
            Operation::CopyCommit(format) => {
                let commit = target.ok_or_else(|| io::Error::other("Select a commit"))?;
                let text = git::text(
                    &self.root,
                    [
                        "show",
                        "-s",
                        &format!("--format={format}"),
                        &commit.id,
                        "--",
                    ],
                )?;
                self.copy_to_clipboard(&text)?;
            }
            Operation::Copy => {
                let selected = target.ok_or_else(|| io::Error::other("Nothing selected"))?;
                self.copy_to_clipboard(&selected.id)?;
            }
            Operation::Shell => {
                let mut command = Command::new(env::var_os("SHELL").unwrap_or_else(|| "sh".into()));
                command.current_dir(&self.root).args(["-c", &request.value]);
                self.foreground = Some((command, "Shell command finished".into()));
            }
            Operation::Custom(index) => {
                if self.config.custom_commands[index].imported.is_some() {
                    self.open_custom(index, target)?;
                    return Ok(None);
                }
                let mut argv = self.config.custom_commands[index].argv.iter();
                let program = argv
                    .next()
                    .ok_or_else(|| io::Error::other("No command configured"))?;
                let mut command = Command::new(program);
                command.current_dir(&self.root);
                for arg in argv {
                    match arg.as_str() {
                        "$repo" => {
                            command.arg(&self.root);
                        }
                        "$branch" => {
                            command.arg(rebase::branch(&self.root)?);
                        }
                        "$item" => {
                            command.arg(
                                target
                                    .ok_or_else(|| {
                                        io::Error::other(
                                            "Select an item before running the command",
                                        )
                                    })?
                                    .id
                                    .as_str(),
                            );
                        }
                        _ => {
                            command.arg(arg);
                        }
                    }
                }
                self.foreground = Some((command, request.label.clone()));
            }
            Operation::RenameStash => {
                let reference = &target.ok_or_else(|| io::Error::other("Select a stash"))?.id;
                let index = reference
                    .strip_prefix("stash@{")
                    .and_then(|value| value.strip_suffix('}'))
                    .and_then(|value| value.parse::<u32>().ok())
                    .and_then(|value| value.checked_add(1))
                    .ok_or_else(|| io::Error::other("Unrecognized stash reference"))?;
                let id = rebase::commit_id(&self.root, reference)?;
                git::output(
                    &self.root,
                    ["stash", "store", "-m", request.value.trim(), &id],
                )?;
                let old = format!("stash@{{{index}}}");
                if rebase::commit_id(&self.root, &old).ok().as_deref() != Some(&id) {
                    return Err(io::Error::other(
                        "Renamed copy saved, but the original stash moved and was retained",
                    ));
                }
                git::output(&self.root, ["stash", "drop", &old])?;
            }
            Operation::ApplyHistorical { reverse } => {
                let selection = self
                    .historical_selection
                    .take()
                    .ok_or_else(|| io::Error::other("No historical patch selected"))?;
                patch::apply_bytes(&self.root, &selection, false, reverse)?;
            }
            Operation::RewriteHistorical { split } => {
                let selection = self
                    .historical_selection
                    .take()
                    .ok_or_else(|| io::Error::other("No historical patch selected"))?;
                let revision = self
                    .patch_commit
                    .as_deref()
                    .ok_or_else(|| io::Error::other("No commit selected"))?;
                let result = rebase::remove_or_split_patch(
                    &self.root,
                    revision,
                    &selection,
                    split.then(|| request.value.trim()),
                );
                self.patch = None;
                self.patch_commit = None;
                self.panel = self.parent_panels.pop();
                result?;
            }
            Operation::CherryQueue => {
                if self.cherry_queue.is_empty() {
                    return Err(io::Error::other(
                        "Queue commits with C in the commit graph first",
                    ));
                }
                let mut argv = vec!["cherry-pick", "--"];
                argv.extend(self.cherry_queue.iter().map(String::as_str));
                let result = git::output(&self.root, argv).map(|_| ());
                if result.is_ok() || git::operation(&self.root) == Some(git::Operation::CherryPick)
                {
                    self.cherry_queue.clear();
                }
                result?;
            }
            Operation::RebaseFromMark => {
                let mark = self
                    .rebase_base
                    .as_deref()
                    .ok_or_else(|| io::Error::other("Mark a base commit first"))?;
                let onto = target.ok_or_else(|| io::Error::other("Select a destination branch"))?;
                git::output(&self.root, ["merge-base", "--is-ancestor", mark, "HEAD"]).map_err(
                    |_| io::Error::other("Marked base is not an ancestor of the current branch"),
                )?;
                self.foreground = Some((
                    rebase::interactive_onto(&self.root, mark, Some(&onto.id))?,
                    "Rebase command finished".into(),
                ));
            }
        }
        Ok(None)
    }

    fn open_custom(&mut self, index: usize, target: Option<&Item>) -> io::Result<()> {
        let view = self.panel.as_ref().map(|panel| panel.view);
        let values = self.custom_context();
        self.custom = Some(Form::new(
            Rc::clone(&self.config),
            index,
            &self.root,
            view,
            target,
            values,
        )?);
        self.message = None;
        Ok(())
    }

    fn custom_context(&self) -> custom::Values {
        let mut values = custom::checked_out_context(&self.root);
        values.insert("SelectedPath".into(), "".into());
        values.insert("SelectedCommitFilePath".into(), "".into());
        if let Some(change) = self.selected()
            && let Some(file) = Item::file(&change.path)
        {
            values.extend(custom::selected_context(
                &self.root,
                None,
                &file,
                Some(change),
                None,
            ));
        }
        let panels = self.panel.iter().chain(self.parent_panels.iter().rev());
        let primary_history = panels
            .clone()
            .find(|panel| matches!(panel.view, View::Reflog | View::SubCommits))
            .map_or(View::Commits, |panel| panel.view);
        let history_filter = self.history_filter.as_ref();
        let mut main_refs = None;
        let mut remote = None;
        for view in [
            View::Branches,
            View::Commits,
            View::Reflog,
            View::Tags,
            View::Stash,
            View::Worktrees,
            View::Remotes,
            View::RemoteBranches,
            View::Submodules,
            View::CommitFiles,
            View::SubCommits,
        ] {
            let panel = panels.clone().find(|panel| panel.view == view);
            let remembered = self.panel_selections.get(&view);
            let mut candidates = Vec::new();
            if panel.is_none() || view == View::Branches {
                if matches!(view, View::CommitFiles | View::SubCommits)
                    || (view == View::RemoteBranches && remote.is_none())
                {
                    continue;
                }
                candidates = git_ui::load(
                    &self.root,
                    view,
                    history_filter,
                    if remembered.is_some() { 250 } else { 1 },
                    &self.config,
                    remote.as_deref(),
                )
                .unwrap_or_default();
            }
            let selection = match panel {
                Some(panel) => panel.selected(),
                None => candidates
                    .iter()
                    .find(|item| Some(&item.id) == remembered)
                    .or_else(|| {
                        if view == View::Branches {
                            candidates.iter().find(|item| item.head)
                        } else {
                            None
                        }
                    })
                    .or_else(|| candidates.first()),
            };
            let Some(item) = selection else { continue };
            if view == View::Remotes {
                remote = Some(item.name.clone());
            }
            if view == View::Branches
                && item.id.starts_with("refs/remotes/")
                && let Some(local) = candidates.iter().find(|candidate| candidate.head)
            {
                values.extend(custom::selected_context(
                    &self.root,
                    Some(view),
                    local,
                    None,
                    None,
                ));
            }
            let status = matches!(view, View::Commits | View::SubCommits).then(|| {
                let scope = panel.and_then(Panel::scope).unwrap_or("HEAD");
                let refs =
                    main_refs.get_or_insert_with(|| custom::main_refs(&self.root, &self.config));
                custom::commit_status(&self.root, item, scope, refs)
            });
            let mut context = custom::selected_context(&self.root, Some(view), item, None, status);
            if view != primary_history {
                context.remove("SelectedCommit");
            } else {
                let (from, to) = panel
                    .and_then(Panel::commit_range)
                    .unwrap_or((&item.id, &item.id));
                context.insert(
                    "SelectedCommitRange".into(),
                    HashMap::from([("From".to_owned(), from), ("To".to_owned(), to)]).into(),
                );
            }
            if self.panel.as_ref().is_none_or(|active| active.view != view) {
                context.remove("SelectedPath");
            }
            values.extend(context);
        }
        values
    }

    fn custom_key(&mut self, key: KeyEvent) -> bool {
        if self.editing() || self.patch.is_some() || self.actions.is_some() {
            return false;
        }
        let view = self.panel.as_ref().map(|panel| panel.view);
        let target = if let Some(panel) = &self.panel {
            panel.selected().cloned()
        } else {
            self.selected().and_then(|change| Item::file(&change.path))
        };
        let index = self
            .config
            .custom_commands
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, command)| {
                (!command.grouped
                    && command
                        .imported
                        .as_ref()
                        .is_some_and(|command| command.bound(key))
                    && self.config.custom_matches(index, view, target.as_ref()))
                .then_some(index)
            });
        if let Some(index) = index
            && let Err(error) = self.open_custom(index, target.as_ref())
        {
            self.finish(Err(error), "");
        }
        index.is_some()
    }

    fn undo(&mut self, redo: bool) -> io::Result<()> {
        crate::undo::History::run(&mut self.undo, &self.root, &mut self.command_log, redo)
    }

    fn show_diff(&mut self) {
        let diff = self.files.selected().map(|row| match self.selected() {
            Some(change) => git::diff(&self.root, change, self.side, self.diff_options),
            None => git::directory_diff(&self.root, &row.path, self.side, self.diff_options),
        });
        self.diff = match diff {
            Some(Ok(diff)) if diff.is_empty() => vec!["No changes on this side".into()],
            Some(Ok(diff)) => diff.lines().map(str::to_owned).collect(),
            Some(Err(error)) => format!("Cannot read diff: {error}")
                .lines()
                .map(git::label)
                .collect(),
            None => Vec::new(),
        };
        self.offset = 0;
    }

    fn choose_diff_side(&mut self) {
        let only_staged = if let Some(change) = self.selected() {
            change.has_staged() && change.working == '.'
        } else if let Some(row) = self.files.selected() {
            self.status.as_ref().is_some_and(|status| {
                status
                    .changes
                    .iter()
                    .filter(|change| change.path.starts_with(&row.path))
                    .all(|change| change.has_staged() && change.working == '.')
            })
        } else {
            false
        };
        self.side = if only_staged {
            DiffSide::Staged
        } else {
            DiffSide::Unstaged
        };
    }

    fn rebuild_files(&mut self) {
        let changes = self
            .status
            .as_ref()
            .map_or(&[][..], |status| &status.changes);
        self.files.rebuild(changes, None);
        self.choose_diff_side();
        self.show_diff();
    }

    fn stage_files(&mut self, side: Option<DiffSide>) {
        let Some(status) = &self.status else { return };
        let mut targets = self.files.targets(&status.changes);
        let single = self.files.range().is_none() && self.selected().is_some();
        if (!single || side.is_none()) && targets.iter().any(|change| change.conflicted()) {
            self.message = Some((
                "Resolve conflicts individually before staging this selection".into(),
                Color::Yellow,
            ));
            return;
        }
        let side = side.unwrap_or_else(|| {
            if targets.iter().any(|change| change.working != '.') {
                DiffSide::Unstaged
            } else {
                DiffSide::Staged
            }
        });
        targets.retain(|change| match side {
            DiffSide::Unstaged => change.working != '.',
            DiffSide::Staged => change.has_staged(),
        });
        if targets.is_empty() {
            return;
        }
        let (action, success) = match (side, single) {
            (DiffSide::Unstaged, true) => ("Stage file", "Staged file"),
            (DiffSide::Staged, true) => ("Unstage file", "Unstaged file"),
            (DiffSide::Unstaged, false) => ("Stage selected files", "Staged selected files"),
            (DiffSide::Staged, false) => ("Unstage selected files", "Unstaged selected files"),
        };
        let result = git::stage_command(&self.root, &targets, side)
            .and_then(|mut command| self.command_log.run_git(&mut command, action))
            .map(|_| ());
        if result.is_ok() {
            self.side = match side {
                DiffSide::Staged => DiffSide::Unstaged,
                DiffSide::Unstaged => DiffSide::Staged,
            };
        }
        self.finish(result, success);
    }

    fn open_patch(&mut self) {
        self.patch_commit = None;
        let Some(change) = self.selected() else {
            return;
        };
        if change.conflicted() {
            match Conflict::load(&self.root, &change.path) {
                Ok(conflict) => {
                    self.conflict = Some(conflict);
                    self.message = None;
                }
                Err(error) => self.message = Some((error.to_string(), Color::Yellow)),
            }
            return;
        }
        match Patch::load(&self.root, change, self.side) {
            Ok(patch) => self.patch = Some(patch),
            Err(error) => self.message = Some((error.to_string(), Color::Yellow)),
        }
    }

    fn open_historical_patch(&mut self, item: &Item) {
        let Some(revision) = &item.revision else {
            return;
        };
        match Patch::historical(&self.root, revision, &item.id) {
            Ok(patch) => {
                self.patch = Some(patch);
                self.patch_commit = Some(revision.clone());
            }
            Err(error) => self.message = Some((error.to_string(), Color::Yellow)),
        }
    }

    fn toggle_side(&mut self) {
        self.side = match self.side {
            DiffSide::Unstaged => DiffSide::Staged,
            DiffSide::Staged => DiffSide::Unstaged,
        };
        self.show_diff();
    }

    fn open_pager(&mut self) {
        let Some(change) = self.selected() else {
            return;
        };
        let mut command = git::literal_command(&self.root);
        command.args(["--paginate", "diff", "--no-ext-diff", "--no-textconv"]);
        self.diff_options.apply(&mut command);
        if let Some(pager) = &self.config.pager {
            command.env("GIT_PAGER", pager);
        }
        if self.side == DiffSide::Staged {
            command.arg("--cached");
        }
        if change.untracked() && self.side == DiffSide::Unstaged {
            command
                .args(["--no-index", "--", "/dev/null"])
                .arg(&change.path);
        } else {
            command.arg("--").arg(&change.path);
        }
        self.foreground = Some((command, "Closed diff pager".into()));
    }

    fn scroll(&mut self, key: KeyEvent) -> bool {
        let half_page = (self.page / 2).max(1);
        let max = self.diff.len().saturating_sub(self.page);
        self.offset = match key.code {
            KeyCode::PageUp => self.offset.saturating_sub(self.page),
            KeyCode::PageDown => self.offset.saturating_add(self.page).min(max),
            _ if control(key, 'u') => self.offset.saturating_sub(half_page),
            _ if control(key, 'd') => self.offset.saturating_add(half_page).min(max),
            _ => return false,
        };
        true
    }

    fn change_diff_options(&mut self, key: KeyEvent) -> bool {
        let options = &mut self.diff_options;
        let label = if control(key, 'w') {
            options.ignore_whitespace = !options.ignore_whitespace;
            if options.ignore_whitespace {
                "Ignoring whitespace in diffs"
            } else {
                "Showing whitespace changes in diffs"
            }
            .to_owned()
        } else if let Some(ch @ ('{' | '}')) = typed_character(key) {
            let context = options.context.unwrap_or(3);
            let context = if ch == '}' {
                context.saturating_add(1)
            } else {
                context.saturating_sub(1)
            };
            options.context = Some(context);
            format!("Diff context: {context} lines")
        } else {
            return false;
        };
        self.message = Some((label, Color::Cyan));
        if let Some(panel) = &mut self.panel {
            panel.set_diff_options(&self.root, self.diff_options);
        } else {
            self.show_diff();
        }
        true
    }

    fn open_commit_form(&mut self, skip_hooks: bool) -> io::Result<()> {
        let status = git::status(&self.root, true)?;
        if !status.changes.iter().any(git::Change::has_staged) {
            return Err(io::Error::other("No staged changes to commit"));
        }
        self.commit_form = Some(crate::commit_form::Form::load(
            &self.root,
            &self.config,
            skip_hooks,
        )?);
        self.message = None;
        Ok(())
    }

    fn copy_to_clipboard(&self, text: &str) -> io::Result<()> {
        if let Some(template) = &self.config.copy_to_clipboard {
            let script = template.replace("{{text}}", &shell_words::quote(text));
            git::checked(crate::custom::shell(&self.root, &script).output()?)?;
            return Ok(());
        }
        let program = if cfg!(target_os = "macos") {
            "pbcopy"
        } else {
            "wl-copy"
        };
        let mut child = Command::new(program).stdin(Stdio::piped()).spawn()?;
        let result = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("Clipboard input is unavailable"))
            .and_then(|mut input| input.write_all(text.as_bytes()));
        if !child.wait()?.success() {
            return Err(io::Error::other("Clipboard tool failed"));
        }
        result
    }

    fn handle_commit_form(&mut self, key: KeyEvent) {
        use crate::commit_form::Action;
        let Some(mut form) = self.commit_form.take() else {
            return;
        };
        let action = form.handle(key);
        match action {
            Action::Menu => {
                self.actions = Some(Actions::commit_message(
                    Rc::clone(&self.config),
                    form.has_text(),
                ));
                self.commit_form = Some(form);
                return;
            }
            Action::Stay => {
                self.commit_form = Some(form);
                return;
            }
            _ => {}
        }
        if let Err(error) = form.save(&self.root, matches!(action, Action::Cancel)) {
            self.message = Some((format!("Could not save commit draft: {error}"), Color::Red));
            self.commit_form = Some(form);
            return;
        }
        match action {
            Action::Commit => {
                let result = self
                    .command_log
                    .run_git(
                        &mut form.command(&self.root, false),
                        "Commit staged changes",
                    )
                    .map(|_| ());
                self.finish_commit(&mut form, result);
            }
            Action::Editor => {
                let command = form.command(&self.root, true);
                self.foreground_commit = Some(form);
                self.foreground = Some((command, "Committed staged changes".into()));
            }
            Action::Cancel => self.message = None,
            Action::Stay | Action::Menu => {}
        }
    }

    fn finish_commit(&mut self, form: &mut crate::commit_form::Form, result: io::Result<()>) {
        if result.is_ok()
            && let Err(error) = form.clear(&self.root)
        {
            self.finish(
                Err(io::Error::other(format!(
                    "Committed; could not clear draft: {error}"
                ))),
                "Committed staged changes",
            );
            return;
        }
        self.finish(result, "Committed staged changes");
    }

    fn handle_shell_prompt(&mut self, key: KeyEvent) {
        let Some((input, history_index)) = &mut self.shell_input else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.shell_input = None,
            KeyCode::Enter => {
                let script = std::mem::take(input);
                self.shell_input = None;
                if script.trim().is_empty() {
                    return;
                }
                if !script.starts_with(' ') {
                    self.shell_history.retain(|entry| entry != &script);
                    self.shell_history.insert(0, script.clone());
                    self.shell_history.truncate(1000);
                }
                self.foreground = Some((
                    custom::shell(&self.root, &script),
                    "Shell command finished".into(),
                ));
            }
            KeyCode::Up => {
                let next = history_index.map_or(0, |index| index + 1);
                if let Some(command) = self.shell_history.get(next) {
                    input.clone_from(command);
                    *history_index = Some(next);
                }
            }
            KeyCode::Down => {
                if let Some(next) = history_index.and_then(|index| index.checked_sub(1)) {
                    input.clone_from(&self.shell_history[next]);
                    *history_index = Some(next);
                } else if history_index.take().is_some() {
                    input.clear();
                }
            }
            KeyCode::Backspace => {
                input.pop();
                *history_index = None;
            }
            _ if control(key, 'd') => {
                if let Some(index) = history_index.take() {
                    self.shell_history.remove(index);
                    input.clear();
                }
            }
            _ => {
                if let Some(ch) = typed_character(key) {
                    input.push(ch);
                    *history_index = None;
                }
            }
        }
    }

    /// Returns true to close this view.
    pub fn handle(&mut self, key: KeyEvent) -> bool {
        if let Some((_, _, offset)) = &mut self.custom_output {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => self.custom_output = None,
                KeyCode::Up | KeyCode::Char('k') => *offset = offset.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => *offset = offset.saturating_add(1),
                KeyCode::PageUp => *offset = offset.saturating_sub(12),
                KeyCode::PageDown => *offset = offset.saturating_add(12),
                _ => {}
            }
            return false;
        }
        if let Some(conflict) = &mut self.conflict {
            match conflict.handle(key) {
                conflicts::Action::Stay => {}
                conflicts::Action::Close => {
                    self.conflict = None;
                    self.message = None;
                }
                conflicts::Action::Save => match conflict.save(&self.root) {
                    Ok(()) => {
                        let path = conflict.path.clone();
                        self.conflict = None;
                        if self.config.auto_stage_conflicts {
                            let result = git::literal_command(&self.root)
                                .args(["add", "--"])
                                .arg(path)
                                .output()
                                .and_then(git::checked)
                                .map(|_| ())
                                .map_err(|error| {
                                    io::Error::other(format!(
                                        "Resolution saved; staging failed: {error}"
                                    ))
                                });
                            self.finish(result, "Resolved and staged file");
                        } else {
                            self.finish(Ok(()), "Resolution saved; stage the file when ready");
                        }
                    }
                    Err(error) => self.message = Some((error.to_string(), Color::Yellow)),
                },
            }
            return false;
        }
        if let Some(form) = &mut self.custom {
            match form.handle(&self.root, key) {
                Ok(custom::Action::Stay) => {}
                Ok(custom::Action::Close) => self.custom = None,
                Ok(custom::Action::Run(invocation)) => {
                    self.custom = None;
                    if invocation.output == "terminal" {
                        self.foreground = Some((invocation.command, invocation.title));
                    } else {
                        match self
                            .command_log
                            .start(*invocation, self.config.show_command_log)
                        {
                            Ok(()) => self.message = None,
                            Err(error) => self.finish(Err(error), ""),
                        }
                    }
                }
                Err(error) => {
                    self.custom = None;
                    self.finish(Err(error), "");
                }
            }
            return false;
        }
        if self.shell_input.is_some() {
            self.handle_shell_prompt(key);
            return false;
        }
        if self.command_log.visible {
            self.command_log.handle(key);
            return false;
        }
        if self.running_command() {
            if typed_character(key) == Some('@') {
                self.command_log.visible = true;
            }
            return false;
        }
        if self.custom_key(key) {
            return false;
        }
        if !self.editing() && typed_character(key) == Some('@') {
            self.command_log.visible = true;
            return false;
        }
        if !self.editing()
            && let Some(ch @ ('+' | '_')) = typed_character(key)
        {
            self.screen = self.screen.cycle(ch == '+');
            return false;
        }
        if let Some(actions) = &mut self.actions {
            match actions.handle(key) {
                actions::Action::Stay => {}
                actions::Action::Close => {
                    self.actions = None;
                    self.historical_selection = None;
                }
                actions::Action::Run(request) => {
                    self.actions = None;
                    self.run_action(*request);
                }
                actions::Action::ForcePush(command) => {
                    self.actions = None;
                    if self.config.disable_force_pushing {
                        self.finish(
                            Err(io::Error::other(
                                "Force pushing is disabled by git.disableForcePushing",
                            )),
                            "Force push with lease",
                        );
                    } else {
                        self.foreground = Some((*command, "Force push with lease".into()));
                    }
                }
            }
            return false;
        }
        if let Some(patch) = &mut self.patch {
            match patch.handle(key) {
                patch::Action::Stay => {}
                patch::Action::Close => {
                    self.patch = None;
                    self.patch_commit = None;
                }
                patch::Action::Toggle if self.patch_commit.is_some() => {}
                patch::Action::Toggle => {
                    self.patch = None;
                    self.toggle_side();
                    self.open_patch();
                }
                patch::Action::Apply(range) => {
                    if self.patch_commit.is_some() {
                        match patch.selected_patch(range) {
                            Ok(selection) => {
                                self.historical_selection = Some(selection);
                                self.actions = Some(Actions::historical(Rc::clone(&self.config)));
                            }
                            Err(error) => self.message = Some((error.to_string(), Color::Red)),
                        }
                    } else if let (Some(patch), Some(change)) = (&self.patch, self.selected()) {
                        let result = patch.apply(&self.root, change, self.side, range);
                        self.patch = None;
                        let success = if self.side == DiffSide::Staged {
                            "Unstaged patch"
                        } else {
                            "Staged patch"
                        };
                        self.finish(result, success);
                        if let Some(change) = self.selected()
                            && let Ok(patch) = Patch::load(&self.root, change, self.side)
                        {
                            self.patch = Some(patch);
                        }
                    }
                }
            }
            return false;
        }
        if self.commit_form.is_some() {
            self.handle_commit_form(key);
            return false;
        }

        if !self.editing() {
            if control(key, 's') {
                self.open_history_filter();
                return false;
            }
            if typed_character(key) == Some(':') {
                self.shell_input = Some((String::new(), None));
                return false;
            }
            if self.change_diff_options(key) {
                return false;
            }
        }
        if let Some(panel) = &mut self.panel {
            if !panel.editing() {
                match typed_character(key) {
                    Some('o') if matches!(panel.view, View::Branches | View::RemoteBranches) => {
                        self.open_scoped_panel(View::SubCommits);
                        return false;
                    }
                    Some('C') if matches!(panel.view, View::Commits | View::SubCommits) => {
                        if let Some(item) = panel.selected() {
                            if let Some(index) =
                                self.cherry_queue.iter().position(|id| id == &item.id)
                            {
                                self.cherry_queue.remove(index);
                            } else {
                                self.cherry_queue.push(item.id.clone());
                            }
                            self.message = Some((
                                format!(
                                    "{} commit(s) queued · V to cherry-pick · C to toggle",
                                    self.cherry_queue.len()
                                ),
                                Color::Cyan,
                            ));
                        }
                        return false;
                    }
                    Some('B') if matches!(panel.view, View::Commits | View::SubCommits) => {
                        if let Some(item) = panel.selected() {
                            if self.rebase_base.as_deref() == Some(&item.id) {
                                self.rebase_base = None;
                                self.message =
                                    Some(("Cleared marked rebase base".into(), Color::Cyan));
                            } else {
                                self.rebase_base = Some(item.id.clone());
                                self.message = Some((
                                    "Marked rebase base · R on a branch to rebase onto it".into(),
                                    Color::Cyan,
                                ));
                            }
                        }
                        return false;
                    }
                    Some('V') if !self.cherry_queue.is_empty() => {
                        self.actions = Some(Actions::cherry_queue(Rc::clone(&self.config)));
                        return false;
                    }
                    Some('R') if panel.view == View::Branches && self.rebase_base.is_some() => {
                        if let Some(item) = panel.selected().cloned() {
                            self.actions =
                                Some(Actions::rebase_from_mark(item, Rc::clone(&self.config)));
                        }
                        return false;
                    }
                    _ => {}
                }
            }
            if panel.view == View::CommitFiles
                && !panel.editing()
                && typed_character(key) == Some('p')
            {
                if let Some(item) = panel.selected().cloned() {
                    self.open_historical_patch(&item);
                }
                return false;
            }
            match panel.handle(key, &self.root, self.history_filter.as_ref()) {
                git_ui::Action::Stay => {}
                git_ui::Action::Close => {
                    if let Some(panel) = self.panel.take() {
                        self.remember_selection(&panel);
                    }
                    self.panel = self.parent_panels.pop();
                    if let Some(parent) = &mut self.panel {
                        parent.set_diff_options(&self.root, self.diff_options);
                        parent.refresh(&self.root, self.history_filter.as_ref());
                    }
                }
                git_ui::Action::Menu => self.open_menu(),
                git_ui::Action::Activate => {
                    if let Some(item) = panel.selected().cloned() {
                        let view = panel.view;
                        self.activate(view, item);
                    }
                }
            }
            return false;
        }
        if let Some(view) = View::from_key(key) {
            self.open_panel(view);
            return false;
        }
        if key.code == KeyCode::Esc {
            return !self.files.clear_range();
        }
        if control(key, 'r') {
            self.message = None;
            self.refresh();
            return false;
        }
        if self.scroll(key) {
            return false;
        }
        let previous = self.files.nav.state.selected();
        if self.files.nav.handle(key, self.files.rows.len()) {
            if self.files.nav.state.selected() != previous {
                self.choose_diff_side();
                self.show_diff();
            }
            return false;
        }
        if key.code == KeyCode::Tab {
            self.toggle_side();
            return false;
        }
        if key.code == KeyCode::Enter {
            if self
                .files
                .selected()
                .is_some_and(|row| row.change.is_none())
            {
                self.files.toggle_dir();
                self.rebuild_files();
            } else if self.selected().is_some_and(git::Change::conflicted) {
                self.open_patch();
            }
            return false;
        }
        match typed_character(key) {
            Some('q') => return true,
            Some('p') => self.open_patch(),
            Some('P') => self.open_pager(),
            Some('e') if let Some(change) = self.selected() => {
                let mut command = self.config.editor(&self.root);
                command.arg(self.root.join(&change.path));
                self.foreground = Some((command, "Returned from editor".into()));
            }
            Some('m') => self.open_menu(),
            Some('V') if !self.cherry_queue.is_empty() => {
                self.actions = Some(Actions::cherry_queue(Rc::clone(&self.config)));
            }
            Some('s') => self.stage_files(Some(DiffSide::Unstaged)),
            Some('u') => self.stage_files(Some(DiffSide::Staged)),
            Some(' ') => self.stage_files(None),
            Some('v') => self.files.toggle_range(),
            Some('`') => {
                self.files.tree = !self.files.tree;
                self.files.clear_range();
                self.rebuild_files();
            }
            Some(key @ ('-' | '=')) if self.files.tree => {
                let changes = self
                    .status
                    .as_ref()
                    .map_or(&[][..], |status| &status.changes);
                self.files.set_all_collapsed(key == '-', changes);
                self.rebuild_files();
            }
            Some('c') => {
                if let Err(error) = self.open_commit_form(false) {
                    self.message = Some((error.to_string(), Color::Yellow));
                }
            }
            _ => {}
        }
        false
    }

    pub fn finish(&mut self, result: io::Result<()>, success: &str) {
        self.message = Some(match result {
            Ok(()) => (success.into(), Color::Green),
            Err(error) => (error.to_string(), Color::Red),
        });
        self.refresh();
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        let message_height = if self.commit_form.is_some() {
            7 + u16::from(self.message.is_some())
        } else if self.shell_input.is_some() {
            2
        } else {
            self.message
                .as_ref()
                .map_or(0, |(message, _)| message.lines().count().clamp(1, 4) as u16)
        };
        let [title, body, message, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(message_height),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        let status = self.status.as_ref().map_or_else(String::new, |status| {
            format!("  [{} ↑{} ↓{}]", status.branch, status.ahead, status.behind)
        });
        let operation = self
            .active_operation
            .map_or_else(String::new, |operation| format!(" · {}", operation.label()));
        let filter = self
            .history_filter
            .as_ref()
            .map_or_else(String::new, |filter| match filter {
                HistoryFilter::Path(path) => {
                    format!(" · history: {}", git::label(&path.to_string_lossy()))
                }
                HistoryFilter::Author { pattern, .. } => {
                    format!(" · author: {}", git::label(pattern))
                }
            });
        frame.render_widget(
            Line::styled(
                format!(
                    " yaan / {}{status}{operation}{filter}",
                    git::label(&self.root.to_string_lossy())
                ),
                Color::Cyan,
            ),
            title,
        );

        if let Some((title, text, offset)) = &mut self.custom_output {
            let max = text
                .lines()
                .count()
                .saturating_sub(usize::from(body.height.saturating_sub(2)));
            *offset = (*offset).min(u16::try_from(max).unwrap_or(u16::MAX));
            let text = text.lines().map(git::label).collect::<Vec<_>>().join("\n");
            frame.render_widget(
                Paragraph::new(text)
                    .scroll((*offset, 0))
                    .block(Block::bordered().title(format!("{} · Esc close", git::label(title)))),
                body,
            );
        } else if self.command_log.visible {
            self.command_log.draw(frame, body);
        } else if let Some(form) = &mut self.custom {
            form.draw(frame, body);
        } else if let Some(actions) = &mut self.actions {
            actions.draw(frame, body);
        } else if let Some(patch) = &mut self.patch {
            patch.draw(frame, body, self.side, self.patch_commit.is_some());
        } else if let Some(conflict) = &mut self.conflict {
            conflict.draw(frame, body);
        } else if let Some(panel) = &mut self.panel {
            panel.draw(frame, body, self.screen.layout(body));
        } else {
            let [sidebar, diff] = self.screen.layout(body).areas(body);
            let [changes, history] = Layout::vertical([
                Constraint::Min(0),
                Constraint::Length((sidebar.height / 3).min(10)),
            ])
            .areas(sidebar);
            self.draw_files(frame, changes);
            frame.render_widget(
                Paragraph::new(
                    self.history
                        .lines()
                        .map(git::label)
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
                .block(Block::bordered().title("Recent commits")),
                history,
            );
            self.draw_diff(frame, diff);
        }

        if let Some((input, _)) = &self.shell_input {
            frame.render_widget(
                Paragraph::new(format!(
                    " Shell command: {}\n Enter run · Esc cancel · ↑/↓ history · Ctrl+D delete history entry",
                    git::label(input)
                ))
                .style(Color::Cyan),
                message,
            );
        } else if let Some(form) = &self.commit_form {
            let mut text = form.render();
            if let Some((error, _)) = &self.message {
                text.push('\n');
                text.push_str(&git::label(error.lines().next().unwrap_or_default()));
            }
            frame.render_widget(Paragraph::new(text).style(Color::Cyan), message);
        } else if let Some((text, color)) = &self.message {
            frame.render_widget(
                Paragraph::new(
                    text.lines()
                        .take(4)
                        .map(git::label)
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
                .style(*color),
                message,
            );
        }
        frame.render_widget(
            Line::styled(if let Some(loading_text) = self.command_log.loading_text() {
                format!(" {} · @ log · Ctrl+C cancel", git::label(loading_text))
            } else {
                " j/k files · ` tree · v range · Space stage/unstage · Tab diff · p patch · c commit · m actions · ? help".into()
            }, Color::DarkGray),
            footer,
        );
    }

    fn draw_files(&mut self, frame: &mut Frame, area: Rect) {
        let files = self
            .status
            .as_ref()
            .map_or(&[][..], |status| &status.changes);
        let range = self.files.range();
        let list = List::new(self.files.rows.iter().enumerate().map(|(index, row)| {
            let indent = "  ".repeat(row.depth);
            let basename = || {
                row.path.file_name().map_or_else(
                    || "/".to_owned(),
                    |name| git::label(&name.to_string_lossy()),
                )
            };
            let line = if let Some(file) = row.change {
                let change = &files[file];
                let name = if self.files.tree {
                    if let Some(original) = change.previous_path() {
                        format!(
                            "{} → {}",
                            git::label(&original.to_string_lossy()),
                            basename()
                        )
                    } else {
                        basename()
                    }
                } else {
                    change.name()
                };
                Line::from(vec![
                    Span::styled(
                        format!("{indent}{}{} ", change.index, change.working),
                        Color::Yellow,
                    ),
                    name.into(),
                ])
            } else {
                let arrow = if self.files.collapsed(&row.path) {
                    '▶'
                } else {
                    '▼'
                };
                Line::styled(format!("{indent}{arrow} {}", basename()), Color::Cyan)
            };
            let item = ListItem::new(line);
            if range.as_ref().is_some_and(|range| range.contains(&index)) {
                item.style(Style::new().bg(Color::DarkGray))
            } else {
                item
            }
        }))
        .block(Block::bordered().title(if files.is_empty() {
            "No changed files"
        } else if range.is_some() {
            "Changed files (range selection)"
        } else if self.files.tree {
            "Changed files (tree)"
        } else {
            "Changed files (index/worktree)"
        }))
        .highlight_symbol("› ")
        .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        frame.render_stateful_widget(list, area, &mut self.files.nav.state);
    }

    fn draw_diff(&mut self, frame: &mut Frame, area: Rect) {
        let title = match self.side {
            DiffSide::Staged => "Staged diff",
            DiffSide::Unstaged => "Unstaged diff",
        };
        self.page = usize::from(area.height.saturating_sub(2)).max(1);
        self.offset = self.offset.min(self.diff.len().saturating_sub(self.page));
        let lines = self
            .diff
            .iter()
            .skip(self.offset)
            .take(self.page)
            .map(|line| {
                let color = match line.as_bytes().first() {
                    Some(b'+') => Color::Green,
                    Some(b'-') => Color::Red,
                    Some(b'@') => Color::Cyan,
                    _ => Color::Reset,
                };
                Line::styled(line.as_str(), color)
            });
        frame.render_widget(
            Paragraph::new(lines.collect::<Vec<_>>()).block(Block::bordered().title(title)),
            area,
        );
    }
}
