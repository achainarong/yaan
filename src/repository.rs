use std::{
    collections::HashMap,
    env,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, List, ListItem, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::{
    actions::{self, Actions, DiscardKind, Operation, Request},
    command_log::Log,
    config::Config,
    conflicts::{self, Conflict},
    control,
    custom::{self, Form},
    files::Files,
    git,
    git_ui::{self, FILES, FIRST_SIDE, HistoryFilter, Item, Panel, STATUS, View},
    patch::{self, Patch},
    rebase, typed_character,
};
use git::{DiffSide, Status};

/// DEPRECATED: `h`/`l` used to move to the previous/next overview window
/// (like ←/→). Off because it got in the way; the code is kept until we
/// decide whether to remove it. Set to `true` to bring it back.
const HL_SWITCHES_WINDOWS: bool = false;

#[derive(Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum ScreenMode {
    #[default]
    Normal,
    Half,
    Full,
}

impl ScreenMode {
    /// `+` grows the diff/preview one step and `_` shrinks it back:
    /// normal → half → full. Neither wraps around.
    pub fn step(self, grow: bool) -> Self {
        match (self, grow) {
            (Self::Normal, true) | (Self::Full, false) => Self::Half,
            (Self::Half, true) | (Self::Full, true) => Self::Full,
            (Self::Half, false) | (Self::Normal, false) => Self::Normal,
        }
    }

    /// The title-bar tag, such as ` · ⤢ half (_ shrink · Esc reset)`.
    pub fn tag(self) -> Option<&'static str> {
        match self {
            Self::Normal => None,
            Self::Half => Some(" ⤢ half · _ shrink · Esc reset "),
            Self::Full => Some(" ⤢ full · _ shrink · Esc reset "),
        }
    }

    fn from_config(mode: &str) -> Option<Self> {
        match mode {
            "normal" => Some(Self::Normal),
            "half" => Some(Self::Half),
            "full" => Some(Self::Full),
            _ => None,
        }
    }

    /// `side` is `gui.sidePanelWidth` as a percentage, for normal mode.
    /// Half and full mode always grow the diff/preview on the right; the
    /// list keeps working (j/k still pick what the diff shows).
    pub fn layout(self, size: Rect, side: Option<u16>) -> Layout {
        let detail = match self {
            Self::Normal => match side {
                Some(side) => 100 - side.clamp(10, 90),
                None if size.width >= 90 => 60,
                None => 50,
            },
            Self::Half => 80,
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
    /// The screen mode yaan started in (flag or `gui.screenMode`); Esc
    /// returns to it.
    start_screen: ScreenMode,
    /// The list's share of the width (percent) after dragging the divider
    /// with the mouse; `None` keeps `gui.sidePanelWidth`.
    side_width: Option<u16>,
    /// A drag of the divider between the list and the right pane is under way.
    resizing: bool,
    /// A drag of the files diff's scrollbar thumb is under way.
    scrollbar_dragging: bool,
    /// Lines picked with the mouse in the right pane, copied on release.
    text_selection: Option<TextSelection>,
    active_operation: Option<git::Operation>,
    status: Option<Status>,
    files: Files,
    /// Panels shown beside the files in the overview: branches, commits and
    /// stash. Zooming moves one into `panel`; leaving puts it back.
    overview: [Option<Panel>; 3],
    /// The focused overview window, an index into `git_ui::WINDOWS`:
    /// status, files, then the `overview` slots.
    focus: usize,
    /// The overview slot the full-screen `panel` came from.
    zoomed: Option<usize>,
    /// Where the last frame drew each clickable area.
    hits: Hits,
    /// The zoomed window was entered with Enter to show a child list, so
    /// leaving that list returns straight to the overview.
    drilled: bool,
    side: DiffSide,
    diff_options: git::DiffOptions,
    diff: Vec<String>,
    offset: usize,
    page: usize,
    /// Rendered rows of the diff, including file separators.
    diff_rows: usize,
    /// A `/` search in the files diff: the query and whether it is still
    /// being typed. `n`/`N` move between matches.
    diff_search: Option<(String, bool)>,
    /// `Ctrl+W` was pressed; the next key picks a window, as in Vim.
    window_prefix: bool,
    commit_form: Option<crate::commit_form::Form>,
    shell_input: Option<(String, Option<usize>)>,
    shell_history: Vec<String>,
    message: Option<(String, Color)>,
    patch: Option<Patch>,
    conflict: Option<Conflict>,
    /// A conflicted file was just resolved from the editor: once the status
    /// refreshes, open the next conflicted file.
    conflict_flow: bool,
    /// Files whose merge conflict was resolved during the current Git
    /// operation (kept in `.git/yaan-resolved`), marked `✓ resolved`.
    resolved: Vec<PathBuf>,
    /// Tab from the files list: the diff on the right has the keys (`j`/`k`
    /// scroll, `]`/`[` next file); the next Tab goes to window 3.
    diff_focus: bool,
    patch_commit: Option<String>,
    historical_selection: Option<Vec<u8>>,
    panel: Option<Panel>,
    parent_panels: Vec<Panel>,
    panel_selections: HashMap<View, String>,
    /// A remote branch being checked out: once the switch succeeds, the
    /// branches window shows the local branches again, as in LazyGit.
    show_local_branches: bool,
    /// What to do once the refresh after a background command arrives:
    /// look for conflicts, and show the local branches. The refresh is not
    /// waited for, so the screen stays responsive meanwhile.
    after_command: Option<AfterCommand>,
    actions: Option<Actions>,
    custom: Option<Form>,
    custom_output: Option<(String, String, u16)>,
    command_log: Log,
    foreground: Option<(Command, String)>,
    /// Option+S was pressed where it is a shortcut: `main` opens settings.
    settings_requested: bool,
    forward_after_fetch: bool,
    foreground_commit: Option<crate::commit_form::Form>,
    history_filter: Option<HistoryFilter>,
    undo: Option<crate::undo::History>,
    cherry_queue: Vec<String>,
    rebase_base: Option<String>,
    /// The last saved conflict resolution: the path, its conflicted bytes,
    /// and the resolution, for `z` in the files window.
    last_resolution: Option<(PathBuf, Vec<u8>, Vec<u8>)>,
    /// Which of `git.pagers` `O` uses, cycled with `|`.
    pager_index: usize,
    /// Opened on its own rather than from the workspace dashboard, so
    /// leaving quits yaan (`confirmOnQuit`, `quitOnTopLevelReturn`).
    pub standalone: bool,
    quit_confirmed: bool,
    /// The status window's main view: 0 the repository summary, then each
    /// of `git.allBranchesLogCmds`.
    status_view: usize,
    /// The status main view's rendered text, built when first shown.
    status_main: Option<ratatui::text::Text<'static>>,
    status_offset: u16,
    /// Done and total steps of a rebase in progress, read on refresh.
    rebase_progress: Option<(usize, usize)>,
    /// A blame view of a file (`B`).
    blame: Option<crate::blame::Blame>,
    /// The recent repositories popup (LazyGit's Enter on the status window).
    recent: Option<(Vec<PathBuf>, crate::Navigation)>,
    /// Side window lists being read on background threads, with the tab
    /// each read is for.
    slot_jobs: [Option<SlotJob>; 3],
    /// A stage or unstage running on a background thread; the file list
    /// already shows its expected result.
    stage_job: Option<StageJob>,
    /// The `?` key list.
    help: Option<crate::keys::Help>,
    /// A refresh reading Git on a background thread after an action, a
    /// timer, or regained focus; the screen keeps the last state meanwhile.
    /// With whether its result reloads the side windows.
    refresh_job: Option<(std::sync::mpsc::Receiver<Snapshot>, bool)>,
    /// Diffs of the files window read on background threads: the cache by
    /// selection, the read in flight with the cache generation it belongs
    /// to, the selection wanted, and the one shown.
    diff_cache: HashMap<DiffKey, Vec<String>>,
    diff_job: Option<(DiffKey, u64, std::sync::mpsc::Receiver<Vec<String>>)>,
    diff_generation: u64,
    diff_wanted: Option<DiffKey>,
    diff_shown: Option<DiffKey>,
    /// Bumped whenever `diff` changes, for `diff_render`.
    diff_version: u64,
    diff_render: git::RenderedDiff,
    /// The diff pane's inner width at the last draw, so a search counts
    /// the same (wrapped) rows that are shown.
    diff_width: u16,
    /// Remote-tracking branches `Ctrl+F` found gone on the remote, without
    /// pruning them (`origin/name`); the branches window marks them.
    stale_branches: Vec<String>,
    stale_branches_job: Option<std::sync::mpsc::Receiver<Vec<String>>>,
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
        crate::theme::set(config.theme);
        self.config = config;
    }

    pub fn new(
        root: PathBuf,
        view: Option<View>,
        history_filter: Option<PathBuf>,
        config: Rc<Config>,
        screen: Option<ScreenMode>,
    ) -> Self {
        let (config, config_error) = match config.for_repository(&root) {
            Ok(Some(local)) => (Rc::new(local), None),
            Ok(None) => (config, None),
            Err(error) => (config, Some(error)),
        };
        crate::theme::set(config.theme);
        let screen = screen
            .or_else(|| {
                config
                    .screen_mode
                    .as_deref()
                    .and_then(ScreenMode::from_config)
            })
            .unwrap_or_default();
        let mut repository = Self {
            root,
            diff_options: config.diff_options,
            files: Files::new(config.show_file_tree),
            config,
            screen,
            start_screen: screen,
            side_width: None,
            resizing: false,
            scrollbar_dragging: false,
            text_selection: None,
            active_operation: None,
            status: None,
            overview: [None, None, None],
            focus: FILES,
            zoomed: None,
            hits: Hits::default(),
            drilled: false,
            side: DiffSide::Unstaged,
            diff: Vec::new(),
            offset: 0,
            page: 1,
            diff_rows: 0,
            diff_search: None,
            window_prefix: false,
            commit_form: None,
            shell_input: None,
            shell_history: Vec::new(),
            message: None,
            patch: None,
            conflict: None,
            conflict_flow: false,
            resolved: Vec::new(),
            diff_focus: false,
            last_resolution: None,
            pager_index: 0,
            standalone: false,
            quit_confirmed: false,
            patch_commit: None,
            historical_selection: None,
            panel: None,
            parent_panels: Vec::new(),
            panel_selections: HashMap::new(),
            show_local_branches: false,
            after_command: None,
            actions: None,
            custom: None,
            custom_output: None,
            command_log: Log::default(),
            foreground: None,
            settings_requested: false,
            forward_after_fetch: false,
            foreground_commit: None,
            history_filter: history_filter.map(HistoryFilter::Path),
            undo: None,
            cherry_queue: Vec::new(),
            rebase_base: None,
            status_view: 0,
            status_main: None,
            status_offset: 0,
            rebase_progress: None,
            blame: None,
            recent: None,
            slot_jobs: [None, None, None],
            stage_job: None,
            help: None,
            refresh_job: None,
            diff_cache: HashMap::new(),
            diff_job: None,
            diff_generation: 0,
            diff_wanted: None,
            diff_shown: None,
            diff_version: 0,
            diff_render: git::RenderedDiff::default(),
            diff_width: 1,
            stale_branches: Vec::new(),
            stale_branches_job: None,
        };
        repository.status_view = usize::from(repository.config.status_all_branches_log);
        let restore = view.is_none();
        repository.restore_state(restore);
        // Draw at once; the status fills in from a background read, and keys
        // that act on it wait for it (`settle_pending`).
        // The side windows load themselves as they are first drawn.
        repository.refresh_in_background(false);
        if let Some(view) = view {
            repository.open_panel(view);
        }
        if let Some(error) = config_error {
            repository.config_error(error);
        }
        repository
    }

    /// Read the saved state: the shell history and diff options always,
    /// and with `layout` the window and tabs last used in this repository.
    fn restore_state(&mut self, layout: bool) {
        let state = crate::state::State::load();
        self.shell_history = state.shell_history.clone();
        if let Some(ignore) = state.ignore_whitespace {
            self.diff_options.ignore_whitespace = ignore;
        }
        if state.diff_context.is_some() {
            self.diff_options.context = state.diff_context;
        }
        let Some(repo) = state.repos.get(&self.root) else {
            return;
        };
        if let Some(tree) = repo.file_tree {
            self.files.tree = tree;
        }
        if !layout {
            return;
        }
        for (window, (view, scope)) in &repo.tabs {
            let window = usize::from(*window);
            let Some(slot) = window.checked_sub(FIRST_SIDE).filter(|slot| *slot < 3) else {
                continue;
            };
            let Some(view) = View::from_name(view) else {
                continue;
            };
            let tab = (view, scope.clone());
            // A remote may have been removed since.
            if self.tabs_of(window).contains(&tab) {
                self.overview[slot] = Some(self.pending_panel(&tab));
                self.load_slot_in_background(slot);
            }
        }
        if let Some(window) = repo.window {
            self.focus = usize::from(window)
                .saturating_sub(1)
                .min(git_ui::WINDOWS.len() - 1);
        }
    }

    /// Remember this repository's layout, the recent repositories, the shell
    /// history, and the diff options.
    fn save_state(&self) {
        let mut tabs = std::collections::BTreeMap::new();
        for (slot, panel) in self.overview.iter().enumerate() {
            let panel = match (panel, self.zoomed) {
                (Some(panel), _) => panel,
                // A zoomed window's panel sits at the bottom of the stack.
                (None, Some(zoomed)) if zoomed == slot => {
                    match self.parent_panels.first().or(self.panel.as_ref()) {
                        Some(panel) => panel,
                        None => continue,
                    }
                }
                _ => continue,
            };
            if View::window(Some(panel.view)) == Some(slot + FIRST_SIDE) {
                let (view, scope) = tab_of(panel);
                tabs.insert(
                    u8::try_from(slot + FIRST_SIDE).unwrap_or_default(),
                    (view.name().to_owned(), scope),
                );
            }
        }
        let window = self.zoomed.map_or(self.focus, |slot| slot + FIRST_SIDE);
        let root = self.root.clone();
        let tree = self.files.tree;
        let history = self.shell_history.clone();
        let options = self.diff_options;
        let configured = self.config.diff_options;
        crate::state::update(|state| {
            state.visit(&root);
            state.set_shell_history(&history);
            // Only a toggled option outlives the session, so the config
            // stays in charge otherwise.
            state.ignore_whitespace = (options.ignore_whitespace != configured.ignore_whitespace)
                .then_some(options.ignore_whitespace);
            state.diff_context = (options.context != configured.context)
                .then_some(options.context)
                .flatten();
            let repo = state.repos.entry(root).or_default();
            repo.window = u8::try_from(window + 1).ok();
            repo.tabs = tabs;
            repo.file_tree = Some(tree);
        });
    }

    /// Open another repository (or worktree) in place, as the recent
    /// repositories popup and the worktree list do.
    fn switch_root(&mut self, path: &Path) {
        match git::worktree(path) {
            Ok(Some(root)) if root == path => {
                self.save_state();
                self.root = root;
                self.undo = None;
                self.cherry_queue.clear();
                self.rebase_base = None;
                self.last_resolution = None;
                self.history_filter = None;
                self.status = None;
                self.files = Files::new(self.config.show_file_tree);
                self.active_operation = None;
                self.panel = None;
                self.parent_panels.clear();
                self.overview = [None, None, None];
                self.zoomed = None;
                self.focus = FILES;
                self.diff_focus = false;
                self.panel_selections.clear();
                self.message = None;
                self.status_main = None;
                self.status_offset = 0;
                self.stale_branches = Vec::new();
                self.stale_branches_job = None;
                self.restore_state(true);
                self.refresh();
            }
            Ok(_) => {
                self.message = Some((
                    "That directory is no longer a Git worktree".into(),
                    Color::Yellow,
                ))
            }
            Err(error) => self.message = Some((error.to_string(), Color::Red)),
        }
    }

    fn selected(&self) -> Option<&git::Change> {
        self.status
            .as_ref()?
            .changes
            .get(self.files.selected()?.change?)
    }

    /// Read Git now and show the result.
    fn refresh(&mut self) {
        self.settle_stage();
        self.refresh_job = None;
        let snapshot = Snapshot::read(&self.root);
        self.apply_status(snapshot, true);
        self.after_refresh();
    }

    /// Read Git on a background thread and show the result when it
    /// arrives; keys that act on the status wait for it (`settle_pending`).
    fn refresh_in_background(&mut self, panels: bool) {
        self.settle_stage();
        let root = self.root.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(Snapshot::read(&root));
        });
        self.refresh_job = Some((receiver, panels));
    }

    fn tick_refresh(&mut self) {
        if let Some((receiver, panels)) = &self.refresh_job {
            let panels = *panels;
            match receiver.try_recv() {
                Ok(snapshot) => {
                    self.refresh_job = None;
                    self.apply_status(snapshot, panels);
                    self.after_refresh();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.refresh_job = None,
            }
        }
    }

    fn settle_refresh(&mut self) {
        if let Some((receiver, panels)) = self.refresh_job.take()
            && let Ok(snapshot) = receiver.recv()
        {
            self.apply_status(snapshot, panels);
            self.after_refresh();
        }
    }

    /// Wait for background work whose result a key may act on: a stage,
    /// a refresh, and the selected file's diff.
    fn settle_pending(&mut self) {
        self.settle_stage();
        self.settle_refresh();
        self.settle_diff();
    }

    /// Show a freshly read status, and with `panels` reload the side
    /// windows too.
    fn apply_status(&mut self, snapshot: Snapshot, panels: bool) {
        let previous_operation = self.active_operation;
        let first_status = self.status.is_none();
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
        match snapshot.status {
            Ok(mut status) => {
                self.track_resolved(&mut status, snapshot.operation.is_some());
                let still_listed = path
                    .as_ref()
                    .and_then(|path| status.changes.iter().position(|file| &file.path == path));
                let index = still_listed.unwrap_or(previous);
                // The resolved file may have left the list entirely (it now
                // matches HEAD); move on to the next conflict either way.
                let next_conflict = if selected_conflict
                    && !still_listed
                        .and_then(|index| status.changes.get(index))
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
                self.status = Some(status);
                self.active_operation = snapshot.operation;
                self.rebase_progress = snapshot.rebase_progress;
            }
            Err(error) => {
                self.status = None;
                self.active_operation = None;
                self.files.rebuild(&[], None);
                self.message = Some((format!("Cannot read repository: {error}"), Color::Red));
            }
        }
        if self.selected().map(|change| change.path.as_path()) != path.as_deref()
            || (selected_conflict && !self.selected().is_some_and(git::Change::conflicted))
        {
            self.choose_diff_side();
        }
        self.invalidate_diffs();
        self.show_diff();
        self.status_main = None;
        if let Some(panel) = &mut self.panel {
            panel.refresh(&self.root, self.history_filter.as_ref());
        }
        if panels {
            for slot in 0..self.overview.len() {
                self.load_slot_in_background(slot);
            }
        }
        let conflicted = self
            .status
            .as_ref()
            .and_then(|status| status.changes.iter().find(|change| change.conflicted()))
            .map(|change| change.path.clone());
        if first_status
            && self.conflict.is_none()
            && let Some(path) = &conflicted
        {
            // Opened on a repository with conflicts: show the overview with
            // the first conflicted file selected; Enter opens the editor.
            self.focus = FILES;
            if let Some(status) = &self.status {
                self.files.rebuild(&status.changes, Some(path));
            }
            let count = self.conflicted_paths().len();
            self.message = Some((
                format!(
                    "{count} conflicted file{} · Enter to resolve",
                    if count == 1 { "" } else { "s" }
                ),
                Color::Yellow,
            ));
        } else if std::mem::take(&mut self.conflict_flow)
            && self.conflict.is_none()
            && self.actions.is_none()
            && let Some(path) = self
                .selected()
                .filter(|change| change.conflicted())
                .map(|change| change.path.clone())
                .or(conflicted)
        {
            let notice = self.message.as_ref().map(|(text, _)| text.clone());
            if self.open_conflict(&path)
                && let (Some(conflict), Some(notice)) = (&mut self.conflict, notice)
            {
                conflict.notice = Some(format!(
                    "{notice} · now {}",
                    git::label(&path.to_string_lossy())
                ));
            }
        } else if first_status
            && self.conflict.is_none()
            && self
                .status
                .as_ref()
                .is_some_and(|status| status.changes.is_empty())
        {
            // Opened on a repository with nothing staged or unstaged: focus
            // the commits window so the last commit's changed files are
            // already in view, instead of an empty files panel.
            self.open_window(FIRST_SIDE + 1, Some((View::Commits, None)));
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
        if view == View::Help {
            self.help = Some(crate::keys::Help::new(self.help_context()));
            return;
        }
        self.message = None;
        self.unzoom();
        // Views that live in an overview window open as that window zoomed
        // in, so Esc returns to the overview with the same selection.
        // Views that live in an overview window (b, t, z, L) focus that
        // window and tab rather than covering the screen.
        if let Some(window @ FIRST_SIDE..) = View::window(Some(view)) {
            self.open_window(window, Some((view, None)));
            return;
        }
        self.panel = Some(Panel::new(
            &self.root,
            view,
            self.history_filter.as_ref(),
            Rc::clone(&self.config),
            self.diff_options,
        ));
    }

    fn current_window(&self) -> Option<usize> {
        match &self.panel {
            Some(panel) => View::window(Some(panel.view)),
            None => Some(self.focus),
        }
    }

    /// The tabs of `window`.
    fn tabs_of(&self, window: usize) -> Vec<Tab> {
        match window.checked_sub(FIRST_SIDE) {
            Some(0) => vec![
                (View::Branches, None),
                (View::Remotes, None),
                (View::Tags, None),
            ],
            Some(1) => vec![(View::Commits, None), (View::Reflog, None)],
            Some(2) => vec![(View::Stash, None)],
            _ => Vec::new(),
        }
    }

    /// The overview slot of the focused side window.
    fn slot(&self) -> Option<usize> {
        self.focus.checked_sub(FIRST_SIDE)
    }

    fn slot_tab(&self, slot: usize) -> Tab {
        self.overview[slot].as_ref().map_or_else(
            || {
                self.tabs_of(slot + FIRST_SIDE)
                    .into_iter()
                    .next()
                    .unwrap_or((View::Commits, None))
            },
            tab_of,
        )
    }

    /// The key list section for where `?` was pressed.
    fn help_context(&self) -> Option<&'static str> {
        let view = self.panel.as_ref().map(|panel| panel.view).or_else(|| {
            self.slot()
                .and_then(|slot| self.overview[slot].as_ref())
                .map(|panel| panel.view)
        });
        Some(match view {
            Some(View::Branches | View::RemoteBranches | View::Remotes | View::Tags) => {
                "Branches window"
            }
            Some(View::Commits | View::Reflog | View::SubCommits) => "Commits window",
            Some(View::Stash) => "Stash window",
            Some(View::CommitFiles) => "Commit files",
            Some(_) => "Full-screen panels",
            None if self.focus == STATUS => "Status window",
            None => "Files window",
        })
    }

    fn ensure_slot(&mut self, slot: usize) -> &mut Panel {
        if self.overview[slot].is_none() {
            let panel = self.pending_panel(&self.slot_tab(slot));
            self.overview[slot] = Some(panel);
            self.load_slot_in_background(slot);
        }
        self.overview[slot].as_mut().expect("slot was just filled")
    }

    /// An empty side window list for `tab`; `load_slot_in_background` fills it.
    fn pending_panel(&self, (view, scope): &Tab) -> Panel {
        let mut panel = Panel::pending(*view, Rc::clone(&self.config), self.diff_options);
        panel.set_pending_scope(scope.clone());
        panel.set_stale(self.stale_branches.clone());
        panel
    }

    /// Read a side window's list on a background thread, so opening the
    /// repository and refreshing after an action draw without waiting for
    /// the branch, commit, and stash lists. The window keeps its rows
    /// until the new ones arrive.
    fn load_slot_in_background(&mut self, slot: usize) {
        let Some(panel) = self.overview[slot].as_mut() else {
            return;
        };
        let Some(request) = panel.load_request(&self.root, self.history_filter.as_ref()) else {
            panel.refresh(&self.root, self.history_filter.as_ref());
            return;
        };
        let tab = tab_of(panel);
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(request.run());
        });
        self.slot_jobs[slot] = Some((tab, receiver));
    }

    /// Show side window lists that finished loading.
    fn tick_slots(&mut self) {
        for slot in 0..self.slot_jobs.len() {
            let Some((_, receiver)) = &self.slot_jobs[slot] else {
                continue;
            };
            match receiver.try_recv() {
                Ok(items) => self.apply_slot(slot, items),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.slot_jobs[slot] = None,
            }
        }
    }

    /// Wait for a side window's list, before keys act on its rows.
    fn settle_slot(&mut self, slot: usize) {
        if let Some((_, receiver)) = &self.slot_jobs[slot] {
            match receiver.recv() {
                Ok(items) => self.apply_slot(slot, items),
                Err(_) => self.slot_jobs[slot] = None,
            }
        }
    }

    fn apply_slot(&mut self, slot: usize, items: io::Result<Vec<Item>>) {
        let Some((tab, _)) = self.slot_jobs[slot].take() else {
            return;
        };
        // The window may show another tab by now.
        if let Some(panel) = self.overview[slot].as_mut()
            && tab_of(panel) == tab
        {
            panel.apply_items(items);
        }
    }

    /// LazyGit-style window keys: Alt+1-5 focus a window and h/l or ←/→
    /// cycle through them from anywhere. Pressing the focused window's key
    /// again, or `[`/`]`, cycles its tabs. Returns the window to focus and,
    /// for a side window, the tab to show.
    fn window_for_key(&self, key: KeyEvent) -> Option<(usize, Option<Tab>)> {
        let current_tab = match &self.panel {
            Some(panel) => Some(tab_of(panel)),
            None => self.slot().map(|slot| self.slot_tab(slot)),
        };
        let window = self.current_window().unwrap_or(FILES);
        let side_tab = |window: usize| {
            window
                .checked_sub(FIRST_SIDE)
                .map(|slot| self.slot_tab(slot))
        };
        let step_tab = |forward: bool| -> Option<(usize, Option<Tab>)> {
            let tabs = self.tabs_of(window);
            let index = tabs
                .iter()
                .position(|tab| Some(tab) == current_tab.as_ref())?;
            let next = if forward {
                (index + 1) % tabs.len()
            } else {
                (index + tabs.len() - 1) % tabs.len()
            };
            (tabs.len() > 1).then(|| (window, Some(tabs[next].clone())))
        };
        if let Some(target) = View::window_from_key(key) {
            if target == window && target >= FIRST_SIDE {
                return step_tab(true).or(Some((window, current_tab)));
            }
            // Return to the tab the window was left on.
            return Some((target, side_tab(target)));
        }
        if let Some(step @ ('[' | ']')) = typed_character(key) {
            return step_tab(step == ']');
        }
        let right = match (key.code, typed_character(key)) {
            (KeyCode::Right, _) if key.modifiers.is_empty() => true,
            (KeyCode::Left, _) if key.modifiers.is_empty() => false,
            (_, Some('l')) if HL_SWITCHES_WINDOWS => true,
            (_, Some('h')) if HL_SWITCHES_WINDOWS => false,
            _ => return None,
        };
        let count = git_ui::WINDOWS.len();
        let next = if right {
            (window + 1) % count
        } else {
            (window + count - 1) % count
        };
        Some((next, side_tab(next)))
    }

    /// Focus an overview window, showing `tab` in a side window, and leave
    /// any zoomed panel.
    fn open_window(&mut self, window: usize, tab: Option<Tab>) {
        self.message = None;
        self.diff_focus = false;
        self.unzoom();
        self.focus = window.min(git_ui::WINDOWS.len() - 1);
        if let (Some(tab), Some(slot)) = (tab, self.slot())
            && self.overview[slot]
                .as_ref()
                .is_none_or(|panel| tab_of(panel) != tab)
        {
            self.overview[slot] = Some(self.pending_panel(&tab));
            self.load_slot_in_background(slot);
        }
    }

    /// The tab names of the window `panel` belongs to, with the current one
    /// marked, for its box title.
    fn tab_titles(&self, window: usize, panel: &Panel) -> Vec<(String, bool)> {
        let current = tab_of(panel);
        let tabs = self.tabs_of(window);
        if tabs.len() < 2 {
            return Vec::new();
        }
        tabs.into_iter()
            .map(|tab| {
                let name = match (&tab.0, &tab.1) {
                    (View::Branches, _) => "Local".to_owned(),
                    (View::RemoteBranches, Some(remote)) => git::label(remote),
                    (View::Commits, _) => "Recent commits".to_owned(),
                    (view, _) => view.title().to_owned(),
                };
                (name, tab == current)
            })
            .collect()
    }

    /// Show the focused overview window full screen with all its actions.
    fn zoom(&mut self) {
        let Some(slot) = self.slot().filter(|_| self.panel.is_none()) else {
            return;
        };
        self.ensure_slot(slot);
        self.settle_slot(slot);
        self.panel = self.overview[slot].take();
        self.zoomed = Some(slot);
    }

    /// LazyGit's Enter in a side window: open the selection's child list
    /// (commit or stash files, a branch's commits, a remote's branches).
    /// Esc from that list returns straight to the overview.
    fn drill(&mut self) {
        let Some(panel) = self.slot().and_then(|slot| self.overview[slot].as_ref()) else {
            return;
        };
        let view = panel.item_view();
        let Some(item) = panel.selected().cloned() else {
            return;
        };
        self.zoom();
        let depth = self.parent_panels.len();
        self.activate(view, item);
        self.drilled = self.parent_panels.len() > depth;
        if !self.drilled && self.zoomed.is_some() && self.parent_panels.is_empty() {
            let focus = self.focus;
            self.unzoom();
            self.focus = focus;
        }
    }

    /// Close every full-screen panel, returning a zoomed window to the
    /// overview.
    fn unzoom(&mut self) {
        self.drilled = false;
        let mut stack = std::mem::take(&mut self.parent_panels);
        stack.extend(self.panel.take());
        for panel in &stack {
            self.remember_selection(panel);
        }
        // The zoomed window sits at the bottom, below any child panels such
        // as commit files.
        if let Some(slot) = self.zoomed.take()
            && let Some(panel) = stack.into_iter().next()
            && View::window(Some(panel.view)) == Some(slot + FIRST_SIDE)
        {
            self.overview[slot] = Some(panel);
        }
    }

    fn remember_selection(&mut self, panel: &Panel) {
        if let Some(item) = panel.selected() {
            self.panel_selections.insert(panel.view, item.id.clone());
        } else {
            self.panel_selections.remove(&panel.view);
        }
    }

    /// The panel receiving keys: a full-screen panel, or the focused
    /// overview window.
    fn active_panel_mut(&mut self) -> Option<&mut Panel> {
        match self.slot() {
            _ if self.panel.is_some() => self.panel.as_mut(),
            Some(slot) => self.overview[slot].as_mut(),
            None => None,
        }
    }

    /// Text input owns the keyboard, so `Ctrl+W` is not a window command.
    fn typing(&self) -> bool {
        self.custom.as_ref().is_some_and(Form::editing)
            || self.commit_form.is_some()
            || self.shell_input.is_some()
            || self.actions.as_ref().is_some_and(Actions::editing)
            || self.active_panel().is_some_and(Panel::typing)
            || self.patch.as_ref().is_some_and(Patch::typing)
            || (self.panel.is_none()
                && self.focus == FILES
                && self.diff_search.as_ref().is_some_and(|(_, typing)| *typing))
    }

    /// Whether the main view on the right has focus: a panel's preview, or
    /// the line-staging view of a changed file.
    fn main_focused(&self) -> bool {
        self.patch.is_some()
            || self.files_diff_focused()
            || self.active_panel().is_some_and(Panel::preview_focused)
    }

    /// The files window's diff viewer has focus (Tab from the files list).
    fn files_diff_focused(&self) -> bool {
        self.diff_focus && self.panel.is_none() && self.focus == FILES
    }

    /// Move focus between a window's list and the main view on the right.
    /// The files window's main view is line staging, as Enter opens it.
    fn focus_main(&mut self, focus: bool) {
        if !focus && self.patch.is_some() {
            self.patch = None;
            self.patch_commit = None;
            return;
        }
        if let Some(panel) = self.active_panel_mut() {
            panel.set_preview_focus(focus);
        } else if self.focus == FILES && self.panel.is_none() {
            // The files window's main view is its diff viewer; Enter
            // still opens line staging.
            self.diff_focus = focus;
        }
    }

    /// The next or previous window, as `l`/`h` move between them.
    fn step_window(&mut self, forward: bool) {
        let code = if forward {
            KeyCode::Right
        } else {
            KeyCode::Left
        };
        if let Some(tab) = self.window_for_key(KeyEvent::new(code, KeyModifiers::NONE)) {
            self.open_window(tab.0, tab.1);
        }
    }

    /// The key after `Ctrl+W`, as in Vim: `h`/`l` move between the window's
    /// list and the main view, `j`/`k` to the next or previous window, `w`
    /// and `W` cycle through every list and main view, `p` returns to the
    /// other of the two.
    fn window_command(&mut self, key: KeyEvent) {
        let command = if control(key, 'w') {
            Some('w')
        } else {
            match key.code {
                KeyCode::Left => Some('h'),
                KeyCode::Right => Some('l'),
                KeyCode::Up => Some('k'),
                KeyCode::Down => Some('j'),
                _ => typed_character(key),
            }
        };
        let in_main = self.main_focused();
        // The status window's main view takes no keys, so cycling skips it;
        // the files window's is its diff viewer.
        let files = self.active_panel().is_none() && self.focus != FILES;
        match command {
            Some('l') => self.focus_main(true),
            Some('h') => self.focus_main(false),
            Some('p') => self.focus_main(!in_main),
            Some(direction @ ('j' | 'k')) => {
                self.focus_main(false);
                self.step_window(direction == 'j');
            }
            Some('w') if in_main || files => {
                self.focus_main(false);
                self.step_window(true);
            }
            Some('w') => self.focus_main(true),
            Some('W') if in_main => self.focus_main(false),
            Some('W') => {
                self.step_window(false);
                if self.active_panel().is_some() || self.focus == FILES {
                    self.focus_main(true);
                }
            }
            _ => {}
        }
    }

    /// Tab and Shift+Tab move between the windows on screen. A full-screen
    /// list (a zoomed window, commit files) has only its list and main view,
    /// so Tab switches between those two. At full size (`+`) the lists are
    /// hidden, so Tab goes to the main view and stays there. Otherwise Tab
    /// cycles the overview like `Ctrl+W w` / `Ctrl+W W`.
    fn tab(&mut self, forward: bool) {
        if self.screen == ScreenMode::Full {
            self.focus_main(true);
            return;
        }
        if let Some(panel) = &self.panel {
            if panel.view != View::Help {
                let in_main = self.main_focused();
                self.focus_main(!in_main);
            }
            return;
        }
        let step = if forward { 'w' } else { 'W' };
        self.window_command(KeyEvent::new(KeyCode::Char(step), KeyModifiers::NONE));
    }

    fn active_panel(&self) -> Option<&Panel> {
        self.panel
            .as_ref()
            .or_else(|| self.slot().and_then(|slot| self.overview[slot].as_ref()))
    }

    fn open_menu(&mut self) {
        self.actions = Some(match self.active_panel() {
            Some(panel) => Actions::new(
                Some(panel.item_view()),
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
        self.unzoom();
        // Reload the commits window with the new filter.
        self.overview[1] = None;
        self.open_panel(View::Commits);
    }

    pub fn take_foreground(&mut self) -> Option<(Command, String)> {
        self.foreground.take()
    }

    /// Whether the last key asked for settings (macOS Option+S).
    pub fn take_settings_request(&mut self) -> bool {
        std::mem::take(&mut self.settings_requested)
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
        let mut success = success.to_owned();
        match self.stage_resolved_conflicts() {
            Ok(0) => {}
            Ok(staged) => {
                success = format!("{success} · staged {staged} resolved file(s)");
            }
            Err(error) => {
                self.finish(Err(error), "");
                return;
            }
        }
        self.finish(result, &success);
    }

    /// LazyGit's `autoStageResolvedConflicts` after an editor or merge tool
    /// returns: stage content conflicts (both modified or both added) whose
    /// file no longer has conflict markers. Other conflicts, such as
    /// modified/deleted, are left for the user. Returns how many were staged.
    fn stage_resolved_conflicts(&mut self) -> io::Result<usize> {
        if !self.config.auto_stage_conflicts {
            return Ok(0);
        }
        let Some(status) = &self.status else {
            return Ok(0);
        };
        let resolved: Vec<PathBuf> = status
            .changes
            .iter()
            .filter(|change| matches!((change.index, change.working), ('U', 'U') | ('A', 'A')))
            .filter(|change| conflicts::resolved_outside(&self.root, &change.path))
            .map(|change| change.path.clone())
            .collect();
        if resolved.is_empty() {
            return Ok(0);
        }
        git::literal_command(&self.root)
            .args(["add", "--"])
            .args(&resolved)
            .output()
            .and_then(git::checked)
            .map_err(|error| io::Error::other(format!("Staging resolved files failed: {error}")))?;
        Ok(resolved.len())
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
        self.patch.as_ref().is_some_and(Patch::typing)
            || self.blame.as_ref().is_some_and(crate::blame::Blame::typing)
            || self.custom.as_ref().is_some_and(Form::editing)
            || self.commit_form.is_some()
            || self.shell_input.is_some()
            || self.actions.as_ref().is_some_and(Actions::editing)
            || self.panel.as_ref().is_some_and(Panel::editing)
            || (self.panel.is_none()
                && self.focus == FILES
                && self.diff_search.as_ref().is_some_and(|(_, typing)| *typing))
            || (self.panel.is_none()
                && self
                    .slot()
                    .and_then(|slot| self.overview[slot].as_ref())
                    .is_some_and(Panel::editing))
    }

    pub fn running_command(&self) -> bool {
        self.command_log.running()
    }

    /// Load previews deferred while the selection moved.
    pub fn tick_previews(&mut self) {
        if let Some(blame) = &mut self.blame
            && let Err((error, closed)) = blame.tick()
        {
            if closed {
                self.blame = None;
            }
            self.message = Some((error, Color::Yellow));
        }
        self.tick_stage();
        self.tick_refresh();
        self.tick_diff();
        self.tick_slots();
        self.tick_stale_branches();
        // Only the shown preview is computed; the others wait until their
        // window is focused.
        let focused = self.slot().filter(|_| self.panel.is_none());
        if let Some(panel) = self
            .panel
            .as_mut()
            .or_else(|| focused.and_then(|slot| self.overview[slot].as_mut()))
        {
            panel.ensure_preview(&self.root);
        }
        for panel in self
            .panel
            .iter_mut()
            .chain(self.overview.iter_mut().flatten())
        {
            panel.tick(&self.root);
        }
    }

    /// Whether a deferred preview is waiting, so the event loop wakes soon.
    pub fn preview_pending(&self) -> bool {
        self.panel
            .iter()
            .chain(self.overview.iter().flatten())
            .any(Panel::preview_pending)
            || self.slot_jobs.iter().any(Option::is_some)
            || self.stage_job.is_some()
            || self.refresh_job.is_some()
            || self.diff_job.is_some()
            || self
                .blame
                .as_ref()
                .is_some_and(crate::blame::Blame::pending)
    }

    pub fn tick_command_log(&mut self) {
        if let Some(completion) = self.command_log.tick() {
            self.custom_output = completion.popup.map(|(title, text)| (title, text, 0));
            let success = completion
                .success
                .unwrap_or_else(|| "Custom command finished".into());
            let local_branches =
                completion.result.is_ok() && std::mem::take(&mut self.show_local_branches);
            self.show_local_branches = false;
            // `finish` starts a refresh on another thread; its result runs
            // the rest in `after_refresh`.
            self.finish(completion.result, &success);
            self.after_command = Some(AfterCommand {
                check_for_conflicts: completion.check_for_conflicts,
                local_branches,
            });
        }
    }

    /// The steps a finished background command left for the fresh status.
    fn after_refresh(&mut self) {
        let Some(after) = self.after_command.take() else {
            return;
        };
        if after.local_branches {
            self.return_to_local_branches();
        }
        if after.check_for_conflicts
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
            && self.recent.is_none()
            && self.blame.is_none()
            && self.refresh_job.is_none()
        {
            self.refresh_in_background(true);
        }
    }

    /// `/` searches the diff on the right like Vim or `less`: type a
    /// keyword, Enter jumps to the first match, `n`/`N` go to the next or
    /// previous one, Esc clears. Returns whether the key was used.
    fn handle_diff_search(&mut self, key: KeyEvent) -> bool {
        if let Some((query, typing @ true)) = &mut self.diff_search {
            match key.code {
                KeyCode::Esc => self.diff_search = None,
                KeyCode::Enter if query.is_empty() => self.diff_search = None,
                KeyCode::Enter => {
                    *typing = false;
                    self.jump_to_match(true, true);
                }
                KeyCode::Backspace => {
                    query.pop();
                }
                _ => {
                    if let Some(ch) = typed_character(key) {
                        query.push(ch);
                    }
                }
            }
            return true;
        }
        match (key.code, typed_character(key)) {
            (_, Some('/')) => {
                self.diff_search = Some((String::new(), true));
                true
            }
            (_, Some(ch @ ('n' | 'N'))) if self.diff_search.is_some() => {
                self.jump_to_match(ch == 'n', false);
                true
            }
            (KeyCode::Esc, _) if self.diff_search.is_some() => {
                self.diff_search = None;
                self.message = None;
                true
            }
            _ => false,
        }
    }

    /// Scroll the files diff to its next or previous file; false when
    /// there is none further that way.
    fn jump_diff_file(&mut self, forward: bool) -> bool {
        let rows = self
            .diff_render
            .rows(self.diff_version, self.diff_width, || {
                self.diff.iter().map(String::as_str)
            });
        match git::file_header_row(rows, self.offset, self.page, forward) {
            Some(row) => {
                self.offset = row;
                true
            }
            None => false,
        }
    }

    /// Scroll a single file's diff to its next or previous changed block,
    /// such as one `F` (show the whole file) leaves scattered far apart;
    /// false when there is none further that way.
    fn jump_diff_change(&mut self, forward: bool) -> bool {
        let rows = self
            .diff_render
            .rows(self.diff_version, self.diff_width, || {
                self.diff.iter().map(String::as_str)
            });
        match git::change_row(rows, self.offset, self.page, forward) {
            Some(row) => {
                self.offset = row;
                true
            }
            None => false,
        }
    }

    /// Rows of the rendered diff that contain the search query.
    fn search_matches(&mut self) -> Vec<usize> {
        let Some((query, _)) = &self.diff_search else {
            return Vec::new();
        };
        let query = query.to_lowercase();
        let rows = self
            .diff_render
            .rows(self.diff_version, self.diff_width, || {
                self.diff.iter().map(String::as_str)
            });
        git::matching_rows(rows, &query)
    }

    /// Scroll to the next (or previous) match, wrapping around. `start`
    /// includes a match on the current top row.
    fn jump_to_match(&mut self, forward: bool, start: bool) {
        let matches = self.search_matches();
        let query = self.diff_search.as_ref().map_or("", |(query, _)| query);
        if matches.is_empty() {
            self.message = Some((
                format!("No matches for “{}”", git::label(query)),
                Color::Yellow,
            ));
            return;
        }
        // The current match sits a third of the way down the pane.
        let lead = self.page / 3;
        let current = self.offset + lead;
        let next = if forward {
            matches
                .iter()
                .position(|&row| if start { row >= current } else { row > current })
                .unwrap_or(0)
        } else {
            matches
                .iter()
                .rposition(|&row| row < current)
                .unwrap_or(matches.len() - 1)
        };
        self.offset = matches[next].saturating_sub(lead);
        self.message = Some((
            format!(
                "/{} · match {}/{} · n next · N previous · Esc clear",
                git::label(query),
                next + 1,
                matches.len()
            ),
            Color::Cyan,
        ));
    }

    /// Discard the selected files' changes (a file, a directory's files, or
    /// a `v` range). Everything: unstage, restore tracked paths from HEAD,
    /// and delete paths HEAD doesn't have. Unstaged only: restore the
    /// worktree from the index and delete untracked paths.
    fn discard(&mut self, unstaged_only: bool) -> io::Result<()> {
        let status = self
            .status
            .as_ref()
            .ok_or_else(|| io::Error::other("Repository status is unavailable"))?;
        let targets = self.files.targets(&status.changes);
        if targets.is_empty() {
            return Err(io::Error::other("Select a changed file"));
        }
        if targets.iter().any(|change| change.conflicted()) {
            return Err(io::Error::other(
                "Resolve conflicts before discarding these files",
            ));
        }
        let mut restore = Vec::new();
        let mut remove = Vec::new();
        let mut unstage = Vec::new();
        for change in targets {
            let path = change.path.clone();
            if change.untracked() {
                remove.push(path);
            } else if unstaged_only {
                if change.working != '.' {
                    restore.push(path);
                }
            } else {
                unstage.push(path.clone());
                if let Some(original) = change.previous_path() {
                    unstage.push(original.to_path_buf());
                    restore.push(original.to_path_buf());
                    remove.push(path);
                } else if matches!(change.index, 'A' | 'C') {
                    remove.push(path);
                } else {
                    restore.push(path);
                }
            }
        }
        let run = |log: &mut Log, args: &[&str], paths: &[PathBuf], label: &str| {
            if paths.is_empty() {
                return Ok(());
            }
            log.run_git(
                git::literal_command(&self.root)
                    .args(args)
                    .arg("--")
                    .args(paths),
                label,
            )
            .map(|_| ())
        };
        let mut log = std::mem::take(&mut self.command_log);
        let result = (|| {
            run(
                &mut log,
                &["restore", "--staged"],
                &unstage,
                "Unstage discarded files",
            )?;
            let restore_args: &[&str] = if unstaged_only {
                &["restore", "--worktree"]
            } else {
                &["restore", "--source=HEAD", "--worktree"]
            };
            run(&mut log, restore_args, &restore, "Discard file changes")?;
            run(&mut log, &["clean", "-f"], &remove, "Delete new files")
        })();
        self.command_log = log;
        result
    }

    /// LazyGit's one-key actions on the selection of the active panel:
    /// Space checks out a branch, commit, or tag, or applies a stash; in the
    /// stash, `g` pops, `d` drops, and `s` creates a stash. Returns whether
    /// the key was used.
    /// The pending rebase step selected in the commits, as its position in
    /// the todo and the commit it names.
    fn selected_step(&self) -> Option<(usize, String)> {
        let item = self.active_panel()?.selected()?;
        Some((item.step?, item.name.clone()))
    }

    /// LazyGit's keys on a stopped rebase's pending steps: change what a
    /// step does, or move it, through `git rebase --edit-todo`.
    fn step_shortcut(&mut self, key: KeyEvent) -> bool {
        let Some((step, id)) = self.selected_step() else {
            return false;
        };
        let change = if control(key, 'j') {
            "down"
        } else if control(key, 'k') {
            "up"
        } else {
            match typed_character(key) {
                Some('p') => "pick",
                Some('s') => "squash",
                Some('u') => "fixup",
                Some('e') => "edit",
                Some('d') => "drop",
                _ => return false,
            }
        };
        let result = rebase::edit_step(&self.root, step, &id, change).and_then(|mut command| {
            self.command_log
                .run_git(&mut command, &format!("Rebase step: {change}"))
                .map(drop)
        });
        self.finish(result, "Rebase plan updated");
        true
    }

    fn panel_shortcut(&mut self, view: View, key: KeyEvent) -> bool {
        if view == View::Commits && self.step_shortcut(key) {
            return true;
        }
        if view == View::Commits {
            let label = if control(key, 'j') {
                Some("Move selected commits down")
            } else if control(key, 'k') {
                Some("Move selected commits up")
            } else {
                None
            };
            if let Some(label) = label {
                self.quick_action(label);
                return true;
            }
        }
        let Some(ch) = typed_character(key) else {
            return false;
        };
        if ch == 'n'
            && matches!(
                view,
                View::Branches
                    | View::RemoteBranches
                    | View::Tags
                    | View::Commits
                    | View::SubCommits
                    | View::Reflog
            )
            && !self.active_panel().is_some_and(Panel::finding)
        {
            self.quick_action(actions::NEW_BRANCH);
            return true;
        }
        let label = match (view, ch) {
            // LazyGit's commit keys.
            (View::Commits, 's') => "Squash selected commits into the commit below",
            (View::Commits, 'u') => {
                "Fixup selected commits into the commit below (keep its message)"
            }
            (View::Commits, 'S') => "Apply fixup commits above this commit (autosquash)",
            (View::Commits, 'r') => "Reword commit",
            (View::Commits, 'R') => "Reword commit with editor",
            (View::Commits, 'd') => "Drop selected commits (rewrite history)",
            (View::Commits, 'e') => "Edit commit (stop the rebase here)",
            (View::Commits, 'F') => "Create a fixup commit from staged changes",
            (View::Commits, 'A') => "Amend an older commit with staged changes",
            (View::Commits | View::SubCommits, 't') => "Revert selected commits",
            (View::Commits | View::SubCommits, 'T') => "Create tag at commit",
            (View::Commits, 'a') => {
                if let Some(panel) = self.active_panel() {
                    if self.history_filter.is_some() {
                        self.message = Some((
                            "Not available while history is filtered · Ctrl+S to clear the filter"
                                .into(),
                            Color::Yellow,
                        ));
                        return true;
                    }
                    self.actions = Some(Actions::author(
                        Rc::clone(&self.config),
                        panel.selected().cloned(),
                        panel.selected_commits(),
                    ));
                }
                return true;
            }
            (View::Branches | View::RemoteBranches, ' ') => {
                if let Some(item) = self.active_panel().and_then(Panel::selected).cloned() {
                    self.checkout(&item);
                }
                return true;
            }
            (View::Commits | View::SubCommits | View::Reflog, ' ') => {
                "Check out commit (detached HEAD)"
            }
            (View::Tags, ' ') => "Check out tag (detached HEAD)",
            // A remote has nothing to check out: Space opens its branches
            // like Enter.
            // Space on a remote shows its branches under it, as a tree.
            (View::Remotes, ' ') => {
                let root = self.root.clone();
                let panel = match self.panel.as_mut() {
                    Some(panel) => Some(panel),
                    None => self.slot().and_then(|slot| self.overview[slot].as_mut()),
                };
                if let Some(panel) = panel {
                    panel.toggle_remote(&root);
                }
                return true;
            }
            // LazyGit's `d`: delete the local branch (never a remote one).
            (View::Branches, 'd') => {
                let Some(item) = self.active_panel().and_then(Panel::selected).cloned() else {
                    return true;
                };
                if item.head {
                    self.message = Some((
                        "You can't delete the checked-out branch; switch to another one first"
                            .into(),
                        Color::Yellow,
                    ));
                } else {
                    self.actions = Some(Actions::delete_branch(Rc::clone(&self.config), item));
                }
                return true;
            }
            // `D`: delete the branch on its remote (a local branch's upstream,
            // or a remote branch), never main, master, the configured main
            // branches, or the remote's default branch.
            (View::Branches | View::RemoteBranches, 'D') => {
                let Some(item) = self.active_panel().and_then(Panel::selected).cloned() else {
                    return true;
                };
                match git::remote_branch(&self.root, &item.id) {
                    Ok(Some((remote, branch)))
                        if git::protected_remote_branch(
                            &self.root,
                            &remote,
                            &branch,
                            &self.config.main_branches,
                        ) =>
                    {
                        self.message = Some((
                            format!(
                                "{remote}/{branch} is protected; yaan never deletes it on the remote"
                            ),
                            Color::Yellow,
                        ));
                    }
                    Ok(Some((remote, branch))) => {
                        // Offer the local branch too, unless it is checked out.
                        let local = item.id.starts_with("refs/heads/") && !item.head;
                        self.actions = Some(Actions::delete_remote_branch(
                            Rc::clone(&self.config),
                            item,
                            &remote,
                            &branch,
                            local,
                        ));
                    }
                    Ok(None) => {
                        self.message = Some((
                            "This branch has no upstream on a remote; d deletes it locally".into(),
                            Color::Yellow,
                        ));
                    }
                    Err(error) => self.message = Some((error.to_string(), Color::Red)),
                }
                return true;
            }
            // LazyGit's `M`: merge the branch into the current one, or rebase.
            (View::Branches | View::RemoteBranches, 'M') => {
                let Some(item) = self.active_panel().and_then(Panel::selected).cloned() else {
                    return true;
                };
                if item.head {
                    self.message = Some((
                        "Select a branch other than the current one to merge".into(),
                        Color::Yellow,
                    ));
                    return true;
                }
                match rebase::branch(&self.root) {
                    Ok(current) => {
                        self.actions =
                            Some(Actions::merge(item, &current, Rc::clone(&self.config)));
                    }
                    Err(error) => self.finish(Err(error), "Merged"),
                }
                return true;
            }
            (View::Stash, ' ') => "Apply stash (keep stash)",
            (View::Stash, 'g') => "Pop stash",
            (View::Stash, 'd') => "Drop stash",
            (View::Stash, 's') => "Create a stash including untracked files",
            _ => return false,
        };
        self.quick_action(label);
        true
    }

    /// Run a menu action by label without browsing the menu; prompts and
    /// confirmations still appear.
    fn quick_action(&mut self, label: &str) {
        self.open_menu();
        let Some(actions) = &mut self.actions else {
            return;
        };
        match actions.choose(label) {
            None => {
                self.actions = None;
                self.message = Some((format!("{label} is not available here"), Color::Yellow));
            }
            Some(actions::Action::Run(request)) => {
                self.actions = None;
                self.run_action(*request);
            }
            Some(_) => {}
        }
    }

    /// Switch to the selected branch (LazyGit's Space).
    fn checkout(&mut self, item: &Item) {
        if item.head {
            return;
        }
        // A remote branch already checked out locally under its own name
        // switches to that local branch, as in LazyGit; otherwise a new
        // local branch tracks it.
        let local = item
            .id
            .strip_prefix("refs/remotes/")
            .and_then(|_| {
                git::remotes(&self.root).into_iter().find_map(|remote| {
                    item.name
                        .strip_prefix(&format!("{remote}/"))
                        .map(str::to_owned)
                })
            })
            .filter(|local| {
                git::text(
                    &self.root,
                    [
                        "rev-parse",
                        "--verify",
                        "--quiet",
                        &format!("refs/heads/{local}"),
                    ],
                )
                .is_ok()
            });
        let args = match &local {
            Some(local) => vec!["switch", "--", local.as_str()],
            None if item.id.starts_with("refs/remotes/") => {
                vec!["switch", "--track", "--", &item.name]
            }
            None => vec!["switch", "--", &item.name],
        };
        let mut command = git::command(&self.root);
        command.args(args).env("GIT_TERMINAL_PROMPT", "0");
        // Switching rewrites the whole working tree, which can take a while
        // on a large repository; run it off the UI thread with a spinner
        // instead of blocking every redraw until it is done.
        let name = item.name.clone();
        match self.run_in_background(
            command,
            format!("Switching to {name}"),
            format!("Switched to {name}"),
            false,
        ) {
            Ok(()) => self.show_local_branches = item.id.starts_with("refs/remotes/"),
            Err(error) => self.finish(Err(error), "Switched branch"),
        }
    }

    /// After a remote branch was checked out: the branches window on its
    /// Local tab, where the checked-out branch leads the list.
    fn return_to_local_branches(&mut self) {
        let window = git_ui::FIRST_SIDE;
        let on_remote = self
            .parent_panels
            .iter()
            .chain(self.panel.iter())
            .any(|panel| matches!(panel.view, View::RemoteBranches | View::Remotes))
            || self.overview[window - git_ui::FIRST_SIDE]
                .as_ref()
                .is_some_and(|panel| matches!(panel.view, View::RemoteBranches | View::Remotes));
        if !on_remote {
            return;
        }
        self.panel_selections.remove(&View::Branches);
        let message = self.message.take();
        self.open_window(window, Some((View::Branches, None)));
        self.message = message;
    }

    fn activate(&mut self, view: View, item: Item) {
        match view {
            // LazyGit: Enter lists a branch's commits; Space checks it out.
            View::Branches | View::RemoteBranches => self.open_scoped_panel(View::SubCommits),
            View::Worktrees => self.switch_root(&PathBuf::from(&item.id)),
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
        if self.history_filter.is_some() && request.operation.rewrites_history() {
            self.message = Some((
                "Not available while history is filtered · Ctrl+S to clear the filter".into(),
                Color::Yellow,
            ));
            return;
        }
        // An action chosen from an overview window runs with that window
        // zoomed so it has the same context as in the full panel, then
        // returns to the overview unless it opened a child panel.
        let from_overview = self.panel.is_none() && self.slot().is_some();
        if from_overview {
            self.zoom();
        }
        let result = self.execute_action(&request);
        if result.is_ok() && !request.commits.is_empty() {
            for panel in self
                .panel
                .iter_mut()
                .chain(self.overview.iter_mut().flatten())
            {
                panel.clear_range(&self.root);
            }
        }
        if from_overview && self.parent_panels.is_empty() && self.zoomed.is_some() {
            let focus = self.focus;
            self.unzoom();
            self.focus = focus;
        }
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
            Operation::FilterMessage => {
                let pattern = request.value.trim();
                if pattern.is_empty() {
                    return Err(io::Error::other(
                        "Enter text or a Git pattern to search for",
                    ));
                }
                self.set_history_filter(HistoryFilter::Message(pattern.to_owned()));
            }
            Operation::FilterDate => {
                let filter = HistoryFilter::date(&request.value).ok_or_else(|| {
                    io::Error::other("Enter a date range, e.g. 2026-01-01..2026-06-30")
                })?;
                self.set_history_filter(filter);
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
                let mut args = request.args(tokens)?;
                if tokens.starts_with(&["merge", "--no-edit"]) {
                    // `git.merging.args`, such as `--ff-only` or `--no-ff`.
                    args.splice(1..1, self.config.merging_args.iter().cloned());
                }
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
                // Switching branches (or to a detached commit) rewrites the
                // whole working tree, which can take a while on a large
                // repository; run it off the UI thread with a spinner
                // instead of blocking every redraw until it is done.
                if tokens[0] == "switch" || matches!(tokens, ["checkout", "--detach", "$ref"]) {
                    let name =
                        target.map_or_else(|| request.label.clone(), |item| item.name.clone());
                    self.run_in_background(
                        command,
                        format!("Switching to {name}"),
                        format!("Switched to {name}"),
                        false,
                    )?;
                    return Ok(None);
                }
                // A merge also rewrites the working tree and can conflict,
                // so it gets the same background spinner, with a message
                // naming both branches, and the post-merge conflict check.
                if tokens[0] == "merge" && tokens.contains(&"$ref") {
                    let name =
                        target.map_or_else(|| request.label.clone(), |item| item.name.clone());
                    let current = rebase::branch(&self.root).ok();
                    let describe = |verb: &str| match &current {
                        Some(current) => format!("{verb} {name} into {current}"),
                        None => format!("{verb} {name}"),
                    };
                    // Checked up front so the finish message can say there
                    // was nothing to do, instead of claiming a merge
                    // happened when Git's own answer would be "Already up
                    // to date."
                    let already_merged = target.is_some_and(|item| {
                        git::is_ancestor(&self.root, &item.id, "HEAD").unwrap_or(false)
                    });
                    let success = if already_merged {
                        match &current {
                            Some(current) => format!("{name} is already merged into {current}"),
                            None => format!("{name} is already merged"),
                        }
                    } else {
                        describe("Merged")
                    };
                    self.run_in_background(command, describe("Merging"), success, true)?;
                    return Ok(None);
                }
                let output = self.command_log.run_git(&mut command, &request.label)?;
                let output = String::from_utf8_lossy(&output).trim().to_owned();
                return Ok(Some(output));
            }
            Operation::Push => {
                let branch = rebase::branch(&self.root)?;
                if let Some(suggestion) = git::suggested_upstream(&self.root, &branch)? {
                    self.actions = Some(Actions::push_set_upstream(
                        suggestion,
                        Rc::clone(&self.config),
                    ));
                    return Ok(None);
                }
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
                self.run_in_background(
                    command,
                    format!("Pushing {branch}"),
                    format!("Pushed {branch}"),
                    false,
                )?;
            }
            Operation::DeleteRemoteBranch { local } => {
                let item = target.ok_or_else(|| io::Error::other("Select a branch"))?;
                let (remote, branch) = git::remote_branch(&self.root, &item.id)?
                    .ok_or_else(|| io::Error::other("The branch has no upstream on a remote"))?;
                // Checked again here: the menu could be stale.
                if git::protected_remote_branch(
                    &self.root,
                    &remote,
                    &branch,
                    &self.config.main_branches,
                ) {
                    return Err(io::Error::other(format!(
                        "{remote}/{branch} is protected; yaan never deletes it on the remote"
                    )));
                }
                if local {
                    // Merged only, and before the remote branch goes, so Git
                    // still compares it with its upstream.
                    git::checked(
                        git::literal_command(&self.root)
                            .args(["branch", "-d", "--", &item.name])
                            .output()?,
                    )
                    .map_err(|error| {
                        io::Error::other(format!(
                            "Kept both branches: the local branch is not merged ({error})"
                        ))
                    })?;
                }
                let mut command = git::literal_command(&self.root);
                command.args(["push", &remote, "--delete", &format!("refs/heads/{branch}")]);
                self.run_in_background(
                    command,
                    format!("Deleting {remote}/{branch}"),
                    format!("Deleted {remote}/{branch}"),
                    false,
                )?;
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
                // Stay in the TUI like `p`/`P`: a spinner, then a message.
                let pushing = matches!(request.operation, Operation::PushSetUpstream);
                let (label, success) = if pushing {
                    (
                        format!("Pushing {branch} to {remote}/{destination}"),
                        format!("Pushed {branch} to {remote}/{destination}"),
                    )
                } else {
                    (
                        format!("Pulling {remote}/{destination}"),
                        format!("Pulled {remote}/{destination}"),
                    )
                };
                if pushing {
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
                self.run_in_background(command, label, success, !pushing)?;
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
            Operation::EditRebasePlan => {
                let label = "Rebase plan saved";
                self.foreground = Some((rebase::edit_plan(&self.root)?, label.into()));
            }
            Operation::AbortMergeToUpstream => {
                if git::operation(&self.root) != Some(git::Operation::Merge) {
                    return Err(io::Error::other("No merge in progress"));
                }
                let upstream = git::text(
                    &self.root,
                    [
                        "rev-parse",
                        "--abbrev-ref",
                        "--symbolic-full-name",
                        "@{upstream}",
                    ],
                )
                .map_err(|_| io::Error::other("This branch has no upstream to reset to"))?;
                self.command_log.run_git(
                    git::command(&self.root).args(["merge", "--abort"]),
                    &request.label,
                )?;
                self.command_log
                    .run_git(
                        git::command(&self.root).args(["reset", "--hard", "@{upstream}", "--"]),
                        &request.label,
                    )
                    .map_err(|error| {
                        io::Error::other(format!(
                            "Merge aborted, but the reset to {upstream} failed:\n{error}"
                        ))
                    })?;
                return Ok(Some(format!("Merge aborted; reset to {upstream}")));
            }
            Operation::SquashMergeCommit => {
                let source = target.ok_or_else(|| io::Error::other("Select a branch"))?;
                self.command_log.run_git(
                    git::command(&self.root).args(["merge", "--squash", "--", &source.id]),
                    &request.label,
                )?;
                // The message is Git's SQUASH_MSG, which lists the squashed commits.
                self.command_log
                    .run_git(
                        git::command(&self.root)
                            .args(["commit", "--no-edit"])
                            .env("GIT_EDITOR", "true"),
                        &request.label,
                    )
                    .map_err(|error| {
                        io::Error::other(format!(
                            "Squashed {} into the index, but the commit failed:\n{error}",
                            source.name
                        ))
                    })?;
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
                if action == "reword" {
                    self.commit_form = Some(crate::commit_form::Form::reword(
                        &self.root,
                        &self.config,
                        id,
                    )?);
                    self.message = None;
                } else {
                    rebase::amend_commit(&self.root, id)?;
                }
            }
            Operation::ResetAuthor | Operation::SetAuthor | Operation::AddCoAuthorToCommits => {
                let change = match request.operation {
                    Operation::ResetAuthor => rebase::AuthorChange::Reset,
                    Operation::SetAuthor => rebase::AuthorChange::Set(request.value.clone()),
                    _ => rebase::AuthorChange::AddCoAuthor(request.value.clone()),
                };
                let mut commits = request.commits.clone();
                if commits.is_empty() {
                    commits.extend(target.map(|item| item.id.clone()));
                }
                let mut command = rebase::amend_author(&self.root, &commits, &change)?;
                self.command_log.run_git(&mut command, &request.label)?;
            }
            Operation::Discard { unstaged_only } => self.discard(unstaged_only)?,
            // Handled where the popup returns, since it leaves the repository.
            Operation::Quit => {}
            Operation::UndoResolution => self.undo_resolution()?,
            Operation::StageAllAndCommit { skip_hooks } => self.stage_all_and_commit(skip_hooks)?,
            Operation::NukeWorkingTree => {
                let mut command = git::command(&self.root);
                command.args(["reset", "--hard", "--quiet"]);
                self.command_log.run_git(&mut command, &request.label)?;
                let mut command = git::command(&self.root);
                command.args(["clean", "-fd"]);
                self.command_log.run_git(&mut command, &request.label)?;
            }
            Operation::FilterFiles(filter) => {
                self.files.filter = filter;
                self.files.clear_range();
                self.rebuild_files();
                return Ok(Some(match filter.name() {
                    Some(name) => format!("Showing only {name} files · Ctrl+B to change"),
                    None => "Showing all files".into(),
                }));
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
            Operation::Squash { fixup } => {
                let commits = selected_or_target(request)?;
                let mut command = rebase::squash(&self.root, &commits, fixup)?;
                self.command_log.run_git(&mut command, &request.label)?;
            }
            Operation::MoveCommits { down } => {
                let commits = selected_or_target(request)?;
                let mut command = rebase::move_commits(&self.root, &commits, down)?;
                self.command_log.run_git(&mut command, &request.label)?;
                // Keep the moved commits selected, as LazyGit does.
                if let Some(panel) = self.active_panel_mut() {
                    panel.shift_selection(if down { 1 } else { -1 });
                }
            }
            Operation::ApplyFixups => {
                let target = target.ok_or_else(|| io::Error::other("Select a commit"))?;
                let mut command = rebase::apply_fixups(&self.root, &target.id)?;
                self.command_log.run_git(&mut command, &request.label)?;
            }
            Operation::EditCommit => {
                let target = target.ok_or_else(|| io::Error::other("Select a commit"))?;
                let mut command = rebase::edit_commit(&self.root, &target.id)?;
                self.command_log.run_git(&mut command, &request.label)?;
                return Ok(Some(
                    "Stopped at the commit · amend it, then continue the rebase from the menu (m)"
                        .into(),
                ));
            }
            Operation::RewordEditor => {
                let target = target.ok_or_else(|| io::Error::other("Select a commit"))?;
                let message =
                    git::text(&self.root, ["show", "-s", "--format=%B", &target.id, "--"])?;
                self.foreground = Some((
                    rebase::reword(&self.root, &target.id, &message, true)?,
                    "Reworded commit".into(),
                ));
            }
            Operation::SyncMainBranch => self.sync_main_branch()?,
            Operation::HardResetAutostash => {
                let target = target.ok_or_else(|| io::Error::other("Select a commit"))?;
                return self.hard_reset_autostash(&target.id).map(Some);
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
            Operation::MovePatchToIndex | Operation::MovePatchToCommit => {
                let selection = self
                    .historical_selection
                    .take()
                    .ok_or_else(|| io::Error::other("No historical patch selected"))?;
                let revision = self
                    .patch_commit
                    .clone()
                    .ok_or_else(|| io::Error::other("No commit selected"))?;
                let result = if matches!(request.operation, Operation::MovePatchToIndex) {
                    rebase::move_patch_to_index(&self.root, &revision, &selection)
                } else {
                    rebase::move_patch(&self.root, &revision, request.value.trim(), &selection)
                };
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

    /// Reset hard to `revision`, carrying local changes across in a stash
    /// that is popped afterwards. A pop that conflicts keeps the stash.
    fn hard_reset_autostash(&mut self, revision: &str) -> io::Result<String> {
        let dirty = !git::status(&self.root, true)?.changes.is_empty();
        if dirty {
            self.command_log.run_git(
                git::command(&self.root).args([
                    "stash",
                    "push",
                    "--include-untracked",
                    "-m",
                    "yaan: autostash before hard reset",
                ]),
                "Stash local changes",
            )?;
        }
        if let Err(error) = self.command_log.run_git(
            git::command(&self.root).args(["reset", "--hard", revision, "--"]),
            "Hard reset",
        ) {
            if dirty {
                let _ = self.command_log.run_git(
                    git::command(&self.root).args(["stash", "pop"]),
                    "Restore local changes",
                );
            }
            return Err(error);
        }
        if !dirty {
            return Ok("Hard reset".into());
        }
        match self.command_log.run_git(
            git::command(&self.root).args(["stash", "pop"]),
            "Restore local changes",
        ) {
            Ok(_) => Ok("Hard reset; local changes restored".into()),
            Err(error) => Err(io::Error::other(format!(
                "Hard reset done, but restoring local changes conflicted; they are kept in stash@{{0}}:\n{error}"
            ))),
        }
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
        // Full-screen panels first, then the live overview windows.
        let panels = self
            .panel
            .iter()
            .chain(self.parent_panels.iter().rev())
            .chain(self.overview.iter().flatten());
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
                    &self.stale_branches,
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
        let view = self.active_panel().map(|panel| panel.view);
        let target = if let Some(panel) = self.active_panel() {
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

    /// The files window's selection as a diff to show.
    fn diff_key(&self) -> Option<DiffKey> {
        let row = self.files.selected()?;
        Some(match self.selected() {
            Some(change) => DiffKey {
                path: change.path.clone(),
                directory: false,
                side: self.side,
            },
            None => DiffKey {
                path: row.path.clone(),
                directory: true,
                side: self.side,
            },
        })
    }

    /// Show the selection's diff: from the cache at once, otherwise read on
    /// a background thread while the last diff stays on screen.
    fn show_diff(&mut self) {
        let key = self.diff_key();
        self.diff_wanted = key.clone();
        let Some(key) = key else {
            self.set_diff(None, Vec::new());
            return;
        };
        if let Some(lines) = self.diff_cache.get(&key).cloned() {
            self.set_diff(Some(key), lines);
        } else if self.diff_job.is_none() && !self.spawn_diff(key.clone()) {
            self.set_diff(Some(key), Vec::new());
        }
    }

    fn set_diff(&mut self, key: Option<DiffKey>, lines: Vec<String>) {
        // A new selection starts at the top; the same one, refreshed, keeps
        // its scroll position.
        if key != self.diff_shown {
            self.offset = 0;
        }
        if key != self.diff_shown || lines != self.diff {
            self.diff = lines;
            self.diff_version += 1;
        }
        self.diff_shown = key;
    }

    /// Cached diffs are stale after a refresh or new diff options.
    fn invalidate_diffs(&mut self) {
        self.diff_cache.clear();
        self.diff_generation += 1;
    }

    /// Read `key`'s diff on a background thread; false when the file is no
    /// longer listed.
    fn spawn_diff(&mut self, key: DiffKey) -> bool {
        let change = if key.directory {
            None
        } else {
            match self.status.as_ref().and_then(|status| {
                status
                    .changes
                    .iter()
                    .find(|change| change.path == key.path)
                    .cloned()
            }) {
                Some(change) => Some(change),
                None => return false,
            }
        };
        let root = self.root.clone();
        let options = self.diff_options;
        let (path, side) = (key.path.clone(), key.side);
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let diff = match &change {
                Some(change) => git::diff(&root, change, side, options),
                None => git::directory_diff(&root, &path, side, options),
            };
            let _ = sender.send(diff_text(diff));
        });
        self.diff_job = Some((key, self.diff_generation, receiver));
        true
    }

    /// Take a finished diff read: cache it, show it if it is still wanted,
    /// then read the wanted diff or prefetch a neighbor's.
    fn finish_diff(&mut self, key: DiffKey, generation: u64, lines: Vec<String>) {
        if generation == self.diff_generation {
            if self.diff_cache.len() >= 64 {
                self.diff_cache.clear();
            }
            self.diff_cache.insert(key.clone(), lines.clone());
            if self.diff_wanted.as_ref() == Some(&key) {
                self.set_diff(Some(key), lines);
            }
        }
        if let Some(wanted) = self.diff_wanted.clone()
            && self.diff_shown.as_ref() != Some(&wanted)
        {
            match self.diff_cache.get(&wanted).cloned() {
                Some(lines) => self.set_diff(Some(wanted), lines),
                None => {
                    if !self.spawn_diff(wanted.clone()) {
                        self.set_diff(Some(wanted), Vec::new());
                    }
                }
            }
            return;
        }
        // Read the next and previous files ahead, so `j`/`k` find them
        // cached.
        let selected = self.files.nav.state.selected().unwrap_or_default();
        for index in [selected + 1, selected.wrapping_sub(1)] {
            if let Some(key) = self.file_diff_key(index)
                && !self.diff_cache.contains_key(&key)
                && self.spawn_diff(key)
            {
                return;
            }
        }
    }

    /// The diff a file row would show when selected (directories are not
    /// read ahead).
    fn file_diff_key(&self, index: usize) -> Option<DiffKey> {
        let change = self
            .status
            .as_ref()?
            .changes
            .get(self.files.rows.get(index)?.change?)?;
        let side = if change.has_staged() && change.working == '.' {
            DiffSide::Staged
        } else {
            DiffSide::Unstaged
        };
        Some(DiffKey {
            path: change.path.clone(),
            directory: false,
            side,
        })
    }

    fn tick_diff(&mut self) {
        let Some((key, generation, receiver)) = &self.diff_job else {
            return;
        };
        match receiver.try_recv() {
            Ok(lines) => {
                let (key, generation) = (key.clone(), *generation);
                self.diff_job = None;
                self.finish_diff(key, generation, lines);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.diff_job = None,
        }
    }

    /// Wait until the wanted diff is shown, for keys that act on it.
    fn settle_diff(&mut self) {
        while let Some(wanted) = self.diff_wanted.clone()
            && self.diff_shown.as_ref() != Some(&wanted)
        {
            if let Some(lines) = self.diff_cache.get(&wanted).cloned() {
                self.set_diff(Some(wanted), lines);
                return;
            }
            if self.diff_job.is_none() && !self.spawn_diff(wanted.clone()) {
                self.set_diff(Some(wanted), Vec::new());
                return;
            }
            let Some((key, generation, receiver)) = self.diff_job.take() else {
                return;
            };
            match receiver.recv() {
                Ok(lines) => self.finish_diff(key, generation, lines),
                Err(_) => return,
            }
        }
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
        let mut command = match git::stage_command(&self.root, &targets, side) {
            Ok(command) => command,
            Err(error) => return self.finish(Err(error), success),
        };
        let paths: Vec<PathBuf> = targets.iter().map(|change| change.path.clone()).collect();
        // Show the expected result now; Git's answer replaces it when the
        // command and the status read after it finish.
        if let Some(status) = &mut self.status {
            for change in &mut status.changes {
                if paths.contains(&change.path) {
                    change.assume_staged(side == DiffSide::Unstaged);
                }
            }
            self.files.rebuild(&status.changes, None);
        }
        let root = self.root.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let output = command.output();
            let _ = sender.send((output, Snapshot::read(&root)));
        });
        self.stage_job = Some(StageJob {
            receiver,
            action,
            success,
            side,
        });
    }

    /// Finish a background stage or unstage that has completed.
    fn tick_stage(&mut self) {
        if let Some(job) = &self.stage_job {
            match job.receiver.try_recv() {
                Ok(result) => self.apply_stage(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.stage_job = None,
            }
        }
    }

    /// Wait for a background stage or unstage, before anything reads the
    /// status or runs another command.
    fn settle_stage(&mut self) {
        if let Some(job) = &self.stage_job {
            match job.receiver.recv() {
                Ok(result) => self.apply_stage(result),
                Err(_) => self.stage_job = None,
            }
        }
    }

    fn apply_stage(&mut self, (output, snapshot): (io::Result<std::process::Output>, Snapshot)) {
        let Some(job) = self.stage_job.take() else {
            return;
        };
        let result = self.command_log.record(job.action, output).map(|_| ());
        if result.is_ok() {
            self.side = match job.side {
                DiffSide::Staged => DiffSide::Unstaged,
                DiffSide::Unstaged => DiffSide::Staged,
            };
        }
        self.message = Some(match result {
            Ok(()) => (job.success.into(), Color::Green),
            Err(error) => (error.to_string(), Color::Red),
        });
        // Staging changes no branch, commit, or stash.
        self.apply_status(snapshot, false);
    }

    fn open_patch(&mut self) {
        self.patch_commit = None;
        let Some(change) = self.selected() else {
            return;
        };
        if change.conflicted() {
            let path = change.path.clone();
            if self.open_conflict(&path) {
                self.message = None;
            }
            return;
        }
        match Patch::load(&self.root, change, self.side) {
            Ok(patch) => self.patch = Some(patch),
            Err(error) => self.message = Some((error.to_string(), Color::Yellow)),
        }
    }

    fn open_blame(&mut self, revision: Option<&str>, path: &str) {
        self.blame = Some(crate::blame::Blame::open(&self.root, revision, path));
        self.message = None;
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
        if let Some(pager) = self
            .config
            .pagers
            .get(self.pager_index)
            .or(self.config.pager.as_ref())
        {
            command.env("GIT_PAGER", pager);
        }
        // Git's default `LESS=FRX` quits at once when the diff fits on one
        // screen, and yaan's redraw then hides it: keep less open until `q`.
        if std::env::var_os("LESS").is_none() {
            command.env("LESS", "R");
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
        let scrolls = matches!(
            key.code,
            KeyCode::PageUp | KeyCode::PageDown | KeyCode::Char('J' | 'K')
        ) || control(key, 'u')
            || control(key, 'd');
        if !scrolls {
            return false;
        }
        // A count typed before a scroll key multiplies it (`12J`).
        let count = self.files.nav.count.take().unwrap_or(1);
        let page = self.page.saturating_mul(count);
        let half_page = (self.page / 2).max(1).saturating_mul(count);
        let step = self.config.scroll_height.saturating_mul(count);
        let max = self
            .diff_rows
            .max(self.diff.len())
            .saturating_sub(self.page);
        self.offset = match key.code {
            KeyCode::PageUp => self.offset.saturating_sub(page),
            KeyCode::PageDown => self.offset.saturating_add(page).min(max),
            _ if control(key, 'u') => self.offset.saturating_sub(half_page),
            _ if control(key, 'd') => self.offset.saturating_add(half_page).min(max),
            // LazyGit's keys for scrolling the main view.
            KeyCode::Char('J') => self.offset.saturating_add(step).min(max),
            _ => self.offset.saturating_sub(step),
        };
        true
    }

    /// At full size (`+` twice) the list is hidden, so you read the diff:
    /// `j`/`k` scroll it, `gg`/`G` go to its top or bottom, and `]`/`[`
    /// show the next or previous file (or commit, branch, stash). At half
    /// size the list is still on screen and keeps its keys: `+` only makes
    /// the diff bigger.
    fn zoomed_key(&mut self, key: KeyEvent) -> bool {
        let diff_focus = self.files_diff_focused();
        if self.screen != ScreenMode::Full && !diff_focus {
            return false;
        }
        // Esc leaves the diff viewer for the list (after a search or a
        // bigger size are cleared).
        if diff_focus
            && key.code == KeyCode::Esc
            && self.diff_search.is_none()
            && self.screen == self.start_screen
        {
            self.diff_focus = false;
            return true;
        }
        let typed = typed_character(key);
        let down = matches!(key.code, KeyCode::Down) || typed == Some('j');
        let up = matches!(key.code, KeyCode::Up) || typed == Some('k');
        let step = match typed {
            Some(']') => Some(true),
            Some('[') => Some(false),
            _ => None,
        };
        let top = typed == Some('g');
        let bottom = typed == Some('G');
        if !(down || up || top || bottom || step.is_some()) {
            return false;
        }
        if self.panel.is_none() && self.focus == FILES {
            let count = self.files.nav.count.take().unwrap_or(1);
            let max = self
                .diff_rows
                .max(self.diff.len())
                .saturating_sub(self.page);
            if let Some(forward) = step {
                // Skip directory rows: only files have a diff.
                let rows = &self.files.rows;
                let current = self.files.nav.state.selected().unwrap_or_default();
                let next = if forward {
                    (current + 1..rows.len()).find(|&index| rows[index].change.is_some())
                } else {
                    (0..current)
                        .rev()
                        .find(|&index| rows[index].change.is_some())
                };
                if let Some(next) = next {
                    self.files.nav.select(next, rows.len());
                    self.choose_diff_side();
                    self.show_diff();
                }
            } else if top {
                self.offset = 0;
            } else if bottom {
                self.offset = max;
            } else if down {
                self.offset = self.offset.saturating_add(count).min(max);
            } else {
                self.offset = self.offset.saturating_sub(count);
            }
            return true;
        }
        // The branches window splits Local from Remotes and Tags; `]`/`[`
        // switch between them here too, instead of scrolling rows one
        // branch at a time like every other full-size window.
        if step.is_some()
            && matches!(
                self.active_panel().map(|panel| panel.view),
                Some(View::Branches | View::RemoteBranches | View::Remotes | View::Tags)
            )
            && let Some(target) = self.window_for_key(key)
        {
            self.open_window(target.0, target.1);
            return true;
        }
        let Some(panel) = self.active_panel_mut() else {
            return false;
        };
        if panel.editing() {
            return false;
        }
        match step {
            Some(forward) => panel.scroll_list(if forward { 1 } else { -1 }),
            None if top => panel.scroll_preview(-i32::from(i16::MAX)),
            None if bottom => panel.scroll_preview(i32::from(i16::MAX)),
            None => panel.scroll_preview(if down { 1 } else { -1 }),
        }
        true
    }

    fn change_diff_options(&mut self, key: KeyEvent) -> bool {
        // `Ctrl+W` is Vim's window prefix here, so whitespace is Alt+W (on
        // macOS, Option+W types `∑`).
        let whitespace = (key.code == KeyCode::Char('w') && key.modifiers == KeyModifiers::ALT)
            || typed_character(key) == Some('∑');
        // `F` shows whole files, except in the commits window, where it is
        // LazyGit's fixup commit; Alt+F works there too (Option+F types `ƒ`).
        let in_commits = self
            .active_panel()
            .is_some_and(|panel| panel.item_view() == View::Commits);
        let options = &mut self.diff_options;
        let full_file = (key.code == KeyCode::Char('f') && key.modifiers == KeyModifiers::ALT)
            || typed_character(key) == Some('ƒ')
            || (typed_character(key) == Some('F') && !in_commits);
        let label = if whitespace {
            options.ignore_whitespace = !options.ignore_whitespace;
            if options.ignore_whitespace {
                "Ignoring whitespace in diffs"
            } else {
                "Showing whitespace changes in diffs"
            }
            .to_owned()
        } else if full_file {
            options.full_file = !options.full_file;
            if options.full_file {
                format!(
                    "Showing whole files (up to {} lines around each change)",
                    git::FULL_FILE_CONTEXT
                )
            } else {
                "Showing only the changes in diffs".to_owned()
            }
        } else if let Some(ch @ ('{' | '}')) = typed_character(key) {
            options.full_file = false;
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
            self.invalidate_diffs();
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
        // Tests never touch the real clipboard.
        #[cfg(test)]
        {
            tests::CLIPBOARD.with(|clipboard| *clipboard.borrow_mut() = Some(text.to_owned()));
            return Ok(());
        }
        #[cfg_attr(test, allow(unreachable_code))]
        let mut command = if cfg!(target_os = "macos") {
            Command::new("pbcopy")
        } else if env::var_os("WAYLAND_DISPLAY").is_some() || env::var_os("DISPLAY").is_none() {
            Command::new("wl-copy")
        } else {
            let mut xclip = Command::new("xclip");
            xclip.args(["-selection", "clipboard"]);
            xclip
        };
        // Without a clipboard tool (over SSH, say), ask the terminal to copy.
        let mut child = match command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return osc52_copy(text),
            Err(error) => return Err(error),
        };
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
        if let Some(target) = form.reword_target() {
            let editor = matches!(action, Action::Editor);
            if matches!(action, Action::Commit | Action::Editor) {
                match rebase::reword(&self.root, target, &form.final_message(), editor) {
                    Ok(command) if editor => {
                        self.foreground = Some((command, "Reworded commit".into()));
                    }
                    Ok(mut command) => {
                        let result = self
                            .command_log
                            .run_git(&mut command, "Reword commit")
                            .map(|_| ());
                        self.finish(result, "Reworded commit");
                    }
                    Err(error) => {
                        self.message = Some((error.to_string(), Color::Red));
                        self.commit_form = Some(form);
                    }
                }
            } else {
                self.message = None;
            }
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
    /// Handle a key; `true` leaves the repository (back to the workspace
    /// dashboard, or out of yaan when it was opened on its own).
    pub fn handle(&mut self, key: KeyEvent) -> bool {
        // A key ends the mouse selection's highlight.
        self.text_selection = None;
        let leave = self.handle_key(key);
        if !leave || !self.standalone || self.quit_confirmed {
            return leave;
        }
        if key.code == KeyCode::Esc && self.config.quit_on_top_level_return == Some(false) {
            return false;
        }
        if self.config.confirm_on_quit {
            self.actions = Some(Actions::confirm_quit(Rc::clone(&self.config)));
            return false;
        }
        true
    }

    fn handle_key(&mut self, key: KeyEvent) -> bool {
        // Moving through the files may go on while a stage, a refresh, or a
        // diff is read; anything else waits for the result first.
        let moving = matches!(
            key.code,
            KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End
        ) || typed_character(key).is_some_and(|ch| {
            matches!(
                ch,
                'j' | 'k' | 'g' | 'G' | '0'..='9' | ',' | '.' | '<' | '>'
            )
        });
        if !moving || self.focus != FILES {
            self.settle_pending();
        }
        if let Some(help) = &mut self.help {
            if let crate::keys::Outcome::Close = help.handle(key) {
                self.help = None;
            }
            return false;
        }
        // `?` in a view that takes the keys itself shows that view's keys.
        if typed_character(key) == Some('?') {
            let context = if self.patch.as_ref().is_some_and(|patch| !patch.typing()) {
                Some("Line staging")
            } else if self.blame.as_ref().is_some_and(|blame| !blame.typing()) {
                Some("Blame")
            } else {
                None
            };
            if context.is_some() {
                self.help = Some(crate::keys::Help::new(context));
                return false;
            }
        }
        // Keys in a side window act on its current rows.
        if let Some(slot) = self.slot() {
            self.settle_slot(slot);
        }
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
                    self.conflict_flow = false;
                    self.message = None;
                }
                conflicts::Action::MergeTool => {
                    let mut command = git::literal_command(&self.root);
                    command.args(["mergetool", "--"]).arg(&conflict.path);
                    self.conflict = None;
                    self.foreground = Some((command, "Returned from the merge tool".into()));
                }
                conflicts::Action::Edit => {
                    let path = self.root.join(&conflict.path);
                    if conflict.dirty() && !self.save_conflict(true) {
                        return false;
                    }
                    self.conflict = None;
                    let mut command = self.config.editor(&self.root);
                    command.arg(path);
                    self.foreground = Some((command, "Returned from editor".into()));
                }
                conflicts::Action::Write { close } => {
                    self.save_conflict(close);
                }
                conflicts::Action::Help => {
                    self.help = Some(crate::keys::Help::new(Some("Merge conflicts")));
                }
                conflicts::Action::Step(forward) => {
                    // The editor refuses `}` with unwritten changes.
                    let current = conflict.path.clone();
                    self.conflict_flow = false;
                    self.step_conflict(&current, forward);
                }
            }
            return false;
        }
        if let Some(blame) = &mut self.blame {
            match blame.handle(key) {
                Ok(crate::blame::Action::Stay) => self.message = None,
                Ok(crate::blame::Action::Close) => {
                    self.blame = None;
                    self.message = None;
                }
                Err(error) => self.message = Some((error, Color::Yellow)),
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
        if self.recent.is_some() {
            self.handle_recent(key);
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
        // `+`/`_` grow or shrink the diff/preview, the same in every view.
        if !self.typing()
            && self.actions.is_none()
            && self.custom.is_none()
            && self.patch.is_none()
            && self.conflict.is_none()
            && self.blame.is_none()
            && self.help.is_none()
            && let Some(ch @ ('+' | '_')) = typed_character(key)
        {
            self.screen = self.screen.step(ch == '+');
            return false;
        }
        if let Some(actions) = &mut self.actions {
            match actions.handle(key) {
                actions::Action::Stay => {}
                actions::Action::Close => {
                    self.actions = None;
                    self.historical_selection = None;
                }
                actions::Action::Run(request) if matches!(request.operation, Operation::Quit) => {
                    self.actions = None;
                    self.quit_confirmed = true;
                    return true;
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
        if self.window_prefix {
            self.window_prefix = false;
            self.message = None;
            self.window_command(key);
            return false;
        }
        // In line staging, Tab still switches staged and unstaged.
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab)
            && !self.typing()
            && self.patch.is_none()
        {
            self.tab(key.code == KeyCode::Tab);
            return false;
        }
        if control(key, 'w') && !self.typing() {
            self.window_prefix = true;
            self.message = Some((
                "Ctrl+W · h list · l main view · j/k next/previous window · w/W cycle · p last"
                    .into(),
                Color::Cyan,
            ));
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

        // `W` wraps long diff lines, also while a right pane has focus.
        if !self.typing() && self.patch.is_none() && typed_character(key) == Some('W') {
            let label = if git::toggle_wrap_diffs() {
                "Wrapping long diff lines · W to stop"
            } else {
                "Not wrapping diff lines · W to wrap"
            };
            self.message = Some((label.into(), Color::Cyan));
            return false;
        }
        if !self.editing() {
            if crate::settings::is_option_key(key) {
                self.settings_requested = true;
                return false;
            }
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
            // A folder (or `/`) shows the diff of every file in it: `]`/`[`
            // scroll to the next or previous file, from the list or the diff.
            if let Some(forward) = match typed_character(key) {
                Some(']') => Some(true),
                Some('[') => Some(false),
                _ => None,
            } && self.panel.is_none()
                && self.focus == FILES
                && self
                    .files
                    .selected()
                    .is_some_and(|row| row.change.is_none())
            {
                let count = self.files.nav.count.take().unwrap_or(1).min(1000);
                for _ in 0..count {
                    if !self.jump_diff_file(forward) {
                        break;
                    }
                }
                return false;
            }
            // A single file with the whole file shown: `]`/`[` scroll to
            // its next or previous changed block instead, since the
            // changes can otherwise sit far apart in a large file.
            if let Some(forward) = match typed_character(key) {
                Some(']') => Some(true),
                Some('[') => Some(false),
                _ => None,
            } && self.panel.is_none()
                && self.focus == FILES
                && self.diff_options.full_file
                && self
                    .files
                    .selected()
                    .is_some_and(|row| row.change.is_some())
            {
                let count = self.files.nav.count.take().unwrap_or(1).min(1000);
                for _ in 0..count {
                    if !self.jump_diff_change(forward) {
                        break;
                    }
                }
                return false;
            }
            if self.zoomed_key(key) {
                return false;
            }
            if let Some(window) = self.window_for_key(key) {
                self.open_window(window.0, window.1);
                return false;
            }
            // `h`/`l` no longer move between windows (see
            // `HL_SWITCHES_WINDOWS`); swallow them so they do nothing.
            if !HL_SWITCHES_WINDOWS && matches!(typed_character(key), Some('h' | 'l')) {
                return false;
            }
            // `X` during a merge: abort it, or abort and reset to the upstream.
            if typed_character(key) == Some('X') {
                if self.active_operation == Some(git::Operation::Merge) {
                    let upstream = git::text(
                        &self.root,
                        [
                            "rev-parse",
                            "--abbrev-ref",
                            "--symbolic-full-name",
                            "@{upstream}",
                        ],
                    )
                    .ok();
                    self.actions = Some(Actions::abort_merge(
                        upstream.as_deref(),
                        Rc::clone(&self.config),
                    ));
                } else {
                    self.message = Some(("No merge in progress".into(), Color::Yellow));
                }
                return false;
            }
            if typed_character(key) == Some('f') {
                if let Err(error) = self.fetch_in_background() {
                    self.finish(Err(error), "Fetched");
                }
                return false;
            }
            // LazyGit: `p` pulls and `P` pushes from anywhere except a commit's
            // file list, where `p` builds a patch.
            let label = match typed_character(key) {
                // On a pending rebase step, `p` picks it (LazyGit).
                Some('p') if self.selected_step().is_some() => None,
                Some('p') => Some("Pull using Git config"),
                Some('P') => Some("Push current branch to upstream"),
                _ => None,
            };
            if label == Some("Pull using Git config")
                && self
                    .panel
                    .as_ref()
                    .is_none_or(|panel| panel.view != View::CommitFiles)
            {
                if let Err(error) = self.pull_in_background() {
                    self.finish(Err(error), "Pulled");
                }
                return false;
            }
            if let Some(label) = label
                && self
                    .panel
                    .as_ref()
                    .is_none_or(|panel| panel.view != View::CommitFiles)
                && let Some(request) = Actions::shortcut(label)
            {
                self.run_action(request);
                return false;
            }
        }
        // Esc leaves a larger right pane (`+`/`_`) before it clears a
        // filter, closes a panel, or leaves the repository.
        if key.code == KeyCode::Esc
            && self.screen != self.start_screen
            && !self.typing()
            && self.patch.is_none()
            && self.conflict.is_none()
            && self.blame.is_none()
            && !self
                .active_panel()
                .is_some_and(|panel| panel.preview_focused() && panel.searching_preview())
        {
            self.screen = self.start_screen;
            return false;
        }
        if let Some(panel) = &self.panel
            && !panel.editing()
        {
            let view = panel.item_view();
            if self.panel_shortcut(view, key) {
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
                && typed_character(key) == Some('B')
            {
                if let Some(item) = panel.selected().cloned() {
                    self.open_blame(item.revision.as_deref(), &item.id);
                }
                return false;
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
                        if self.parent_panels.is_empty()
                            && let Some(slot) = self.zoomed.take()
                        {
                            self.focus = slot + FIRST_SIDE;
                            self.overview[slot] = Some(panel);
                        }
                    }
                    self.panel = self.parent_panels.pop();
                    if let Some(parent) = &mut self.panel {
                        parent.set_diff_options(&self.root, self.diff_options);
                        parent.refresh(&self.root, self.history_filter.as_ref());
                    }
                    if std::mem::take(&mut self.drilled)
                        && self.parent_panels.is_empty()
                        && self.zoomed.is_some()
                    {
                        let focus = self.focus;
                        self.unzoom();
                        self.focus = focus;
                    }
                }
                git_ui::Action::Menu => self.open_menu(),
                git_ui::Action::Activate => {
                    if let Some(item) = panel.selected().cloned() {
                        let view = panel.item_view();
                        self.activate(view, item);
                    }
                }
            }
            return false;
        }
        if let Some(slot) = self.slot() {
            let panel = self.ensure_slot(slot);
            let view = panel.view;
            if !panel.editing()
                && let Some(ch) = typed_character(key)
                && match ch {
                    'o' => matches!(view, View::Branches | View::RemoteBranches),
                    'C' | 'B' => view == View::Commits,
                    'V' => !self.cherry_queue.is_empty(),
                    'R' => view == View::Branches && self.rebase_base.is_some(),
                    _ => false,
                }
            {
                // Keys that full-screen panels handle work in the overview
                // too: run them in the panel, then come back unless they
                // opened a child list (Esc then returns here).
                let focus = self.focus;
                self.zoom();
                let depth = self.parent_panels.len();
                let quit = self.handle(key);
                if self.parent_panels.len() > depth {
                    self.drilled = true;
                } else if self.parent_panels.is_empty() && self.zoomed.is_some() {
                    self.unzoom();
                    self.focus = focus;
                }
                return quit;
            }
            let panel = self.ensure_slot(slot);
            if !panel.editing() {
                // Window keys first: in the commits window `r`, `t`, and
                // `S` are LazyGit's commit keys, not panel letters.
                let view = panel.item_view();
                if self.panel_shortcut(view, key) {
                    return false;
                }
                if let Some(view) = View::from_key(key) {
                    self.open_panel(view);
                    return false;
                }
            }
            self.ensure_slot(slot);
            let Some(panel) = self.overview[slot].as_mut() else {
                return false;
            };
            // The overview only browses; Enter zooms in for actions and edits.
            match panel.handle(key, &self.root, self.history_filter.as_ref()) {
                git_ui::Action::Stay => {}
                git_ui::Action::Close => self.focus = FILES,
                git_ui::Action::Activate => self.drill(),
                git_ui::Action::Menu => self.open_menu(),
            }
            return false;
        }
        if self.focus == STATUS {
            if self.handle_status(key) {
                return false;
            }
            if let Some(view) = View::from_key(key) {
                self.open_panel(view);
                return false;
            }
            if control(key, 'r') {
                self.message = None;
                self.refresh();
                return false;
            }
            return matches!(
                (key.code, typed_character(key)),
                (KeyCode::Esc, _) | (_, Some('q'))
            );
        }
        if self.handle_diff_search(key) {
            return false;
        }
        if let Some(view) = View::from_key(key) {
            self.open_panel(view);
            return false;
        }
        if key.code == KeyCode::Esc {
            if self.files.filter != crate::files::FileFilter::All {
                self.files.filter = crate::files::FileFilter::All;
                self.rebuild_files();
                self.message = Some(("Showing all files".into(), Color::Green));
                return false;
            }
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
        if key.code == KeyCode::Enter {
            if self
                .files
                .selected()
                .is_some_and(|row| row.change.is_none())
            {
                self.files.toggle_dir();
                self.rebuild_files();
            } else {
                // LazyGit: Enter on a file focuses its diff for line staging
                // (or the conflict view for a conflicted file).
                self.open_patch();
            }
            return false;
        }
        match typed_character(key) {
            Some('q') => return true,
            Some('O') => self.open_pager(),
            Some('|') => self.cycle_pager(),
            Some('e') if let Some(change) = self.selected() => {
                let mut command = self.config.editor(&self.root);
                command.arg(self.root.join(&change.path));
                self.foreground = Some((command, "Returned from editor".into()));
            }
            Some('m') => self.open_menu(),
            Some('B') => {
                if let Some(path) = self
                    .selected()
                    .map(|change| change.path.to_string_lossy().into_owned())
                {
                    self.open_blame(None, &path);
                }
            }
            Some('V') if !self.cherry_queue.is_empty() => {
                self.actions = Some(Actions::cherry_queue(Rc::clone(&self.config)));
            }
            Some('d')
                if self.last_resolution.is_some()
                    || self
                        .status
                        .as_ref()
                        .is_some_and(|status| !status.changes.is_empty()) =>
            {
                // Name what is discarded: the file or directory, or the range.
                let target = if self.files.range().is_some() {
                    Item::file(Path::new("selected files"))
                } else {
                    self.files.selected().and_then(|row| Item::file(&row.path))
                };
                let changes = self
                    .status
                    .as_ref()
                    .map_or(&[][..], |status| &status.changes);
                let targets = self.files.targets(changes);
                let kind = DiscardKind::of(&targets);
                let subject = discard_subject(
                    self.files.range().is_some(),
                    self.files.selected(),
                    targets.len(),
                    kind,
                );
                let mut menu = Actions::discard(Rc::clone(&self.config), target, kind, subject);
                if self.last_resolution.is_some() {
                    menu.add_undo_resolution();
                }
                self.actions = Some(menu);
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
            Some('c') => self.commit_or_offer_stage_all(false),
            Some('a') => self.stage_all(),
            Some('D') => {
                self.actions = Some(Actions::reset_worktree(Rc::clone(&self.config)));
            }
            _ if key.code == KeyCode::Char('b')
                && key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                self.actions = Some(Actions::file_filter(
                    Rc::clone(&self.config),
                    self.files.filter,
                ));
            }
            _ => {}
        }
        false
    }

    /// LazyGit's `c` with nothing staged: offer to stage everything first
    /// (or do it without asking under `gui.skipNoStagedFilesWarning`).
    fn commit_or_offer_stage_all(&mut self, skip_hooks: bool) {
        let changes = self
            .status
            .as_ref()
            .map_or(&[][..], |status| &status.changes);
        if !changes.is_empty() && !changes.iter().any(git::Change::has_staged) {
            if changes.iter().any(git::Change::conflicted) {
                self.message = Some(("Resolve conflicts before committing".into(), Color::Yellow));
            } else if self.config.skip_no_staged_warning {
                if let Err(error) = self.stage_all_and_commit(skip_hooks) {
                    self.message = Some((error.to_string(), Color::Red));
                }
            } else {
                self.actions = Some(Actions::stage_all_and_commit(
                    Rc::clone(&self.config),
                    skip_hooks,
                ));
            }
            return;
        }
        if let Err(error) = self.open_commit_form(skip_hooks) {
            self.message = Some((error.to_string(), Color::Yellow));
        }
    }

    fn stage_all_and_commit(&mut self, skip_hooks: bool) -> io::Result<()> {
        let mut command = git::command(&self.root);
        command.args(["add", "--all"]);
        let result = self.command_log.run_git(&mut command, "Stage all files");
        self.refresh();
        result?;
        self.open_commit_form(skip_hooks)
    }

    /// LazyGit's `|`: switch to the next of `git.pagers`.
    fn cycle_pager(&mut self) {
        let pagers = &self.config.pagers;
        self.message = Some(if pagers.len() < 2 {
            (
                "Configure several git.pagers to cycle between them".into(),
                Color::Yellow,
            )
        } else {
            self.pager_index = (self.pager_index + 1) % pagers.len();
            (
                format!(
                    "Pager {}/{}: {} · O opens it",
                    self.pager_index + 1,
                    pagers.len(),
                    pagers[self.pager_index]
                ),
                Color::Green,
            )
        });
    }

    /// `:w` in the conflict editor (`close` for `:wq`). Once no conflict
    /// is left the file is staged (unless `autoStageResolvedConflicts` is
    /// off) and, after `:w`, the next conflicted file opens; with markers
    /// left, `:w` keeps editing. Returns whether the write worked.
    fn save_conflict(&mut self, close: bool) -> bool {
        let Some(conflict) = &mut self.conflict else {
            return false;
        };
        let saved = match conflict.save(&self.root) {
            Ok(saved) => saved,
            Err(error) => {
                conflict.notice = Some(format!("E: {error}"));
                return false;
            }
        };
        let path = conflict.path.clone();
        let remaining = saved.remaining;
        self.last_resolution = Some((path.clone(), saved.original, saved.written));
        if remaining > 0 {
            if close {
                self.conflict = None;
            } else {
                conflict.notice = Some(format!(
                    "\"{}\" written · {remaining} conflict{} left",
                    git::label(&path.to_string_lossy()),
                    if remaining == 1 { "" } else { "s" }
                ));
            }
            self.finish(
                Ok(()),
                &format!(
                    "Written; {remaining} conflict(s) left · Enter to keep resolving · d to undo"
                ),
            );
            return true;
        }
        self.conflict = None;
        if self.config.auto_stage_conflicts {
            let result = git::literal_command(&self.root)
                .args(["add", "--"])
                .arg(&path)
                .output()
                .and_then(git::checked)
                .map(|_| ())
                .map_err(|error| {
                    io::Error::other(format!("Resolution saved; staging failed: {error}"))
                });
            self.conflict_flow = result.is_ok() && !close;
            let unchanged = result.is_ok()
                && git::literal_command(&self.root)
                    .args(["diff", "--quiet", "HEAD", "--"])
                    .arg(&path)
                    .status()
                    .is_ok_and(|status| status.success());
            self.finish(
                result,
                if unchanged {
                    "✓ Resolved and staged · same as your branch, so nothing changes in it · d to undo"
                } else {
                    "✓ Resolved and staged · d to undo"
                },
            );
        } else {
            self.finish(
                Ok(()),
                "Resolution saved; stage the file when ready · d to undo",
            );
        }
        true
    }

    /// Undo the last saved conflict resolution and reopen the conflict.
    fn undo_resolution(&mut self) -> io::Result<()> {
        let (path, original, resolution) = self
            .last_resolution
            .take()
            .ok_or_else(|| io::Error::other("No conflict resolution to undo"))?;
        conflicts::undo_resolution(&self.root, &path, &original, &resolution)?;
        self.refresh();
        let changes = self
            .status
            .as_ref()
            .map_or(&[][..], |status| &status.changes);
        self.files.rebuild(changes, Some(&path));
        if let Ok(conflict) = Conflict::load(&self.root, &path) {
            self.conflict = Some(conflict);
        }
        Ok(())
    }

    /// A destructive confirmation is counting down: redraw it often.
    pub fn countdown(&self) -> bool {
        self.actions.as_ref().is_some_and(Actions::locked)
    }

    /// LazyGit's `a` in the files window: stage everything, or unstage
    /// everything when it is all staged already.
    fn stage_all(&mut self) {
        let Some(status) = &self.status else { return };
        if status.changes.is_empty() {
            return;
        }
        if status.changes.iter().any(git::Change::conflicted) {
            self.message = Some((
                "Resolve conflicts individually before staging all files".into(),
                Color::Yellow,
            ));
            return;
        }
        let unstaged = status.changes.iter().any(|change| change.working != '.');
        let mut command = git::command(&self.root);
        let (action, success) = if unstaged {
            command.args(["add", "--all"]);
            ("Stage all files", "Staged all files")
        } else {
            // Without a revision reset also works on an unborn branch.
            command.args(["reset", "--quiet"]);
            ("Unstage all files", "Unstaged all files")
        };
        let result = self.command_log.run_git(&mut command, action).map(|_| ());
        if result.is_ok() {
            self.side = if unstaged {
                DiffSide::Staged
            } else {
                DiffSide::Unstaged
            };
        }
        self.finish(result, success);
    }

    /// Open the conflict editor on `path`, selecting it in the files window
    /// and labelling the editor with the operation and file progress.
    fn open_conflict(&mut self, path: &Path) -> bool {
        match Conflict::load(&self.root, path) {
            Ok(mut conflict) => {
                conflict.context = self.conflict_context(path);
                if let Some(status) = &self.status {
                    self.files.rebuild(&status.changes, Some(path));
                }
                self.conflict = Some(conflict);
                true
            }
            Err(error) => {
                self.message = Some((
                    format!("{}: {error}", git::label(&path.to_string_lossy())),
                    Color::Yellow,
                ));
                false
            }
        }
    }

    /// Note conflicts resolved since the last status (by any means: the
    /// editor, staging, a merge tool, or Git itself), and keep resolved
    /// files in the list even when they now match the current branch.
    fn track_resolved(&mut self, status: &mut git::Status, operation: bool) {
        if !operation {
            if !self.resolved.is_empty() || self.status.is_none() {
                git::set_resolved_conflicts(&self.root, &[]);
            }
            self.resolved.clear();
            return;
        }
        let mut resolved = if self.status.is_none() {
            git::resolved_conflicts(&self.root)
        } else {
            self.resolved.clone()
        };
        // Files that conflicted before: in the last status, or, on opening,
        // the ones Git noted when the operation started.
        let was_conflicted = match &self.status {
            Some(old) => old
                .changes
                .iter()
                .filter(|change| change.conflicted())
                .map(|change| change.path.clone())
                .collect(),
            None => git::original_conflicts(&self.root),
        };
        for path in was_conflicted {
            let conflicted = status
                .changes
                .iter()
                .any(|change| change.path == path && change.conflicted());
            if !conflicted && !resolved.contains(&path) {
                resolved.push(path);
            }
        }
        for path in &resolved {
            if !status.changes.iter().any(|change| &change.path == path) {
                let at = status
                    .changes
                    .iter()
                    .position(|change| change.path > *path)
                    .unwrap_or(status.changes.len());
                status
                    .changes
                    .insert(at, git::Change::unchanged(path.clone()));
            }
        }
        if resolved != self.resolved {
            git::set_resolved_conflicts(&self.root, &resolved);
        }
        self.resolved = resolved;
    }

    /// The conflicted files, in status order.
    fn conflicted_paths(&self) -> Vec<PathBuf> {
        self.status.as_ref().map_or_else(Vec::new, |status| {
            status
                .changes
                .iter()
                .filter(|change| change.conflicted())
                .map(|change| change.path.clone())
                .collect()
        })
    }

    /// `Merge branch 'feature' into main · 3 conflicted files left`.
    fn conflict_context(&self, path: &Path) -> Option<String> {
        let paths = self.conflicted_paths();
        paths.iter().position(|other| other == path)?;
        let file = match paths.len() {
            1 => "last conflicted file".to_owned(),
            count => format!("{count} conflicted files left"),
        };
        let operation = match self.active_operation? {
            git::Operation::Merge => git::git_dir(&self.root)
                .and_then(|dir| std::fs::read_to_string(dir.join("MERGE_MSG")).ok())
                .and_then(|message| message.lines().next().map(git::label))
                .unwrap_or_else(|| "merge".into()),
            operation => operation.label().to_owned(),
        };
        Some(format!("{operation} · {file}"))
    }

    /// `]`/`[` in the conflict editor: the next or previous conflicted file
    /// after `current`, wrapping around.
    fn step_conflict(&mut self, current: &Path, forward: bool) {
        let paths = self.conflicted_paths();
        let position = paths.iter().position(|path| path == current);
        let count = paths.len();
        let candidates: Vec<PathBuf> = (1..=count)
            .map(|step| match (position, forward) {
                (Some(position), true) => (position + step) % count,
                (Some(position), false) => (position + count - step % count) % count,
                (None, _) => step - 1,
            })
            .map(|index| paths[index].clone())
            .filter(|path| path.as_path() != current)
            .collect();
        // Files the editor cannot show (deleted on one side, binary) are
        // skipped and named, so `]` never silently stays put.
        let mut skipped = Vec::new();
        for path in candidates {
            if self.open_conflict(&path) {
                if !skipped.is_empty()
                    && let Some(conflict) = &mut self.conflict
                {
                    conflict.notice = Some(format!(
                        "Skipped {} (no conflict markers: deleted on one side or binary; resolve it from the files list with d or m)",
                        skipped.join(", ")
                    ));
                }
                self.message = None;
                return;
            }
            skipped.push(git::label(&path.to_string_lossy()));
        }
        let text = if skipped.is_empty() {
            "No other conflicted files".to_owned()
        } else {
            format!(
                "No other file opens in the editor; {} need{} resolving from the files list (d or m)",
                skipped.join(", "),
                if skipped.len() == 1 { "s" } else { "" }
            )
        };
        match &mut self.conflict {
            Some(conflict) => conflict.notice = Some(text),
            None => self.message = Some((text, Color::Cyan)),
        }
    }

    pub fn finish(&mut self, result: io::Result<()>, success: &str) {
        self.message = Some(match result {
            Ok(()) => (success.into(), Color::Green),
            Err(error) => (error.to_string(), Color::Red),
        });
        self.refresh_in_background(true);
    }

    /// The list's share of the width, in percent: dragged, or from config.
    fn side_width(&self) -> Option<u16> {
        self.side_width.or(self.config.side_panel_width)
    }

    /// The right pane's text area (inside its border) and its first row on
    /// screen, when it shows a diff or details the mouse can select from.
    fn selectable_pane(&self) -> Option<(Rect, usize)> {
        let (area, top) = if let (Some((_, preview)), Some(panel)) = (self.hits.panel, &self.panel) {
            (preview, panel.preview_top())
        } else {
            let (_, main) = self.hits.overview?;
            match self.slot() {
                Some(slot) => (main, self.overview[slot].as_ref()?.preview_top()),
                None if self.focus == FILES => (main, self.offset),
                None => return None,
            }
        };
        let inner = Rect::new(
            area.x + 1,
            area.y + 1,
            area.width.saturating_sub(2),
            area.height.saturating_sub(2),
        );
        (inner.height > 0).then_some((inner, top))
    }

    /// Scroll the selectable pane by `lines` rows.
    fn scroll_selectable(&mut self, lines: i32) {
        if let Some(panel) = self.panel.as_mut() {
            panel.scroll_preview(lines);
        } else if let Some(slot) = self.slot() {
            if let Some(panel) = self.overview[slot].as_mut() {
                panel.scroll_preview(lines);
            }
        } else {
            self.offset = self.offset.saturating_add_signed(lines as isize);
        }
    }

    /// The selectable pane's rows `from..=to` as text.
    fn selectable_text(&self, from: usize, to: usize) -> String {
        if let Some(panel) = &self.panel {
            panel.preview_copy(from, to)
        } else if let Some(slot) = self.slot() {
            self.overview[slot]
                .as_ref()
                .map(|panel| panel.preview_copy(from, to))
                .unwrap_or_default()
        } else {
            self.diff_render.copy_text(from, to)
        }
    }

    /// Select lines in the diff or details on the right with the mouse:
    /// press, drag (past the edge to scroll), and release to copy them. A
    /// press that does not drag stays a plain click.
    fn select_with_mouse(&mut self, event: MouseEvent) -> bool {
        let Some((area, top)) = self.selectable_pane() else {
            self.text_selection = None;
            return false;
        };
        let row = |y: u16| {
            let y = y.clamp(area.y, area.bottom() - 1);
            top + usize::from(y - area.y)
        };
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                // Start a selection here; the click still focuses the pane.
                self.text_selection = contains(area, event.column, event.row).then(|| {
                    let at = row(event.row);
                    TextSelection {
                        anchor: at,
                        cursor: at,
                        dragging: true,
                    }
                });
                false
            }
            MouseEventKind::Drag(MouseButton::Left)
                if self.text_selection.is_some_and(|selection| selection.dragging) =>
            {
                // Past the top or bottom edge, scroll and keep selecting.
                let scroll = if event.row < area.y {
                    -1
                } else if event.row >= area.bottom() {
                    1
                } else {
                    0
                };
                let mut top = top;
                if scroll != 0 {
                    self.scroll_selectable(scroll);
                    top = top.saturating_add_signed(scroll as isize);
                }
                let at = if event.row < area.y {
                    top
                } else if event.row >= area.bottom() {
                    top + usize::from(area.height) - 1
                } else {
                    top + usize::from(event.row - area.y)
                };
                if let Some(selection) = &mut self.text_selection {
                    selection.cursor = at;
                }
                true
            }
            MouseEventKind::Up(MouseButton::Left)
                if self.text_selection.is_some_and(|selection| selection.dragging) =>
            {
                let selection = self.text_selection.take().unwrap_or_default();
                if selection.anchor == selection.cursor {
                    return true;
                }
                let (from, to) = selection.range();
                let text = self.selectable_text(from, to);
                let lines = text.lines().count();
                self.message = Some(match self.copy_to_clipboard(&text) {
                    Ok(()) => (
                        format!("Copied {lines} line{}", if lines == 1 { "" } else { "s" }),
                        Color::Green,
                    ),
                    Err(error) => (format!("Could not copy: {error}"), Color::Red),
                });
                // Keep it lit until the next key or click.
                self.text_selection = Some(TextSelection {
                    dragging: false,
                    ..selection
                });
                true
            }
            _ => false,
        }
    }

    /// Light up the rows picked with the mouse.
    fn draw_text_selection(&self, frame: &mut Frame) {
        let (Some(selection), Some((area, top))) = (self.text_selection, self.selectable_pane())
        else {
            return;
        };
        let (from, to) = selection.range();
        let style = crate::theme::get().selection(true);
        for y in area.y..area.bottom() {
            let row = top + usize::from(y - area.y);
            if (from..=to).contains(&row) {
                frame
                    .buffer_mut()
                    .set_style(Rect::new(area.x, y, area.width, 1), style);
            }
        }
    }

    /// Drag the files diff's scrollbar thumb, or click its track to jump
    /// there. Pressing on it starts a drag, moving scrolls, and releasing
    /// ends it.
    fn drag_diff_scrollbar(&mut self, event: MouseEvent) -> bool {
        let Some(track) = self.hits.diff_scrollbar else {
            self.scrollbar_dragging = false;
            return false;
        };
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) if contains(track, event.column, event.row) => {
                self.scrollbar_dragging = true;
                self.scroll_to_pointer(track, event.row);
                true
            }
            MouseEventKind::Drag(MouseButton::Left) if self.scrollbar_dragging => {
                self.scroll_to_pointer(track, event.row);
                true
            }
            MouseEventKind::Up(_) if self.scrollbar_dragging => {
                self.scrollbar_dragging = false;
                true
            }
            _ => false,
        }
    }

    /// Scroll the files diff so its offset matches `row`'s place in the
    /// scrollbar `track`, approximating the thumb as the full track height.
    fn scroll_to_pointer(&mut self, track: Rect, row: u16) {
        let max = self.diff_rows.saturating_sub(self.page);
        let height = f64::from(track.height.saturating_sub(1).max(1));
        let row = row.clamp(track.y, track.bottom().saturating_sub(1));
        let fraction = f64::from(row - track.y) / height;
        self.offset = (fraction * max as f64).round().min(max as f64).max(0.0) as usize;
    }

    /// Drag the border between the list and the right pane to resize them.
    /// Pressing on the border starts a drag, moving resizes (returning to
    /// normal size if the diff was bigger), and releasing ends it.
    fn resize_with_mouse(&mut self, event: MouseEvent) -> bool {
        let Some((body, list)) = self.hits.divider else {
            self.resizing = false;
            return false;
        };
        // Wide screens split side by side, narrow ones stack (see `layout`).
        let side_by_side = body.width >= 90;
        let (at, start, size, edge) = if side_by_side {
            (event.column, body.x, body.width, list.right())
        } else {
            (event.row, body.y, body.height, list.bottom())
        };
        match event.kind {
            MouseEventKind::Down(MouseButton::Left)
                if self.screen != ScreenMode::Full
                    && list.width > 0
                    && (edge.saturating_sub(1)..=edge).contains(&at)
                    && contains(body, event.column, event.row) =>
            {
                self.resizing = true;
                true
            }
            MouseEventKind::Drag(MouseButton::Left) if self.resizing && size > 0 => {
                let percent = (u32::from(at.saturating_sub(start)) * 100 / u32::from(size)) as u16;
                self.side_width = Some(percent.clamp(10, 90));
                self.screen = ScreenMode::Normal;
                true
            }
            MouseEventKind::Up(_) if self.resizing => {
                self.resizing = false;
                true
            }
            _ => false,
        }
    }

    /// Handle a mouse event. Clicks and wheel turns move focus, selection,
    /// and preview scrolling directly; a click that should act like a key
    /// (switching windows, zooming in) returns that key for `handle`.
    pub fn mouse(&mut self, event: MouseEvent) -> Option<KeyEvent> {
        self.settle_pending();
        for slot in 0..self.slot_jobs.len() {
            self.settle_slot(slot);
        }
        let wheel_lines = match event.kind {
            MouseEventKind::ScrollDown => 3,
            MouseEventKind::ScrollUp => -3,
            _ => 0,
        };
        // Popups and full-screen views take the mouse first, like keys.
        if let Some(actions) = &mut self.actions {
            return actions.mouse(event);
        }
        if let Some((paths, nav)) = &mut self.recent {
            let area = self.hits.recent?;
            return match crate::list_mouse(nav, area, paths.len(), event) {
                crate::ListMouse::Chosen => Some(key(KeyCode::Enter)),
                crate::ListMouse::Outside => Some(key(KeyCode::Esc)),
                _ => None,
            };
        }
        if let Some((_, _, offset)) = &mut self.custom_output {
            *offset = offset.saturating_add_signed(wheel_lines);
            return None;
        }
        if self.command_log.visible {
            return match wheel_lines {
                0 => None,
                lines if lines > 0 => Some(key(KeyCode::Down)),
                _ => Some(key(KeyCode::Up)),
            };
        }
        if let Some(form) = &mut self.custom {
            return form.mouse(event);
        }
        if let Some(patch) = &mut self.patch {
            patch.mouse(event);
            return None;
        }
        if let Some(conflict) = &mut self.conflict {
            conflict.scroll(wheel_lines);
            return None;
        }
        if let Some(blame) = &mut self.blame {
            blame.mouse(event);
            return None;
        }
        let modal = self.actions.is_some()
            || self.commit_form.is_some()
            || self.custom.is_some()
            || self.custom_output.is_some()
            || self.command_log.visible
            || self.patch.is_some()
            || self.conflict.is_some()
            || self.shell_input.is_some()
            // Typing owns the mouse too; a focused right side does not.
            || self.typing();
        if modal {
            return None;
        }
        if self.drag_diff_scrollbar(event) {
            return None;
        }
        // Right-click selects what is under the pointer, like a left click
        // but never opening it, then opens its actions menu (`m`): every
        // action is there, with its key, for whoever does not know the keys.
        if event.kind == MouseEventKind::Down(MouseButton::Right) {
            let inside = |area: Rect| contains(area, event.column, event.row);
            let on_screen = self
                .hits
                .overview
                .is_some_and(|(windows, main)| windows.into_iter().chain([main]).any(inside))
                || self
                    .hits
                    .panel
                    .is_some_and(|(list, preview)| inside(list) || inside(preview));
            if !on_screen {
                return None;
            }
            // On the right side the menu is for what the list has selected:
            // focus goes back to the list, since a focused right side keeps
            // `m` for itself.
            let on_right = self.hits.overview.is_some_and(|(_, main)| inside(main))
                || self.hits.panel.is_some_and(|(_, preview)| inside(preview));
            if on_right {
                self.focus_main(false);
            } else {
                let _ = self.mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    ..event
                });
            }
            return Some(key(KeyCode::Char('m')));
        }
        let (x, y) = (event.column, event.row);
        if self.resize_with_mouse(event) || self.select_with_mouse(event) {
            return None;
        }
        let wheel = match event.kind {
            MouseEventKind::ScrollDown => Some(3),
            MouseEventKind::ScrollUp => Some(-3),
            _ => None,
        };
        let click = matches!(event.kind, MouseEventKind::Down(MouseButton::Left));
        if !click && wheel.is_none() {
            return None;
        }
        // A tab name in a window's title shows that tab.
        if click
            && let Some((_, window, tab)) = self
                .hits
                .window_tabs
                .iter()
                .find(|(area, _, _)| contains(*area, x, y))
                .cloned()
        {
            self.open_window(window, Some(tab));
            return None;
        }
        if click
            && let Some((_, index)) = self
                .hits
                .tabs
                .iter()
                .find(|(area, _)| contains(*area, x, y))
        {
            // Unlike pressing the number again, a click never cycles tabs.
            return (self.current_window() != Some(*index) || self.panel.is_some()).then(|| {
                KeyEvent::new(
                    KeyCode::Char(git_ui::WINDOWS[*index].0),
                    crossterm::event::KeyModifiers::ALT,
                )
            });
        }
        if let Some((list, preview)) = self.hits.panel {
            let panel = self.panel.as_mut()?;
            if contains(preview, x, y) {
                // Clicking the right side focuses it, as Tab does.
                if click {
                    panel.set_preview_focus(true);
                    return None;
                }
                panel.scroll_preview(wheel?);
            } else if contains(list, x, y) {
                if let Some(lines) = wheel {
                    panel.scroll_list(lines);
                    return None;
                }
                let from_preview = panel.preview_focused();
                panel.set_preview_focus(false);
                if panel.click_row(&self.root, row_at(list, y)?) && !from_preview {
                    return Some(key(KeyCode::Enter));
                }
            }
            return None;
        }
        let (windows, main) = self.hits.overview?;
        if contains(main, x, y) {
            if click {
                // Clicking the right side focuses it, as Tab does.
                self.focus_main(true);
                return None;
            }
            let lines = wheel?;
            match self.slot() {
                None if self.focus == STATUS => {
                    self.status_offset = self
                        .status_offset
                        .saturating_add_signed(lines.clamp(-1000, 1000) as i16);
                }
                None => {
                    let max = self
                        .diff_rows
                        .max(self.diff.len())
                        .saturating_sub(self.page);
                    self.offset = self.offset.saturating_add_signed(lines as isize).min(max);
                }
                Some(slot) => self.ensure_slot(slot).scroll_preview(lines),
            }
            return None;
        }
        let window = windows.iter().position(|area| contains(*area, x, y))?;
        // With the right side focused, a click on the list only brings
        // focus back; it does not open the selected row.
        let was_focused = self.focus == window && !self.main_focused();
        if click {
            // Clicking a list takes focus back from the right side.
            self.focus_main(false);
            self.diff_focus = false;
        }
        self.focus = window;
        if window == STATUS {
            // Clicking the focused status window lists recent repositories.
            return (click && was_focused).then(|| key(KeyCode::Enter));
        }
        if let Some(lines) = wheel {
            // One wheel notch moves three rows, like the right pane; the
            // files tree moves one row at a time instead, so a notch cannot
            // skip past a folder row straight to the next file.
            if window == FILES {
                let current = self.files.nav.state.selected().unwrap_or_default();
                let next = current.saturating_add_signed(lines.signum() as isize);
                self.files.nav.select(next, self.files.rows.len());
                if self.files.nav.state.selected() != Some(current) {
                    self.choose_diff_side();
                    self.show_diff();
                }
            } else {
                self.ensure_slot(window - FIRST_SIDE).scroll_list(lines);
            }
            return None;
        }
        let row = row_at(windows[window], y)?;
        if window == FILES {
            let index = self.files.nav.state.offset() + row;
            if index < self.files.rows.len() && self.files.nav.state.selected() != Some(index) {
                self.files.nav.select(index, self.files.rows.len());
                self.choose_diff_side();
                self.show_diff();
            }
            return None;
        }
        self.ensure_slot(window - FIRST_SIDE);
        let selected = self.overview[window - FIRST_SIDE]
            .as_mut()
            .is_some_and(|panel| panel.click_row(&self.root, row));
        // Clicking the selected row of the focused window zooms in.
        (selected && was_focused).then(|| key(KeyCode::Enter))
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        // The commit form, shell prompt, and conflict editor show their own
        // messages.
        let message_height = if self.commit_form.is_some()
            || self.shell_input.is_some()
            || self.conflict.is_some()
        {
            0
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
        let operation = self.active_operation.map_or_else(String::new, |operation| {
            match self
                .rebase_progress
                .filter(|_| operation == git::Operation::Rebase)
            {
                Some((done, total)) => format!(" · {} ({done}/{total})", operation.label()),
                None => format!(" · {}", operation.label()),
            }
        });
        let filter = self
            .history_filter
            .as_ref()
            .map_or_else(String::new, |filter| format!(" · {}", filter.title()));
        let windows = self.windows_line();
        let room = usize::from(title.width).saturating_sub(windows.width() + 1);
        let running = self
            .command_log
            .animated_loading_text()
            .map_or_else(String::new, |text| format!(" · {text}"));
        let zoom = self
            .screen
            .tag()
            .map_or_else(String::new, |tag| format!(" ·{tag}"));
        let trail = self.breadcrumb();
        let heading = |path: &str| {
            format!(
                " yaan / {}{trail}{status}{running}{operation}{filter}{zoom}",
                git::label(path)
            )
        };
        let mut text = heading(&self.root.to_string_lossy());
        if text.width() > room {
            // Keep the branch status visible: shorten the path before
            // giving up the window bar.
            let components: Vec<_> = self.root.components().collect();
            let tail: PathBuf = components[components.len().saturating_sub(2)..]
                .iter()
                .collect();
            let short = heading(&format!("…/{}", tail.to_string_lossy()));
            if short.width() <= room {
                text = short;
            }
        }
        let show_windows = text.width() <= room;
        frame.render_widget(Line::styled(text, Color::Cyan), title);
        self.hits = Hits::default();
        if show_windows {
            let width = u16::try_from(windows.width()).unwrap_or(u16::MAX);
            let bar = Rect {
                x: title.right().saturating_sub(width),
                width: width.min(title.width),
                ..title
            };
            let mut x = bar.x;
            for (index, span) in windows.spans.iter().enumerate() {
                let width = u16::try_from(span.width()).unwrap_or_default();
                self.hits.tabs.push((Rect { x, width, ..bar }, index));
                x = x.saturating_add(width);
            }
            frame.render_widget(windows, bar);
        }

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
        } else if let Some(help) = &mut self.help {
            help.draw(frame, body);
        } else if let Some(patch) = &mut self.patch {
            patch.draw(frame, body, self.side, self.patch_commit.is_some());
        } else if let Some(conflict) = &mut self.conflict {
            conflict.draw(frame, body);
        } else if let Some(blame) = &mut self.blame {
            blame.draw(frame, body);
        } else if let Some(panel) = &mut self.panel {
            let layout = self
                .screen
                .layout(body, self.side_width.or(self.config.side_panel_width));
            if panel.view != View::Help {
                let [list, preview] = layout.areas(body);
                self.hits.panel = Some((list, preview));
                self.hits.divider = Some((body, list));
            }
            panel.draw(frame, body, layout);
        } else {
            let [sidebar, main] = self.screen.layout(body, self.side_width()).areas(body);
            self.hits.divider = Some((body, sidebar));
            // LazyGit's accordion: the focused window takes the free space;
            // the status window is always one line.
            let small = (sidebar.height / 6).clamp(3, 8);
            let grow = if self.focus == STATUS {
                FILES
            } else {
                self.focus
            };
            let expand = self.config.expand_focused_side_panel;
            let constraints: Vec<_> = (0..git_ui::WINDOWS.len())
                .map(|window| match window {
                    STATUS => Constraint::Length(3),
                    _ if !expand => Constraint::Fill(1),
                    _ if window == grow => Constraint::Fill(1),
                    _ => Constraint::Length(small),
                })
                .collect();
            let areas = Layout::vertical(constraints).split(sidebar);
            self.hits.overview = Some(([areas[0], areas[1], areas[2], areas[3], areas[4]], main));
            self.draw_status_window(frame, areas[STATUS], self.focus == STATUS);
            self.draw_files(frame, areas[FILES], self.focus == FILES && !self.diff_focus);
            for slot in 0..3 {
                let window = slot + FIRST_SIDE;
                let key = git_ui::WINDOWS[window].0;
                let focused = self.focus == window;
                self.ensure_slot(slot);
                let tabs = self.overview[slot]
                    .as_ref()
                    .map(|panel| self.tab_titles(window, panel))
                    .unwrap_or_default();
                self.hits.window_tabs.extend(tab_areas(
                    areas[window],
                    key,
                    &tabs,
                    self.tabs_of(window),
                    window,
                ));
                if let Some(panel) = self.overview[slot].as_mut() {
                    panel.draw_list(frame, areas[window], Some(key), focused, &tabs);
                }
            }
            match self.slot() {
                Some(slot) => self.ensure_slot(slot).draw_preview(frame, main),
                None if self.focus == STATUS => self.draw_status_main(frame, main),
                None => self.draw_diff(frame, main),
            }
        }

        self.draw_text_selection(frame);
        if self.shell_input.is_some() || self.commit_form.is_some() {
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
        let footer_text = self.footer_text(footer.width);
        frame.render_widget(
            Line::styled(footer_text, crate::theme::get().options_text),
            if self.config.show_bottom_line {
                footer
            } else {
                Rect::default()
            },
        );
        if let Some((paths, nav)) = &mut self.recent {
            draw_recent(frame, body, paths, nav, &mut self.hits);
        }
        if let Some((input, history_index)) = &self.shell_input {
            self.draw_shell_prompt(frame, body, input, *history_index);
        }
        // The actions menu and its prompts float over the view.
        if let Some(actions) = &mut self.actions
            && actions.wants_authors()
        {
            actions.set_authors(git::authors(&self.root));
        }
        if let Some(actions) = &mut self.actions {
            actions.draw(frame, body);
        }
        // The commit form floats over the view; its Ctrl+G menu replaces it
        // while open.
        if let Some(form) = &self.commit_form
            && self.actions.is_none()
            && !self.command_log.visible
        {
            let notice = self
                .message
                .as_ref()
                .map(|(text, color)| (text.as_str(), *color));
            form.draw(frame, body, notice);
        }
    }

    /// The views stacked over the overview, such as ` › Branches ›
    /// Commits`, so it is clear where Esc leads.
    fn breadcrumb(&self) -> String {
        let mut parts: Vec<&str> = self
            .parent_panels
            .iter()
            .chain(self.panel.as_ref())
            .map(|panel| panel.view.title())
            .collect();
        if self.patch.is_some() {
            parts.push("Line staging");
        }
        if self.conflict.is_some() {
            parts.push("Resolve conflicts");
        }
        if self.blame.is_some() {
            parts.push("Blame");
        }
        parts.iter().map(|part| format!(" › {part}")).collect()
    }

    /// Where Esc goes from here, for the footer.
    fn esc_hint(&self) -> Option<String> {
        if self.screen != self.start_screen {
            return Some("Esc normal size".into());
        }
        if let Some(panel) = &self.panel {
            if panel.preview_focused() {
                return Some("Esc back to the list".into());
            }
            // A child list opened from an overview window (Enter) returns
            // straight to the overview.
            let straight_back = self.drilled && self.parent_panels.len() == 1;
            return Some(match self.parent_panels.last() {
                Some(parent) if !straight_back => format!("Esc ← {}", parent.view.title()),
                _ => "Esc ← overview".into(),
            });
        }
        if self.active_panel().is_some_and(Panel::preview_focused) || self.files_diff_focused() {
            return Some("Esc back to the list".into());
        }
        self.slot().map(|_| "Esc files".into())
    }

    /// The footer: the most useful keys for the focused place, as many as
    /// fit, ending with where Esc goes and `? help`.
    fn footer_text(&self, width: u16) -> String {
        if let Some(loading_text) = self.command_log.animated_loading_text() {
            return format!(" {loading_text} · @ log · Ctrl+C cancel");
        }
        // These views draw their own key line.
        if self.conflict.is_some() || self.blame.is_some() || self.help.is_some() {
            return String::new();
        }
        let operation_keys: Vec<&str> = match self.active_operation {
            Some(git::Operation::Merge) => vec!["X abort merge"],
            Some(_) => vec!["m continue/abort"],
            None => Vec::new(),
        };
        let mut keys: Vec<String> = Vec::new();
        let mut push = |items: &[&str]| keys.extend(items.iter().map(|item| (*item).to_owned()));
        if self.patch.is_some() {
            push(&[
                "j/k line",
                "Space apply",
                "v range",
                "a hunk",
                "h/l hunk",
                "Tab staged/unstaged",
                "/ search",
                "Esc back",
            ]);
        } else if self.files_diff_focused() {
            push(&[
                "j/k scroll",
                "]/[ next/prev file",
                "Tab next window",
                "/ search",
                "Enter stage lines",
                "J/K faster",
                "+/_ size",
                "W wrap",
            ]);
        } else if self.screen == ScreenMode::Full
            && !self.active_panel().is_some_and(Panel::preview_focused)
        {
            let next = if self.panel.is_none() && self.focus == FILES {
                "]/[ next/prev file"
            } else {
                "]/[ next/prev item"
            };
            push(&[
                "j/k scroll",
                next,
                "J/K faster",
                "g/G top/bottom",
                "+/_ size",
                "W wrap",
            ]);
        } else if self.active_panel().is_some_and(Panel::preview_focused) {
            push(&[
                "j/k scroll",
                "]/[ next/prev file",
                "J/K faster",
                "/ search",
                "n/N match",
                "+/_ size",
                "W wrap",
                "Tab next",
            ]);
        } else if self.panel.is_none() && self.focus == STATUS {
            push(&[
                "Enter recent repos",
                "a branches log",
                "J/K scroll",
                "e/o config",
            ]);
            push(&operation_keys);
            push(&["←/→ windows", "m actions"]);
        } else if self.panel.is_none() && self.focus == FILES {
            let conflicts = self.conflicted_paths().len();
            let resolve = format!("Enter resolve ({conflicts} conflicted)");
            if conflicts > 0 {
                push(&[resolve.as_str()]);
            } else {
                push(&["Enter stage lines"]);
            }
            push(&["Space stage", "c commit", "d discard"]);
            push(&operation_keys);
            if self
                .files
                .selected()
                .is_some_and(|row| row.change.is_none())
            {
                push(&["]/[ next/prev file"]);
            }
            push(&[
                "a all",
                "J/K diff",
                "/ search",
                "←/→ windows",
                "+/_ size",
                "m actions",
                "` tree",
                "v range",
            ]);
        } else if let Some(panel) = self.active_panel() {
            let mut specific: Vec<&str> = panel_keys(panel.item_view())
                .split(" · ")
                .filter(|key| !key.is_empty())
                .collect();
            specific.insert(0, "Enter open");
            push(&specific);
            push(&operation_keys);
            if self.panel.is_none() {
                push(&["[/] tabs", "←/→ windows"]);
            }
            push(&["Tab details", "/ filter", "+/_ size", "m actions"]);
        }
        if let Some(esc) = self.esc_hint() {
            // Esc goes right before help, so it survives narrow widths.
            let esc_width = esc.len() + 3;
            let mut fitted = crate::fit_keys(
                &keys.iter().map(String::as_str).collect::<Vec<_>>(),
                width.saturating_sub(u16::try_from(esc_width).unwrap_or(u16::MAX)),
            );
            let help = fitted.split_off(fitted.len() - "? help".len());
            return format!("{fitted}{esc} · {help}");
        }
        crate::fit_keys(&keys.iter().map(String::as_str).collect::<Vec<_>>(), width)
    }

    /// Run a network Git command without leaving the TUI. The footer and
    /// title show an animated `label`; Ctrl+C cancels. Credential prompts
    /// are disabled so a missing credential fails instead of hanging.
    fn run_in_background(
        &mut self,
        mut command: Command,
        label: String,
        success: String,
        check_for_conflicts: bool,
    ) -> io::Result<()> {
        if self.command_log.running() {
            return Err(io::Error::other("Wait for the running command to finish"));
        }
        command.env("GIT_TERMINAL_PROMPT", "0");
        let script = format!("{command:?}");
        self.message = None;
        self.command_log.start(
            custom::Invocation {
                command,
                script,
                output: "terminal".into(),
                title: label.clone(),
                popup_title: None,
                loading_text: label,
                check_for_conflicts,
                success: Some(success),
            },
            false,
        )
    }

    /// Fast-forward the local main branch from origin. On that branch,
    /// local changes (untracked files too) are stashed around the pull;
    /// elsewhere the branch ref moves without a checkout.
    fn sync_main_branch(&mut self) -> io::Result<()> {
        let current = rebase::branch(&self.root).ok();
        let on_remote = |name: &String| {
            git::output(
                &self.root,
                [
                    "rev-parse",
                    "--verify",
                    "-q",
                    &format!("refs/remotes/origin/{name}"),
                ],
            )
            .is_ok()
        };
        let branch = self
            .config
            .main_branches
            .iter()
            .find(|name| current.as_deref() == Some(name.as_str()) && on_remote(name))
            .or_else(|| {
                self.config
                    .main_branches
                    .iter()
                    .find(|name| on_remote(name))
            })
            .cloned()
            .ok_or_else(|| io::Error::other("origin has no main or master branch"))?;
        let command = if current.as_deref() == Some(branch.as_str()) {
            // One script so the stash is restored after the network step.
            let mut command = Command::new("sh");
            command.current_dir(&self.root);
            git::shell_context(&mut command, &self.root);
            command.args([
                "-c",
                r#"stashed=
if [ -n "$(git status --porcelain)" ]; then
  git stash push --include-untracked -m "yaan: autostash before syncing $1" || exit 1
  stashed=1
fi
git pull --ff-only --no-edit origin "$1"
status=$?
if [ -n "$stashed" ] && ! git stash pop --index; then
  echo "Local changes conflicted; they are kept in stash@{0}" >&2
  exit 1
fi
exit $status"#,
                "sh",
                &branch,
            ]);
            command
        } else {
            let mut command = git::command(&self.root);
            command.args([
                "fetch",
                "origin",
                &format!("refs/heads/{branch}:refs/heads/{branch}"),
            ]);
            command
        };
        self.run_in_background(
            command,
            format!("Syncing {branch} from origin"),
            format!("Synced {branch} with origin/{branch}"),
            true,
        )
    }

    /// Fetch and prune every remote, without merging or pushing.
    /// Fetch every remote's branches, not just the current branch's.
    fn fetch_in_background(&mut self) -> io::Result<()> {
        let mut command = git::command(&self.root);
        command.args(["fetch", "--all"]);
        self.check_stale_branches();
        self.run_in_background(command, "Fetching".into(), "Fetched".into(), false)
    }

    /// Alongside `Ctrl+F`: which remote-tracking branches are gone on the
    /// remote, without pruning them, for the branches window to mark
    /// (`d`/`D` there still clean them up by hand).
    fn check_stale_branches(&mut self) {
        let root = self.root.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(git::stale_remote_branches(&root).unwrap_or_default());
        });
        self.stale_branches_job = Some(receiver);
    }

    fn tick_stale_branches(&mut self) {
        let Some(receiver) = &self.stale_branches_job else {
            return;
        };
        match receiver.try_recv() {
            Ok(stale) => {
                self.stale_branches_job = None;
                if stale != self.stale_branches {
                    self.stale_branches = stale;
                    self.refresh_branch_panels();
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.stale_branches_job = None,
        }
    }

    /// Show a fresh `stale_branches` in the branches window at once,
    /// instead of waiting for its next unrelated refresh.
    fn refresh_branch_panels(&mut self) {
        let branch_views = [View::Branches, View::RemoteBranches, View::Remotes];
        if let Some(panel) = &mut self.panel
            && branch_views.contains(&panel.view)
        {
            panel.set_stale(self.stale_branches.clone());
            panel.refresh(&self.root, self.history_filter.as_ref());
        }
        if let Some(panel) = self.overview[0].as_mut() {
            panel.set_stale(self.stale_branches.clone());
            panel.refresh(&self.root, self.history_filter.as_ref());
        }
    }

    /// LazyGit's `p`: pull the current branch the way Git is configured to.
    fn pull_in_background(&mut self) -> io::Result<()> {
        let branch = rebase::branch(&self.root)?;
        let mut command = git::command(&self.root);
        command.args(["pull", "--no-edit"]);
        self.run_in_background(
            command,
            format!("Pulling {branch}"),
            format!("Pulled {branch}"),
            true,
        )
    }

    /// The `:` prompt as a centered popup, like LazyGit's shell command
    /// prompt, with this session's recent commands below the input.
    fn draw_shell_prompt(
        &self,
        frame: &mut Frame,
        area: Rect,
        input: &str,
        history_index: Option<usize>,
    ) {
        let recent = self.shell_history.len().min(6);
        let width = area.width.saturating_sub(4).clamp(area.width.min(40), 80);
        let height = (5 + u16::try_from(recent).unwrap_or_default() + u16::from(recent > 0))
            .min(area.height);
        let popup = Rect {
            x: area.x + (area.width - width) / 2,
            y: area.y + (area.height - height) / 3,
            width,
            height,
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(crate::theme::get().active_border)
            .title(Line::styled(" Shell command ", Modifier::BOLD))
            .title_bottom(Line::styled(
                " Enter run · Esc cancel · ↑/↓ history · ^D delete entry ",
                Color::DarkGray,
            ));
        let inner = block.inner(popup);
        frame.render_widget(ratatui::widgets::Clear, popup);
        frame.render_widget(block, popup);
        let mut lines = vec![
            Line::from(vec![
                Span::styled("$ ", Color::Cyan),
                Span::raw(git::label(input)),
                Span::raw("▏"),
            ]),
            Line::default(),
        ];
        if recent > 0 {
            lines.push(Line::styled("Recent", Color::DarkGray));
        }
        for (index, command) in self.shell_history.iter().take(recent).enumerate() {
            let style = if history_index == Some(index) {
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(Color::DarkGray)
            };
            lines.push(Line::styled(format!("  {}", git::label(command)), style));
        }
        frame.render_widget(Paragraph::new(lines), inner);
    }

    /// The numbered windows, with the current one marked.
    fn windows_line(&self) -> Line<'static> {
        let current = self.current_window();
        let spans: Vec<_> = git_ui::WINDOWS
            .iter()
            .enumerate()
            .map(|(index, (key, name))| {
                let text = format!(" {key} {name} ");
                if Some(index) == current {
                    Span::styled(
                        text,
                        Style::new()
                            .fg(Color::Black)
                            .bg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    Span::styled(text, Color::DarkGray)
                }
            })
            .collect();
        Line::from(spans)
    }

    fn draw_files(&mut self, frame: &mut Frame, area: Rect, focused: bool) {
        let theme = crate::theme::get();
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
                    // The tree already nests this row under its new folder,
                    // so only the old filename is needed, not its whole path.
                    if let Some(original) = change.previous_path() {
                        let previous = original.file_name().map_or_else(
                            || git::label(&original.to_string_lossy()),
                            |name| git::label(&name.to_string_lossy()),
                        );
                        format!("{previous} → {}", basename())
                    } else {
                        basename()
                    }
                } else {
                    change.name()
                };
                let (index, working, name_color) = change_colors(change);
                let mut spans = vec![
                    Span::raw(indent),
                    Span::styled(change.index.to_string(), index),
                    Span::styled(format!("{} ", change.working), working),
                    Span::styled(name, name_color),
                ];
                if let Some(kind) = change.conflict_kind() {
                    spans.push(Span::styled(
                        format!("  ⚠ {kind}"),
                        Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
                    ));
                } else if self.resolved.contains(&change.path) {
                    spans.push(Span::styled(
                        "  ✓ resolved",
                        Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
                    ));
                    if change.index == '.' && change.working == '.' {
                        spans.push(Span::styled(" · same as your branch", Color::DarkGray));
                    }
                }
                Line::from(spans)
            } else {
                let arrow = if self.files.collapsed(&row.path) {
                    '▶'
                } else {
                    '▼'
                };
                let color = directory_color(
                    files
                        .iter()
                        .filter(|change| change.path.starts_with(&row.path)),
                );
                Line::styled(format!("{indent}{arrow} {}", basename()), color)
            };
            let item = ListItem::new(line);
            if range.as_ref().is_some_and(|range| range.contains(&index)) {
                item.style(Style::new().bg(Color::DarkGray))
            } else {
                item
            }
        }))
        .block(
            theme
                .block(focused)
                .border_style(theme.border_style(focused, false))
                .title({
                    let label = if files.is_empty() && self.status.is_none() && self.refresh_job.is_some()
                    {
                        "Loading…".to_owned()
                    } else if files.is_empty() {
                        "No changed files".to_owned()
                    } else if let Some(filter) = self.files.filter.name() {
                        format!("Changes ({filter} only · Ctrl+B)")
                    } else if range.is_some() {
                        "Changes (range selection)".to_owned()
                    } else {
                        "Changes".to_owned()
                    };
                    let mut spans = vec![Span::raw(format!("[2] {label}"))];
                    if let Some(stat) = self
                        .status
                        .as_ref()
                        .and_then(|status| status.shortstat.as_ref())
                    {
                        spans.push(Span::raw(" · "));
                        spans.push(Span::styled(format!("+{}", stat.insertions), Color::Green));
                        spans.push(Span::raw(" "));
                        spans.push(Span::styled(format!("-{}", stat.deletions), Color::Red));
                        spans.push(Span::raw(format!(
                            " ({} file{})",
                            stat.files,
                            if stat.files == 1 { "" } else { "s" }
                        )));
                    }
                    Line::from(spans)
                }),
        )
        .highlight_symbol(if focused { "› " } else { "  " })
        .highlight_style(theme.selection(focused));
        self.files.nav.set_page(area.height);
        frame.render_stateful_widget(list, area, &mut self.files.nav.state);
    }

    fn draw_diff(&mut self, frame: &mut Frame, area: Rect) {
        let side = match self.side {
            DiffSide::Staged => "Staged diff",
            DiffSide::Unstaged => "Unstaged diff",
        };
        let title = match &self.diff_search {
            Some((query, true)) => format!("{side} · /{}▏", git::label(query)),
            Some((query, false)) => format!("{side} · /{}", git::label(query)),
            None => side.to_owned(),
        };
        self.page = usize::from(area.height.saturating_sub(2)).max(1);
        self.diff_width = area.width.saturating_sub(2);
        let rows = self
            .diff_render
            .rows(self.diff_version, self.diff_width, || {
                self.diff.iter().map(String::as_str)
            });
        self.diff_rows = rows.len();
        // Let the last match scroll to the top third, like the jump does.
        let slack = if self.diff_search.is_some() {
            self.page / 3
        } else {
            0
        };
        self.offset = self
            .offset
            .min((rows.len() + slack).saturating_sub(self.page));
        let query = self
            .diff_search
            .as_ref()
            .map(|(query, _)| query.to_lowercase())
            .filter(|query| !query.is_empty());
        let lines: Vec<_> = rows
            .iter()
            .skip(self.offset)
            .take(self.page)
            .cloned()
            .map(|line| match &query {
                Some(query) => git::highlight(line, query),
                None => line,
            })
            .collect();
        let theme = crate::theme::get();
        let focused = self.files_diff_focused();
        frame.render_widget(
            Paragraph::new(lines).block(
                theme
                    .block(focused)
                    .border_style(theme.border_style(focused, false))
                    .title(title),
            ),
            area,
        );
        let track = (self.diff_rows > self.page).then(|| Rect {
            x: area.right().saturating_sub(1),
            y: area.y + 1,
            width: 1.min(area.width),
            height: area.height.saturating_sub(2),
        });
        self.hits.diff_scrollbar = track;
        // Drawn by hand, not `ratatui::widgets::Scrollbar`: its `ScrollbarState`
        // maps `position` against `content_length - 1 + viewport_content_length`
        // rather than the actual scrollable range, so the thumb never quite
        // reaches the track's end — this maps `self.offset`'s own range
        // (`0..=diff_rows - page`) onto the track directly, so it always does.
        if let Some(track) = track {
            let max_offset = self.diff_rows.saturating_sub(self.page);
            let track_height = track.height.max(1);
            let thumb_len = ((self.page as f64 / self.diff_rows as f64) * f64::from(track_height))
                .round()
                .clamp(1.0, f64::from(track_height)) as u16;
            let room = track_height.saturating_sub(thumb_len);
            let thumb_top = if max_offset == 0 {
                0
            } else {
                ((self.offset.min(max_offset) as f64 / max_offset as f64) * f64::from(room)).round()
                    as u16
            };
            let thumb_color = if focused {
                Color::Cyan
            } else {
                Color::DarkGray
            };
            let buf = frame.buffer_mut();
            for row in 0..track_height {
                let (symbol, color) = if row >= thumb_top && row < thumb_top + thumb_len {
                    ("█", thumb_color)
                } else {
                    ("║", Color::DarkGray)
                };
                buf.set_string(track.x, track.y + row, symbol, Style::new().fg(color));
            }
        }
    }
}

impl Drop for Repository {
    fn drop(&mut self) {
        self.save_state();
    }
}

impl Repository {
    /// Keys of the status window (LazyGit's window 1). Returns whether the
    /// key was used.
    fn handle_status(&mut self, key: KeyEvent) -> bool {
        let page = i16::try_from(self.page.max(1)).unwrap_or(i16::MAX);
        let step = i16::try_from(self.config.scroll_height).unwrap_or(3);
        let scroll = match (key.code, typed_character(key)) {
            (KeyCode::PageDown, _) => Some(page),
            (KeyCode::PageUp, _) => Some(-page),
            (_, Some('J')) => Some(step),
            (_, Some('K')) => Some(-step),
            _ if control(key, 'd') => Some(page / 2),
            _ if control(key, 'u') => Some(-page / 2),
            _ => None,
        };
        if let Some(lines) = scroll {
            self.status_offset = self.status_offset.saturating_add_signed(lines);
            return true;
        }
        match (key.code, typed_character(key)) {
            (KeyCode::Enter, _) => self.open_recent(),
            (_, Some('a')) => {
                self.status_view =
                    (self.status_view + 1) % (self.config.all_branches_log_cmds.len() + 1);
                self.status_main = None;
                self.status_offset = 0;
            }
            (_, Some(ch @ ('e' | 'o'))) => match self.config_file() {
                Some(path) if ch == 'e' => {
                    let mut command = self.config.editor(&self.root);
                    command.arg(path);
                    self.foreground = Some((command, "Returned from editor".into()));
                }
                Some(path) => {
                    let link = path.to_string_lossy().into_owned();
                    self.foreground = Some((
                        self.config.open_link(&self.root, &link),
                        "Opened config file".into(),
                    ));
                }
                None => {
                    self.message = Some(("No config directory is available".into(), Color::Yellow))
                }
            },
            (_, Some('m')) => self.open_menu(),
            _ => return false,
        }
        true
    }

    /// The config file `e` and `o` open: yaan's YAML file, or its older
    /// native file when only that exists.
    fn config_file(&self) -> Option<PathBuf> {
        let yaml = Config::yaml_path().ok()?;
        match Config::path() {
            Ok(native) if !yaml.is_file() && native.is_file() => Some(native),
            _ => Some(yaml),
        }
    }

    fn open_recent(&mut self) {
        let paths: Vec<_> = crate::state::State::load()
            .recent_repos
            .into_iter()
            .filter(|path| path != &self.root && path.is_dir())
            .collect();
        if paths.is_empty() {
            self.message = Some(("No other recent repositories".into(), Color::Yellow));
            return;
        }
        let mut nav = crate::Navigation::default();
        nav.select(0, paths.len());
        self.recent = Some((paths, nav));
    }

    /// Keys while the recent repositories popup is open.
    fn handle_recent(&mut self, key: KeyEvent) {
        let Some((paths, nav)) = &mut self.recent else {
            return;
        };
        match (key.code, typed_character(key)) {
            (KeyCode::Esc, _) | (_, Some('q')) => self.recent = None,
            (KeyCode::Enter, _) | (_, Some(' ')) => {
                let path = nav
                    .state
                    .selected()
                    .and_then(|index| paths.get(index))
                    .cloned();
                self.recent = None;
                if let Some(path) = path {
                    self.switch_root(&path);
                }
            }
            _ => {
                nav.handle(key, paths.len());
            }
        }
    }

    /// The status window: `↑ahead ↓behind repo → branch`, as in LazyGit.
    fn draw_status_window(&self, frame: &mut Frame, area: Rect, focused: bool) {
        let theme = crate::theme::get();
        let name = self.root.file_name().map_or_else(
            || self.root.to_string_lossy(),
            |name| name.to_string_lossy(),
        );
        let mut spans = Vec::new();
        if let Some(status) = &self.status {
            if status.ahead > 0 || status.behind > 0 {
                spans.push(Span::styled(
                    format!("↑{}↓{} ", status.ahead, status.behind),
                    Color::Yellow,
                ));
            }
            if let Some(operation) = self.active_operation {
                let hint = if operation == git::Operation::Merge {
                    " · X abort"
                } else {
                    ""
                };
                spans.push(Span::styled(
                    format!("({}{hint}) ", operation.label()),
                    Color::Yellow,
                ));
            }
            spans.push(Span::raw(git::label(&name)));
            spans.push(Span::styled(" → ", Color::DarkGray));
            spans.push(Span::styled(git::label(&status.branch), Color::Green));
        } else {
            spans.push(Span::raw(git::label(&name)));
        }
        let block = theme
            .block(focused)
            .border_style(theme.border_style(focused, false))
            .title("[1] Status");
        let style = if focused {
            theme.selected_line
        } else {
            Style::new()
        };
        frame.render_widget(
            Paragraph::new(Line::from(spans).style(style)).block(block),
            area,
        );
    }

    /// The status window's main view: a summary of the repository, or one
    /// of the all-branches logs (`a` cycles).
    fn draw_status_main(&mut self, frame: &mut Frame, area: Rect) {
        self.page = usize::from(area.height.saturating_sub(2)).max(1);
        let title = match self.status_view.checked_sub(1) {
            None => "Repository · a all-branches log".to_owned(),
            Some(index) => format!(
                "All branches log{} · a next view",
                if self.config.all_branches_log_cmds.len() > 1 {
                    format!(" {}/{}", index + 1, self.config.all_branches_log_cmds.len())
                } else {
                    String::new()
                }
            ),
        };
        if self.status_main.is_none() {
            self.status_main = Some(self.status_text());
        }
        let text = self.status_main.clone().unwrap_or_default();
        let max = text.lines.len().saturating_sub(self.page);
        self.status_offset = self
            .status_offset
            .min(u16::try_from(max).unwrap_or(u16::MAX));
        frame.render_widget(
            Paragraph::new(text)
                .scroll((self.status_offset, 0))
                .block(crate::theme::get().block(false).title(title)),
            area,
        );
    }

    fn status_text(&self) -> ratatui::text::Text<'static> {
        use ansi_to_tui::IntoText;
        let Some(index) = self.status_view.checked_sub(1) else {
            let mut text = git::preview(&self.root)
                .unwrap_or_else(|error| format!("Cannot read repository: {error}"));
            text.push_str(
                "\nKeys\n  Enter  switch to a recent repository\n  a      show the all-branches log\n  e / o  edit or open the config file\n",
            );
            let lines: Vec<String> = text.lines().map(git::label).collect();
            return ratatui::text::Text::from(crate::log_colors::overview(
                lines.iter().map(String::as_str),
            ));
        };
        let Some(script) = self.config.all_branches_log_cmds.get(index) else {
            return ratatui::text::Text::default();
        };
        let output = custom::shell(&self.root, script)
            .stdin(Stdio::null())
            .output()
            .and_then(git::checked);
        match output {
            Ok(bytes) => {
                // Very long logs stay responsive: keep the newest part.
                let end = bytes
                    .iter()
                    .enumerate()
                    .filter(|(_, byte)| **byte == b'\n')
                    .nth(5000)
                    .map_or(bytes.len(), |(index, _)| index);
                bytes[..end]
                    .to_vec()
                    .into_text()
                    .unwrap_or_else(|_| String::from_utf8_lossy(&bytes[..end]).into_owned().into())
            }
            Err(error) => format!("{script}: {error}").into(),
        }
    }
}

/// The recent repositories popup, centered over `area`.
fn draw_recent(
    frame: &mut Frame,
    area: Rect,
    paths: &[PathBuf],
    nav: &mut crate::Navigation,
    hits: &mut Hits,
) {
    let theme = crate::theme::get();
    let height = u16::try_from(paths.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2);
    let popup = actions::centered(area, 90, height.max(5));
    let items: Vec<_> = paths
        .iter()
        .map(|path| {
            let name = path
                .file_name()
                .map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy());
            ListItem::new(Line::from(vec![
                Span::raw(git::label(&name)),
                Span::styled(
                    format!("  {}", git::label(&path.to_string_lossy())),
                    Color::DarkGray,
                ),
            ]))
        })
        .collect();
    let list = List::new(items)
        .block(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(theme.active_border)
                .title(" Recent repositories ")
                .title_bottom(Line::styled(
                    " j/k move · Enter open · Esc close ",
                    theme.options_text,
                )),
        )
        .highlight_symbol("› ")
        .highlight_style(theme.selected_line);
    frame.render_widget(ratatui::widgets::Clear, popup);
    nav.set_page(popup.height);
    frame.render_stateful_widget(list, popup, &mut nav.state);
    hits.recent = Some(popup);
}

/// The commits a range action applies to: the `v` range, or the selected
/// commit alone.
fn selected_or_target(request: &Request) -> io::Result<Vec<String>> {
    if !request.commits.is_empty() {
        return Ok(request.commits.clone());
    }
    Ok(vec![
        request
            .target
            .as_ref()
            .ok_or_else(|| io::Error::other("Select a commit"))?
            .id
            .clone(),
    ])
}

/// LazyGit's file colors: the index column is green when something is
/// staged, the worktree column red when something is unstaged, and the name
/// is green only when every change is staged. Conflicts are orange.
fn change_colors(change: &git::Change) -> (Style, Style, Style) {
    let unchanged = Style::new().fg(Color::DarkGray);
    if change.conflicted() {
        let conflict = Style::new()
            .fg(crate::theme::CONFLICT)
            .add_modifier(Modifier::BOLD);
        return (conflict, conflict, conflict);
    }
    if change.untracked() {
        let red = Style::new().fg(Color::Red);
        return (red, red, red);
    }
    let staged = change.has_staged();
    let unstaged = change.working != '.';
    let index = if staged {
        Style::new().fg(Color::Green)
    } else {
        unchanged
    };
    let red = crate::theme::get().unstaged;
    let working = if unstaged {
        Style::new().fg(red)
    } else {
        unchanged
    };
    let name = if unstaged { red } else { Color::Green };
    (index, working, Style::new().fg(name))
}

/// A directory is green when everything beneath it is fully staged, red when
/// nothing is staged, and yellow when it is mixed.
fn directory_color<'a>(changes: impl Iterator<Item = &'a git::Change>) -> Color {
    let (mut staged, mut unstaged) = (false, false);
    for change in changes {
        if change.conflicted() {
            return crate::theme::CONFLICT;
        }
        staged |= change.has_staged();
        unstaged |= change.untracked() || change.working != '.';
    }
    match (staged, unstaged) {
        (true, false) => Color::Green,
        (false, _) => Color::Red,
        (true, true) => Color::Yellow,
    }
}

/// Rows of the right pane picked with the mouse, by rendered row.
#[derive(Clone, Copy, Default)]
struct TextSelection {
    /// Where the press started and where the pointer is now.
    anchor: usize,
    cursor: usize,
    /// The button is still held.
    dragging: bool,
}

impl TextSelection {
    fn range(self) -> (usize, usize) {
        (self.anchor.min(self.cursor), self.anchor.max(self.cursor))
    }
}

/// Screen areas from the last frame that respond to the mouse.
#[derive(Default)]
struct Hits {
    /// Window bar tabs and the `WINDOWS` index each selects.
    tabs: Vec<(Rect, usize)>,
    /// The overview's five windows and its main pane.
    overview: Option<([Rect; 5], Rect)>,
    /// The recent repositories popup and its list rows.
    recent: Option<Rect>,
    /// A full-screen panel's list and preview.
    panel: Option<(Rect, Rect)>,
    /// The tab names in the overview windows' titles: where each is drawn,
    /// its window, and the tab it shows.
    window_tabs: Vec<(Rect, usize, Tab)>,
    /// The area the list and right pane share, and the list's part of it:
    /// the border between them can be dragged.
    divider: Option<(Rect, Rect)>,
    /// The files diff's scrollbar track (inside its border), for clicking
    /// and dragging it.
    diff_scrollbar: Option<Rect>,
}

/// Where each tab name sits in a window's title (`[3] Local · origin ·
/// Remotes`), as `Panel::draw_list` writes it after the top-left corner.
fn tab_areas(
    area: Rect,
    key: char,
    titles: &[(String, bool)],
    tabs: Vec<Tab>,
    window: usize,
) -> Vec<(Rect, usize, Tab)> {
    if titles.is_empty() || titles.len() != tabs.len() {
        return Vec::new();
    }
    let end = area.right().saturating_sub(1);
    let mut x = area.x + 1 + format!("[{key}] ").width() as u16;
    let mut out = Vec::new();
    for ((name, _), tab) in titles.iter().zip(tabs) {
        let width = (name.width() as u16).min(end.saturating_sub(x));
        if width == 0 {
            break;
        }
        out.push((Rect::new(x, area.y, width, 1), window, tab));
        x = x.saturating_add(width + 3);
    }
    out
}

/// Copy `text` through the terminal (OSC 52), which most terminals put on
/// the system clipboard, even over SSH.
fn osc52_copy(text: &str) -> io::Result<()> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(text.len().div_ceil(3) * 4);
    for chunk in text.as_bytes().chunks(3) {
        let bytes = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let value = u32::from(bytes[0]) << 16 | u32::from(bytes[1]) << 8 | u32::from(bytes[2]);
        for index in 0..4 {
            if index <= chunk.len() {
                encoded.push(char::from(ALPHABET[(value >> (18 - 6 * index) & 63) as usize]));
            } else {
                encoded.push('=');
            }
        }
    }
    let mut out = io::stdout();
    write!(out, "\x1b]52;c;{encoded}\x07")?;
    out.flush()
}

fn contains(area: Rect, x: u16, y: u16) -> bool {
    area.contains(ratatui::layout::Position { x, y })
}

/// The list row under `y`, below the box's top border.
fn row_at(area: Rect, y: u16) -> Option<usize> {
    let row = y.checked_sub(area.y + 1)?;
    (row < area.height.saturating_sub(2)).then_some(usize::from(row))
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, crossterm::event::KeyModifiers::NONE)
}

/// An overview window tab: a view and, for a remote's branches, its remote.
type Tab = (View, Option<String>);

/// The keys a list's footer names besides moving and opening.
fn panel_keys(view: View) -> &'static str {
    match view {
        View::Stash => "Space apply · g pop · d drop · s new stash",
        View::Branches | View::RemoteBranches => "Space check out · n new branch · M merge",
        View::Commits | View::SubCommits | View::Reflog | View::Tags => {
            "Space check out · n new branch"
        }
        View::Remotes => "Space show branches",
        View::CommitFiles => "p patch · B blame",
        _ => "",
    }
}

struct StageJob {
    receiver: std::sync::mpsc::Receiver<(io::Result<std::process::Output>, Snapshot)>,
    action: &'static str,
    success: &'static str,
    side: DiffSide,
}

/// What a refresh reads from Git, on any thread.
/// See `Repository::after_command`.
struct AfterCommand {
    check_for_conflicts: bool,
    local_branches: bool,
}

struct Snapshot {
    status: io::Result<Status>,
    operation: Option<git::Operation>,
    rebase_progress: Option<(usize, usize)>,
}

impl Snapshot {
    fn read(root: &Path) -> Self {
        let status = git::status(root, true);
        let operation = status.as_ref().ok().and_then(|_| git::operation(root));
        Self {
            status,
            operation,
            rebase_progress: operation.and_then(|_| git::rebase_progress(root)),
        }
    }
}

/// A diff the files window shows: a file or a directory, on one side.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct DiffKey {
    path: PathBuf,
    directory: bool,
    side: DiffSide,
}

/// A diff read's text as the files window shows it.
fn diff_text(diff: io::Result<String>) -> Vec<String> {
    match diff {
        Ok(diff) if diff.is_empty() => vec!["No changes on this side".into()],
        Ok(diff) => diff.lines().map(str::to_owned).collect(),
        Err(error) => format!("Cannot read diff: {error}")
            .lines()
            .map(git::label)
            .collect(),
    }
}

type SlotJob = (Tab, std::sync::mpsc::Receiver<io::Result<Vec<Item>>>);

fn tab_of(panel: &Panel) -> Tab {
    (panel.view, panel.scope().map(str::to_owned))
}

/// What a discard's confirmation names: the file itself, or for a directory
/// or a `v` range how many files it holds, so "test?" reads as
/// "2 untracked files in test/?".
fn discard_subject(
    range: bool,
    row: Option<&crate::files::Row>,
    count: usize,
    kind: DiscardKind,
) -> Option<String> {
    let noun = match kind {
        DiscardKind::Untracked { .. } => "untracked file",
        _ => "changed file",
    };
    let files = format!("{count} {noun}{}", if count == 1 { "" } else { "s" });
    if range {
        return Some(format!("{files} in the selection"));
    }
    let row = row.filter(|row| row.change.is_none())?;
    Some(if row.path.as_os_str().is_empty() {
        format!("{files} in the repository")
    } else {
        format!("{files} in {}/", row.path.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// What `copy_to_clipboard` copied last in this test thread.
        pub static CLIPBOARD: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    }

    #[test]
    fn dragging_over_details_copies_those_lines() {
        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        press(&mut repo, KeyCode::Char('j'), KeyModifiers::NONE);
        press(&mut repo, KeyCode::Char('k'), KeyModifiers::NONE);
        // Details fill in shortly after the selection settles.
        let mut screen = render(&mut repo, 120, 40);
        for _ in 0..100 {
            if screen.contains("+two") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            repo.tick_previews();
            screen = render(&mut repo, 120, 40);
        }
        let (_, main) = repo.hits.overview.unwrap();
        // Find the `+two` line of the newest commit's diff on screen.
        let row = screen
            .lines()
            .position(|line| line.chars().skip(usize::from(main.x)).collect::<String>().contains("+two"))
            .unwrap_or_else(|| panic!("the diff is not on screen:\n{screen}")) as u16;
        let x = main.x + 3;
        mouse(&mut repo, MouseEventKind::Down(MouseButton::Left), x, row - 1);
        mouse(&mut repo, MouseEventKind::Drag(MouseButton::Left), x, row);
        mouse(&mut repo, MouseEventKind::Up(MouseButton::Left), x, row);
        let copied = CLIPBOARD.with(|clipboard| clipboard.borrow().clone());
        // The hunk header and the added line, without its `+`.
        assert_eq!(copied.as_deref(), Some("@@ -0,0 +1 @@\ntwo"));
        assert!(repo.message.as_ref().is_some_and(|(text, _)| text == "Copied 2 lines"));
        assert!(repo.text_selection.is_some(), "the copied lines stay lit");
        // A plain click copies nothing.
        CLIPBOARD.with(|clipboard| *clipboard.borrow_mut() = None);
        mouse(&mut repo, MouseEventKind::Down(MouseButton::Left), x, row);
        mouse(&mut repo, MouseEventKind::Up(MouseButton::Left), x, row);
        assert!(CLIPBOARD.with(|clipboard| clipboard.borrow().is_none()));
    }

    #[test]
    fn dragging_the_diff_scrollbar_scrolls_it() {
        let temp = tempfile::tempdir().unwrap();
        for args in [
            ["init", "-q", "-b", "main"].as_slice(),
            &["config", "user.name", "Scroll Test"],
            &["config", "user.email", "scroll@example.invalid"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git::output(temp.path(), args).unwrap();
        }
        let original: String = (0..200).map(|n| format!("line {n}\n")).collect();
        std::fs::write(temp.path().join("big"), &original).unwrap();
        git::output(temp.path(), ["add", "big"]).unwrap();
        git::commit(temp.path(), "big").unwrap();
        let changed: String = (0..200).map(|n| format!("line {n} changed\n")).collect();
        std::fs::write(temp.path().join("big"), changed).unwrap();
        let mut repo = Repository::new(
            temp.path().to_owned(),
            None,
            None,
            Rc::new(Config::default()),
            Some(ScreenMode::Normal),
        );
        repo.settle_pending();
        let mut screen = render(&mut repo, 100, 30);
        for _ in 0..100 {
            if screen.contains("-line 0") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            repo.tick_previews();
            screen = render(&mut repo, 100, 30);
        }
        assert!(screen.contains("-line 0"), "diff not loaded:\n{screen}");
        let track = repo
            .hits
            .diff_scrollbar
            .expect("a scrollbar for a diff longer than the page");
        mouse(
            &mut repo,
            MouseEventKind::Down(MouseButton::Left),
            track.x,
            track.bottom() - 1,
        );
        assert!(
            repo.offset > 0,
            "clicking the bottom of the track did not scroll"
        );
        let bottom_offset = repo.offset;
        mouse(
            &mut repo,
            MouseEventKind::Drag(MouseButton::Left),
            track.x,
            track.y,
        );
        assert!(
            repo.offset < bottom_offset,
            "dragging to the top did not scroll back"
        );
        mouse(
            &mut repo,
            MouseEventKind::Up(MouseButton::Left),
            track.x,
            track.y,
        );
        assert_eq!(repo.offset, 0, "dragging to the very top goes to the start");
    }

    /// A diff only somewhat longer than the page, the case that first showed
    /// the thumb stuck short of the end: ratatui's own `ScrollbarState` maps
    /// `position` against `content_length - 1 + viewport_content_length`
    /// rather than the real scrollable range, under-shooting badly once the
    /// page is a meaningful fraction of the content.
    #[test]
    fn the_diff_scrollbar_thumb_reaches_the_bottom_at_the_end() {
        let temp = tempfile::tempdir().unwrap();
        for args in [
            ["init", "-q", "-b", "main"].as_slice(),
            &["config", "user.name", "Scroll Test"],
            &["config", "user.email", "scroll@example.invalid"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git::output(temp.path(), args).unwrap();
        }
        let original: String = (0..60).map(|n| format!("line {n}\n")).collect();
        std::fs::write(temp.path().join("small"), &original).unwrap();
        git::output(temp.path(), ["add", "small"]).unwrap();
        git::commit(temp.path(), "small").unwrap();
        let changed: String = (0..60).map(|n| format!("line {n} changed\n")).collect();
        std::fs::write(temp.path().join("small"), changed).unwrap();
        let mut repo = Repository::new(
            temp.path().to_owned(),
            None,
            None,
            Rc::new(Config::default()),
            Some(ScreenMode::Normal),
        );
        repo.settle_pending();
        let mut screen = render(&mut repo, 100, 30);
        for _ in 0..100 {
            if screen.contains("-line 0") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            repo.tick_previews();
            screen = render(&mut repo, 100, 30);
        }
        assert!(screen.contains("-line 0"), "diff not loaded:\n{screen}");
        let track = repo
            .hits
            .diff_scrollbar
            .expect("a scrollbar for a diff longer than the page");
        let cell = |screen: &str, x: u16, y: u16| -> char {
            screen
                .lines()
                .nth(usize::from(y))
                .and_then(|line| line.chars().nth(usize::from(x)))
                .unwrap_or(' ')
        };
        assert_eq!(
            cell(&screen, track.x, track.y),
            '█',
            "the thumb starts at the top when the diff just loaded"
        );
        repo.offset = repo.diff_rows.saturating_sub(repo.page);
        let screen = render(&mut repo, 100, 30);
        assert_eq!(
            cell(&screen, track.x, track.bottom() - 1),
            '█',
            "the thumb reaches the very bottom at the end of the diff:\n{screen}"
        );
    }

    #[test]
    fn merging_a_branch_runs_in_the_background_with_a_message() {
        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        git::output(temp.path(), ["branch", "feature"]).unwrap();
        git::output(temp.path(), ["checkout", "-q", "feature"]).unwrap();
        std::fs::write(temp.path().join("c"), "three\n").unwrap();
        git::output(temp.path(), ["add", "c"]).unwrap();
        git::commit(temp.path(), "c").unwrap();
        git::output(temp.path(), ["checkout", "-q", "main"]).unwrap();
        repo.refresh();
        press(&mut repo, KeyCode::Char('3'), KeyModifiers::ALT);
        let name = |repo: &Repository| {
            repo.active_panel()
                .and_then(Panel::selected)
                .map(|item| item.name.clone())
        };
        for _ in 0..10 {
            if name(&repo).as_deref() == Some("feature") {
                break;
            }
            press(&mut repo, KeyCode::Char('j'), KeyModifiers::NONE);
        }
        assert_eq!(name(&repo).as_deref(), Some("feature"), "feature is listed");
        press(&mut repo, KeyCode::Char('M'), KeyModifiers::NONE);
        press(&mut repo, KeyCode::Enter, KeyModifiers::NONE);
        assert!(
            repo.command_log.running(),
            "the merge runs in the background instead of blocking"
        );
        let loading = repo.command_log.animated_loading_text().unwrap_or_default();
        assert!(loading.contains("Merging feature into main"), "{loading:?}");
        for _ in 0..100 {
            if !repo.command_log.running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            repo.tick_command_log();
        }
        assert!(
            repo.message
                .as_ref()
                .is_some_and(|(text, _)| text.contains("Merged feature into main")),
            "{:?}",
            repo.message
        );
    }

    #[test]
    fn merging_an_already_merged_branch_says_so_instead_of_claiming_a_merge() {
        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        git::output(temp.path(), ["branch", "feature"]).unwrap();
        repo.refresh();
        press(&mut repo, KeyCode::Char('3'), KeyModifiers::ALT);
        let name = |repo: &Repository| {
            repo.active_panel()
                .and_then(Panel::selected)
                .map(|item| item.name.clone())
        };
        for _ in 0..10 {
            if name(&repo).as_deref() == Some("feature") {
                break;
            }
            press(&mut repo, KeyCode::Char('j'), KeyModifiers::NONE);
        }
        assert_eq!(name(&repo).as_deref(), Some("feature"), "feature is listed");
        press(&mut repo, KeyCode::Char('M'), KeyModifiers::NONE);
        press(&mut repo, KeyCode::Enter, KeyModifiers::NONE);
        for _ in 0..100 {
            if !repo.command_log.running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            repo.tick_command_log();
        }
        assert!(
            repo.message
                .as_ref()
                .is_some_and(|(text, _)| text.contains("feature is already merged into main")),
            "{:?}",
            repo.message
        );
    }

    #[test]
    fn f_fetches_without_merging_or_pushing() {
        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        press(&mut repo, KeyCode::Char('f'), KeyModifiers::NONE);
        let loading = repo.command_log.animated_loading_text().unwrap_or_default();
        assert!(loading.contains("Fetching"), "{loading:?}");
        for _ in 0..100 {
            if !repo.command_log.running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            repo.tick_command_log();
        }
        assert!(
            repo.message
                .as_ref()
                .is_some_and(|(text, _)| text.contains("Fetched")),
            "{:?}",
            repo.message
        );
    }

    #[test]
    fn u_opens_the_fixup_confirmation_while_f_fetches_instead() {
        // `f` used to fix up the selected commit into the one below; it
        // now fetches, so `u` took over the fixup shortcut.
        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        press(&mut repo, KeyCode::Char('u'), KeyModifiers::NONE);
        assert!(
            repo.actions.is_some(),
            "u should open the fixup confirmation; message={:?}",
            repo.message
        );

        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        press(&mut repo, KeyCode::Char('f'), KeyModifiers::NONE);
        assert!(repo.actions.is_none(), "f must not open the fixup menu");
        assert!(repo.command_log.running(), "f should fetch instead");
    }

    fn press(repo: &mut Repository, code: KeyCode, modifiers: KeyModifiers) {
        repo.handle(KeyEvent::new(code, modifiers));
        repo.settle_pending();
    }

    /// A repository with two commits, open on its commits window.
    fn commits_window(temp: &Path) -> Repository {
        for args in [
            ["init", "-q", "-b", "main"].as_slice(),
            &["config", "user.name", "Tab Test"],
            &["config", "user.email", "tab@example.invalid"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git::output(temp, args).unwrap();
        }
        for (name, text) in [("a", "one\n"), ("b", "two\n")] {
            std::fs::write(temp.join(name), text).unwrap();
            git::output(temp, ["add", name]).unwrap();
            git::commit(temp, name).unwrap();
        }
        let mut repo = Repository::new(
            temp.to_owned(),
            None,
            None,
            Rc::new(Config::default()),
            Some(ScreenMode::Normal),
        );
        repo.settle_pending();
        // A clean repo already auto-focuses the commits window (its own
        // feature, tested separately), so this would otherwise land a
        // second press on the same window and cycle to the Reflog tab.
        if repo.focus != FIRST_SIDE + 1 {
            press(&mut repo, KeyCode::Char('4'), KeyModifiers::ALT);
        }
        while repo.active_panel().map(|panel| panel.item_view()) != Some(View::Commits) {
            press(&mut repo, KeyCode::Char('4'), KeyModifiers::ALT);
        }
        repo
    }

    #[test]
    fn a_clean_repository_opens_with_the_commits_window_focused() {
        let temp = tempfile::tempdir().unwrap();
        for args in [
            ["init", "-q", "-b", "main"].as_slice(),
            &["config", "user.name", "Tab Test"],
            &["config", "user.email", "tab@example.invalid"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git::output(temp.path(), args).unwrap();
        }
        std::fs::write(temp.path().join("a"), "one\n").unwrap();
        git::output(temp.path(), ["add", "a"]).unwrap();
        git::commit(temp.path(), "a").unwrap();
        let mut repo = Repository::new(
            temp.path().to_owned(),
            None,
            None,
            Rc::new(Config::default()),
            Some(ScreenMode::Normal),
        );
        repo.settle_pending();
        assert_eq!(
            repo.focus,
            FIRST_SIDE + 1,
            "a clean working tree should focus the commits window"
        );
        assert!(
            repo.active_panel()
                .is_some_and(|panel| panel.view == View::Commits),
            "the commits window should be showing"
        );
    }

    #[test]
    fn tab_stays_inside_commit_files() {
        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        press(&mut repo, KeyCode::Enter, KeyModifiers::NONE);
        let view = |repo: &Repository| repo.panel.as_ref().map(|panel| panel.view);
        assert!(view(&repo) == Some(View::CommitFiles));
        for (code, main) in [
            (KeyCode::Tab, true),
            (KeyCode::Tab, false),
            (KeyCode::BackTab, true),
            (KeyCode::BackTab, false),
        ] {
            press(&mut repo, code, KeyModifiers::NONE);
            assert!(
                view(&repo) == Some(View::CommitFiles),
                "{code:?} left the files"
            );
            assert_eq!(repo.main_focused(), main, "after {code:?}");
        }
    }

    #[test]
    fn half_size_keeps_the_list_keys() {
        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        let selected = |repo: &Repository| {
            repo.active_panel()
                .and_then(|panel| panel.selected())
                .map(|item| item.id.clone())
        };
        press(&mut repo, KeyCode::Char('j'), KeyModifiers::NONE);
        press(&mut repo, KeyCode::Char('k'), KeyModifiers::NONE);
        let first = selected(&repo);
        assert!(first.is_some());
        press(&mut repo, KeyCode::Char('+'), KeyModifiers::NONE);
        assert!(repo.screen == ScreenMode::Half);
        assert_eq!(selected(&repo), first, "+ changed the selection");
        assert!(!repo.main_focused(), "+ moved focus to the diff");
        press(&mut repo, KeyCode::Char('j'), KeyModifiers::NONE);
        assert_ne!(
            selected(&repo),
            first,
            "j at half size did not move the list"
        );
    }

    fn render(repo: &mut Repository, width: u16, height: u16) -> String {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| repo.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn mouse(repo: &mut Repository, kind: MouseEventKind, column: u16, row: u16) {
        let event = MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        if let Some(key) = repo.mouse(event) {
            repo.handle(key);
        }
        repo.settle_pending();
    }

    #[test]
    fn clicking_a_tab_name_shows_that_tab() {
        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        let screen = render(&mut repo, 120, 30);
        let (row, line) = screen
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains("Reflog"))
            .expect("the commits window lists its Reflog tab");
        let column = line.chars().collect::<Vec<_>>();
        let start = line.find("Reflog").unwrap();
        // `find` gives a byte index; count the characters before it.
        let x = line[..start].chars().count() + 2;
        assert!(x < column.len());
        mouse(
            &mut repo,
            MouseEventKind::Down(MouseButton::Left),
            x as u16,
            row as u16,
        );
        let view = repo.overview[repo.focus - FIRST_SIDE]
            .as_ref()
            .map(|panel| panel.view);
        assert!(view == Some(View::Reflog), "the click did not open Reflog");
    }

    #[test]
    fn right_click_selects_the_row_and_opens_its_actions() {
        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        render(&mut repo, 120, 30);
        let (windows, _) = repo.hits.overview.unwrap();
        let commits = windows[repo.focus];
        let selected = |repo: &Repository| {
            repo.active_panel()
                .and_then(|panel| panel.selected())
                .map(|item| item.id.clone())
        };
        press(&mut repo, KeyCode::Char('j'), KeyModifiers::NONE);
        press(&mut repo, KeyCode::Char('k'), KeyModifiers::NONE);
        let before = selected(&repo);
        assert!(before.is_some());
        // The second commit row, below the box's top border.
        mouse(
            &mut repo,
            MouseEventKind::Down(MouseButton::Right),
            commits.x + 4,
            commits.y + 2,
        );
        assert!(
            repo.actions.is_some(),
            "right-click did not open the actions menu"
        );
        assert_ne!(
            selected(&repo),
            before,
            "right-click did not select the row"
        );
        assert!(
            repo.panel.is_none() || repo.zoomed.is_some(),
            "right-click opened the row"
        );

        // In a full-screen list (a commit's files) and in the files window.
        press(&mut repo, KeyCode::Esc, KeyModifiers::NONE);
        press(&mut repo, KeyCode::Enter, KeyModifiers::NONE);
        render(&mut repo, 120, 30);
        let (list, _) = repo.hits.panel.expect("a commit's files are open");
        mouse(
            &mut repo,
            MouseEventKind::Down(MouseButton::Right),
            list.x + 4,
            list.y + 1,
        );
        assert!(repo.actions.is_some(), "no menu in a full-screen list");
        assert!(
            repo.panel
                .as_ref()
                .is_some_and(|panel| panel.view == View::CommitFiles)
        );
        press(&mut repo, KeyCode::Esc, KeyModifiers::NONE);
        std::fs::write(temp.path().join("a"), "changed\n").unwrap();
        repo.refresh();
        repo.settle_pending();
        while repo.panel.is_some() {
            press(&mut repo, KeyCode::Esc, KeyModifiers::NONE);
        }
        press(&mut repo, KeyCode::Char('2'), KeyModifiers::ALT);
        render(&mut repo, 120, 30);
        let (windows, _) = repo.hits.overview.unwrap();
        let files = windows[FILES];
        mouse(
            &mut repo,
            MouseEventKind::Down(MouseButton::Right),
            files.x + 4,
            files.y + 1,
        );
        assert!(repo.actions.is_some(), "no menu in the files window");
        assert!(repo.patch.is_none(), "right-click opened line staging");
    }

    #[test]
    fn clicking_the_right_side_focuses_it() {
        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        render(&mut repo, 120, 30);
        let (windows, main) = repo.hits.overview.unwrap();
        mouse(&mut repo, MouseEventKind::Down(MouseButton::Left), main.x + 5, main.y + 3);
        assert!(repo.main_focused(), "a click on the right side did not focus it");
        let commits = windows[repo.focus];
        mouse(&mut repo, MouseEventKind::Down(MouseButton::Left), commits.x + 4, commits.y + 1);
        assert!(!repo.main_focused(), "a click on the list did not take focus back");
        // Right-click on the right side still opens the actions menu.
        mouse(&mut repo, MouseEventKind::Down(MouseButton::Right), main.x + 5, main.y + 3);
        assert!(repo.actions.is_some(), "no menu from the right side");
        press(&mut repo, KeyCode::Esc, KeyModifiers::NONE);
        // In a full-screen list too.
        press(&mut repo, KeyCode::Enter, KeyModifiers::NONE);
        render(&mut repo, 120, 30);
        let (list, preview) = repo.hits.panel.expect("a commit's files are open");
        mouse(&mut repo, MouseEventKind::Down(MouseButton::Left), preview.x + 5, preview.y + 3);
        assert!(repo.main_focused());
        mouse(&mut repo, MouseEventKind::Down(MouseButton::Left), list.x + 4, list.y + 1);
        assert!(!repo.main_focused());
    }

    #[test]
    fn dragging_the_divider_resizes_the_list() {
        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        render(&mut repo, 100, 30);
        let (_, list) = repo.hits.divider.expect("the overview has a divider");
        let edge = list.right() - 1;
        mouse(&mut repo, MouseEventKind::Down(MouseButton::Left), edge, 10);
        mouse(&mut repo, MouseEventKind::Drag(MouseButton::Left), 70, 10);
        mouse(&mut repo, MouseEventKind::Up(MouseButton::Left), 70, 10);
        assert_eq!(repo.side_width, Some(70));
        render(&mut repo, 100, 30);
        let (_, list) = repo.hits.divider.unwrap();
        assert_eq!(list.width, 70);
        // Moving afterwards, without a press on the border, changes nothing.
        mouse(&mut repo, MouseEventKind::Drag(MouseButton::Left), 30, 10);
        assert_eq!(repo.side_width, Some(70));
    }

    #[test]
    fn tab_at_full_size_stays_in_the_visible_main_view() {
        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        let window = repo.focus;
        press(&mut repo, KeyCode::Char('+'), KeyModifiers::NONE);
        press(&mut repo, KeyCode::Char('+'), KeyModifiers::NONE);
        assert!(repo.screen == ScreenMode::Full);
        for _ in 0..3 {
            press(&mut repo, KeyCode::Tab, KeyModifiers::NONE);
            assert_eq!(repo.focus, window, "Tab moved to a hidden window");
            assert!(repo.main_focused());
        }
    }

    #[test]
    fn brackets_in_a_focused_preview_step_files_then_commits() {
        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        let selected = |repo: &Repository| {
            repo.active_panel()
                .and_then(|panel| panel.selected())
                .map(|item| item.id.clone())
        };
        press(&mut repo, KeyCode::Char('j'), KeyModifiers::NONE);
        press(&mut repo, KeyCode::Char('k'), KeyModifiers::NONE);
        let first = selected(&repo);
        assert!(first.is_some());
        press(&mut repo, KeyCode::Tab, KeyModifiers::NONE);
        assert!(repo.main_focused());
        // One file per commit: `]` passes it and goes to the next commit.
        press(&mut repo, KeyCode::Char(']'), KeyModifiers::NONE);
        assert!(repo.main_focused(), "focus stays in the preview");
        assert_ne!(selected(&repo), first, "] went on to the next commit");
        press(&mut repo, KeyCode::Char('['), KeyModifiers::NONE);
        assert_eq!(selected(&repo), first, "[ came back");
    }

    #[test]
    fn brackets_on_a_folder_scroll_its_diff_file_by_file() {
        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        std::fs::write(temp.path().join("a"), "one\nmore\n").unwrap();
        std::fs::write(temp.path().join("b"), "two\nmore\n").unwrap();
        repo.refresh();
        press(&mut repo, KeyCode::Char('2'), KeyModifiers::ALT);
        press(&mut repo, KeyCode::Char('g'), KeyModifiers::NONE);
        assert!(
            repo.files
                .selected()
                .is_some_and(|row| row.change.is_none())
        );
        repo.page = 3;
        let top = |repo: &mut Repository| {
            let offset = repo.offset;
            let rows = repo
                .diff_render
                .rows(repo.diff_version, repo.diff_width, || {
                    repo.diff.iter().map(String::as_str)
                });
            rows[offset]
                .spans
                .iter()
                .map(|span| span.content.to_string())
                .collect::<String>()
        };
        assert!(
            top(&mut repo).starts_with("diff --git a/a"),
            "{}",
            top(&mut repo)
        );
        press(&mut repo, KeyCode::Char(']'), KeyModifiers::NONE);
        assert!(
            top(&mut repo).starts_with("diff --git a/b"),
            "{}",
            top(&mut repo)
        );
        press(&mut repo, KeyCode::Char('['), KeyModifiers::NONE);
        assert!(
            top(&mut repo).starts_with("diff --git a/a"),
            "{}",
            top(&mut repo)
        );
        assert!(
            repo.files
                .selected()
                .is_some_and(|row| row.change.is_none()),
            "the folder stays selected"
        );
    }

    #[test]
    fn brackets_at_full_size_switch_branch_tabs_instead_of_scrolling_rows() {
        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        press(&mut repo, KeyCode::Char('3'), KeyModifiers::ALT);
        let view = |repo: &Repository| repo.active_panel().map(|panel| panel.view);
        assert!(view(&repo) == Some(View::Branches));
        press(&mut repo, KeyCode::Char('+'), KeyModifiers::NONE);
        press(&mut repo, KeyCode::Char('+'), KeyModifiers::NONE);
        assert!(repo.screen == ScreenMode::Full);
        press(&mut repo, KeyCode::Char(']'), KeyModifiers::NONE);
        assert!(
            view(&repo) == Some(View::Remotes),
            "] switches to the Remotes tab instead of scrolling the local list"
        );
        press(&mut repo, KeyCode::Char('['), KeyModifiers::NONE);
        assert!(view(&repo) == Some(View::Branches), "[ switches back");
    }

    #[test]
    fn wheel_scrolling_the_files_tree_stops_on_folder_rows() {
        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        std::fs::create_dir(temp.path().join("dir")).unwrap();
        std::fs::write(temp.path().join("dir/a"), "one\n").unwrap();
        std::fs::write(temp.path().join("dir/b"), "two\n").unwrap();
        std::fs::write(temp.path().join("c"), "three\n").unwrap();
        repo.refresh();
        press(&mut repo, KeyCode::Char('2'), KeyModifiers::ALT);
        press(&mut repo, KeyCode::Char('g'), KeyModifiers::NONE);
        render(&mut repo, 100, 30);
        // Rows: `/`, `dir` (folder), `dir/a`, `dir/b`, `c`.
        let (windows, _) = repo.hits.overview.expect("the overview is drawn");
        let (x, y) = (windows[FILES].x + 2, windows[FILES].y + 2);
        assert_eq!(repo.files.nav.state.selected(), Some(0), "starts on /");
        mouse(&mut repo, MouseEventKind::ScrollDown, x, y);
        assert_eq!(
            repo.files.nav.state.selected(),
            Some(1),
            "one notch moves to the next row, not past the folder"
        );
        assert!(
            repo.files
                .selected()
                .is_some_and(|row| row.change.is_none()),
            "landed on the folder"
        );
        mouse(&mut repo, MouseEventKind::ScrollDown, x, y);
        assert_eq!(repo.files.nav.state.selected(), Some(2));
        assert!(
            repo.files
                .selected()
                .is_some_and(|row| row.change.is_some()),
            "now on a file"
        );
        mouse(&mut repo, MouseEventKind::ScrollUp, x, y);
        assert_eq!(
            repo.files.nav.state.selected(),
            Some(1),
            "scrolling back up stops on the folder too"
        );
    }

    #[test]
    fn tab_still_cycles_the_overview() {
        let temp = tempfile::tempdir().unwrap();
        let mut repo = commits_window(temp.path());
        let window = repo.focus;
        press(&mut repo, KeyCode::Tab, KeyModifiers::NONE);
        assert!(repo.main_focused(), "the commits window's preview first");
        press(&mut repo, KeyCode::Tab, KeyModifiers::NONE);
        assert_ne!(repo.focus, window, "then the next window");
    }
}
