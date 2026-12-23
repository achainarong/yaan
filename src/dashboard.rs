use std::{
    collections::HashMap,
    env, io,
    path::{Path, PathBuf},
    process::Command,
    rc::Rc,
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, List, ListItem, Paragraph},
};
use unicode_width::UnicodeWidthChar;

use crate::{Navigation, config::Config, control, git, repository::ScreenMode};

pub enum Action {
    Open(PathBuf),
    Run(Command),
    Quit,
    Stay,
}

pub struct Dashboard {
    root: PathBuf,
    scan: git::Scan,
    /// A repository group opened as a workspace: its name and repositories,
    /// listed instead of those found under `root`.
    group: Option<(String, Arc<[PathBuf]>)>,
    config: Rc<Config>,
    session_mode: bool,
    dirty: bool,
    /// `c`: show only repositories with conflicts or a stopped merge or
    /// rebase.
    attention: bool,
    searching: bool,
    query: String,
    repos: Vec<git::Summary>,
    issues: Vec<String>,
    visible: Vec<usize>,
    nav: Navigation,
    preview: Option<(PathBuf, String)>,
    /// Bumped whenever `preview` changes; the colored rows of that version.
    preview_version: u64,
    preview_rows: Option<(u64, Vec<Line<'static>>)>,
    preview_offset: u16,
    /// Whether `preview` was read since the last change; a stale preview
    /// stays on screen until the background read replaces it.
    preview_fresh: bool,
    /// The last preview read for each repository, shown at once when the
    /// selection returns to it.
    preview_cache: HashMap<PathBuf, String>,
    /// A preview to read once the selection has rested, and the read
    /// running on another thread.
    preview_due: Option<(PathBuf, std::time::Instant)>,
    preview_job: Option<(PathBuf, Receiver<String>)>,
    batch: Option<Receiver<Vec<String>>>,
    /// A rescan running on another thread, so the list stays usable while
    /// every repository's status is read.
    scanning: Option<Receiver<(Vec<git::Summary>, Vec<String>)>>,
    /// The repository just left, re-read on another thread ahead of the
    /// full rescan so its row updates first.
    revisit: Option<Receiver<(PathBuf, io::Result<git::Summary>)>>,
    report: Option<Vec<String>>,
    report_nav: Navigation,
    /// The batch waiting for y, after Ctrl+S or Ctrl+B.
    confirm: Option<git::Batch>,
    /// `a`: the listed repositories, waiting for `y` before they go to a
    /// group.
    confirm_group: Option<Vec<PathBuf>>,
    /// After `a` is confirmed: the group to put them in.
    group_dialog: Option<crate::group_dialog::GroupDialog>,
    /// Setting the chosen group's profile in them.
    group_job: Option<Receiver<String>>,
    notice: Option<String>,
    /// The repository rows and preview drawn in the last frame.
    rows_area: Rect,
    preview_area: Rect,
    /// Keys go to the preview, which lists the selected repository's
    /// changed files with the selected file's diff below.
    preview_focus: bool,
    /// Within the preview, keys scroll the diff (`j`/`k`/arrows) instead of
    /// picking a file; reached by a second Tab after `preview_focus`.
    diff_focus: bool,
    /// The preview fills the screen (`+`).
    /// `+`/`_`: make the preview/changes bigger (half, full) or smaller.
    screen: ScreenMode,
    /// The changes view stays on the right while the list has focus, and
    /// follows the selected repository.
    changes_shown: bool,
    /// The repository `changes` were read from.
    changes_repo: Option<PathBuf>,
    /// `Ctrl+W` was pressed; the next key picks a window, as in Vim.
    window_prefix: bool,
    /// Changed files of the repository the preview shows, after a `/`
    /// row for all of them.
    changes: Vec<ChangedFile>,
    /// The repository `changes` belong to.
    changes_owner: Option<PathBuf>,
    /// The changed files are being read for a newly selected repository.
    changes_loading: bool,
    /// Bumped by every request below, so a stale reply is dropped.
    changes_generation: u64,
    /// A read to start once the selection has rested, and the one running.
    changes_due: Option<(ChangesWork, std::time::Instant)>,
    changes_job: Option<Receiver<ChangesReply>>,
    change_nav: Navigation,
    change_diff: Vec<String>,
    /// Bumped whenever `change_diff` changes, for `change_render`.
    change_diff_version: u64,
    change_render: git::RenderedDiff,
    /// The `?` key list.
    help: Option<crate::keys::Help>,
    diff_offset: usize,
    diff_page: usize,
}

impl Dashboard {
    pub fn new(
        root: PathBuf,
        recursive: Option<usize>,
        dirty: bool,
        config: Rc<Config>,
        session_mode: bool,
    ) -> Self {
        Self::create(root, recursive, dirty, config, session_mode, None)
    }

    /// A repository group as a workspace: its repositories, wherever they
    /// are, shown relative to the folder they share.
    pub fn group(name: String, repos: Vec<PathBuf>, config: Rc<Config>) -> Self {
        let root = shared_folder(&repos);
        Self::create(root, None, false, config, false, Some((name, repos.into())))
    }

    fn create(
        root: PathBuf,
        recursive: Option<usize>,
        dirty: bool,
        config: Rc<Config>,
        session_mode: bool,
        group: Option<(String, Arc<[PathBuf]>)>,
    ) -> Self {
        crate::theme::set(config.theme);
        let scan = git::Scan {
            recursive,
            max_depth: config.max_depth,
            jobs: config.jobs,
        };
        let mut dashboard = Self {
            root,
            scan,
            group,
            config,
            session_mode,
            dirty,
            searching: false,
            query: String::new(),
            repos: Vec::new(),
            issues: Vec::new(),
            visible: Vec::new(),
            nav: Navigation::default(),
            preview: None,
            preview_version: 0,
            preview_rows: None,
            preview_offset: 0,
            preview_fresh: false,
            preview_cache: HashMap::new(),
            preview_due: None,
            preview_job: None,
            batch: None,
            scanning: None,
            revisit: None,
            report: None,
            report_nav: Navigation::default(),
            confirm: None,
            confirm_group: None,
            group_dialog: None,
            group_job: None,
            notice: None,
            rows_area: Rect::default(),
            preview_area: Rect::default(),
            preview_focus: false,
            diff_focus: false,
            screen: ScreenMode::Normal,
            attention: false,
            changes_shown: false,
            changes_repo: None,
            window_prefix: false,
            changes: Vec::new(),
            changes_owner: None,
            changes_loading: false,
            changes_generation: 0,
            changes_due: None,
            changes_job: None,
            change_nav: Navigation::default(),
            change_diff: Vec::new(),
            change_diff_version: 0,
            change_render: git::RenderedDiff::default(),
            help: None,
            diff_offset: 0,
            diff_page: 1,
        };
        dashboard.refresh();
        dashboard
    }

    /// The group's repositories, when this workspace is a group.
    fn listed(&self) -> Option<&[PathBuf]> {
        self.group.as_ref().map(|(_, repos)| &**repos)
    }

    /// The title's and dialogs' name for this workspace: its folder, or the
    /// group.
    fn place(&self) -> String {
        match &self.group {
            Some((name, _)) => format!("group {}", git::label(name)),
            None => git::label(&self.root.to_string_lossy()),
        }
    }

    fn selected(&self) -> Option<&git::Summary> {
        let index = *self.visible.get(self.nav.state.selected()?)?;
        self.repos.get(index)
    }

    fn relative_path<'a>(&'a self, path: &'a Path) -> &'a Path {
        let relative = path.strip_prefix(&self.root).unwrap_or(path);
        if relative.as_os_str().is_empty() {
            Path::new(self.root.file_name().unwrap_or(self.root.as_os_str()))
        } else {
            relative
        }
    }

    pub fn refresh(&mut self) {
        let started = std::time::Instant::now();
        let scan = git::scan_in(&self.root, self.scan, self.listed());
        crate::diagnostics::record(format_args!(
            "workspace scan of {} repositories took {:?}",
            scan.0.len(),
            started.elapsed()
        ));
        self.scanning = None;
        self.apply_scan(scan);
    }

    fn apply_scan(&mut self, (repos, issues): (Vec<git::Summary>, Vec<String>)) {
        let selected = self.selected().map(|repo| repo.path.clone());
        (self.repos, self.issues) = (repos, issues);
        self.preview_fresh = false;
        self.changes_repo = None;
        self.filter(selected);
    }

    /// Rescan on another thread; `tick` shows the result. A rescan already
    /// running is kept rather than started twice.
    pub fn refresh_in_background(&mut self) {
        if self.scanning.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let root = self.root.clone();
        let scan = self.scan;
        let listed = self.group.as_ref().map(|(_, repos)| Arc::clone(repos));
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let result = git::scan_in(&root, scan, listed.as_deref());
            crate::diagnostics::record(format_args!(
                "background workspace scan of {} repositories took {:?}",
                result.0.len(),
                started.elapsed()
            ));
            let _ = sender.send(result);
        });
        self.scanning = Some(receiver);
    }

    pub fn scanning(&self) -> bool {
        self.scanning.is_some() || self.revisit.is_some() || self.group_job.is_some()
    }

    /// Back from a repository: show the list at once with that repository
    /// re-read, and rescan the others in the background.
    pub fn return_from(&mut self, path: &Path) {
        if self.repos.iter().any(|repo| repo.path == path) {
            let (sender, receiver) = mpsc::channel();
            let target = path.to_owned();
            thread::spawn(move || {
                let summary = git::Summary::read(&target);
                let _ = sender.send((target, summary));
            });
            self.revisit = Some(receiver);
            if self
                .preview
                .as_ref()
                .is_some_and(|(shown, _)| shown == path)
            {
                self.preview_fresh = false;
            }
        }
        self.refresh_in_background();
    }

    fn tick_revisit(&mut self) {
        let Some(receiver) = &self.revisit else {
            return;
        };
        let (path, summary) = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.revisit = None;
                return;
            }
        };
        self.revisit = None;
        let Some(index) = self.repos.iter().position(|repo| repo.path == path) else {
            return;
        };
        match summary {
            Ok(summary) => self.repos[index] = summary,
            Err(error) => self.notice = Some(format!("{}: {error}", path.display())),
        }
        if self.changes_repo.as_deref() == Some(path.as_path()) {
            self.changes_repo = None;
        }
        let selected = self.selected().map(|repo| repo.path.clone());
        self.filter(selected);
    }

    /// Fetch and prune one repository, then re-read it in the background
    /// the way `revisit` does for a repository just left, rather than
    /// rescanning every repository for one fetch.
    fn fetch_selected(&mut self, path: PathBuf) {
        let name = git::label(&self.relative_path(&path).to_string_lossy());
        self.notice = Some(format!("Fetching {name}…"));
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let summary = git::output(&path, ["fetch", "--all", "--prune"])
                .and_then(|_| git::Summary::read(&path));
            let _ = sender.send((path, summary));
        });
        self.revisit = Some(receiver);
    }

    pub fn set_config(&mut self, config: Rc<Config>) {
        crate::theme::set(config.theme);
        self.scan.max_depth = config.max_depth;
        self.scan.jobs = config.jobs;
        self.config = config;
    }

    pub fn config_error(&mut self, error: io::Error) {
        self.notice = Some(format!("Config reload: {error}"));
    }

    pub fn return_from_tool(&mut self, result: io::Result<()>) {
        self.notice = result.err().map(|error| error.to_string());
        self.refresh();
    }

    pub fn busy(&self) -> bool {
        self.batch.is_some()
    }

    pub fn editing(&self) -> bool {
        if let Some(dialog) = &self.group_dialog {
            return dialog.typing();
        }
        self.searching && self.confirm.is_none() && self.report.is_none() && !self.busy()
    }

    pub fn refresh_if_idle(&mut self) {
        if !self.busy() && self.report.is_none() && self.confirm.is_none() {
            self.refresh_in_background();
        }
    }

    pub fn tick(&mut self) {
        if let Some(job) = &self.group_job {
            match job.try_recv() {
                Ok(message) => {
                    self.group_job = None;
                    self.notice = Some(message);
                }
                Err(mpsc::TryRecvError::Disconnected) => self.group_job = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        self.tick_preview();
        self.tick_changes();
        self.tick_revisit();
        if let Some(scanning) = &self.scanning {
            match scanning.try_recv() {
                Ok(scan) => {
                    self.scanning = None;
                    // A batch finishing meanwhile rescans again anyway.
                    if !self.busy() {
                        self.apply_scan(scan);
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.scanning = None,
            }
        }
        let Some(batch) = &self.batch else { return };
        let report = match batch.try_recv() {
            Ok(report) => report,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => vec!["The Git batch exited unexpectedly".into()],
        };
        self.batch = None;
        self.notice = None;
        self.report_nav.select(0, report.len());
        self.report = Some(report);
        self.refresh();
    }

    fn start_batch(&mut self, mode: git::Batch) {
        let (sender, receiver) = mpsc::channel();
        let root = self.root.clone();
        let scan = self.scan;
        let listed = self.group.as_ref().map(|(_, repos)| Arc::clone(repos));
        let main_branches = self.config.main_branches.clone();
        self.notice = Some(
            match mode {
                git::Batch::Fetch => "Fetching repositories…",
                git::Batch::Sync => "Syncing repositories…",
                git::Batch::Main => "Syncing main branches…",
            }
            .into(),
        );
        self.batch = Some(receiver);
        thread::spawn(move || {
            let _ = sender.send(git::batch_in(
                &root,
                scan,
                listed.as_deref(),
                mode,
                &main_branches,
            ));
        });
    }

    /// Show the selected repository's preview: the last one read at once
    /// (or a placeholder), with a fresh read queued for when the selection
    /// rests, so moving through the list and returning from a repository
    /// never wait for Git.
    fn ensure_preview(&mut self) {
        let Some(repo) = self.selected() else {
            self.preview = None;
            self.preview_version += 1;
            return;
        };
        let path = repo.path.clone();
        if self
            .preview
            .as_ref()
            .is_none_or(|(shown, _)| *shown != path)
        {
            let text = self
                .preview_cache
                .get(&path)
                .cloned()
                .unwrap_or_else(|| "Loading…".into());
            self.preview = Some((path.clone(), text));
            self.preview_version += 1;
            self.preview_offset = 0;
            self.preview_fresh = false;
        }
        let queued = |slot: Option<&PathBuf>| slot == Some(&path);
        if !self.preview_fresh
            && !queued(self.preview_due.as_ref().map(|(due, _)| due))
            && !queued(self.preview_job.as_ref().map(|(job, _)| job))
        {
            self.preview_due = Some((path, std::time::Instant::now()));
        }
    }

    pub fn preview_pending(&self) -> bool {
        self.preview_due.is_some()
            || self.preview_job.is_some()
            || self.changes_due.is_some()
            || self.changes_job.is_some()
    }

    fn tick_preview(&mut self) {
        if let Some((path, receiver)) = &self.preview_job {
            match receiver.try_recv() {
                Ok(text) => {
                    let path = path.clone();
                    self.preview_cache.insert(path.clone(), text.clone());
                    if self
                        .preview
                        .as_ref()
                        .is_some_and(|(shown, _)| *shown == path)
                    {
                        self.preview = Some((path, text));
                        self.preview_version += 1;
                        self.preview_fresh = true;
                    }
                    self.preview_job = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.preview_job = None,
            }
        }
        let rested = self
            .preview_due
            .as_ref()
            .is_some_and(|(_, since)| since.elapsed() >= std::time::Duration::from_millis(60));
        if rested && let Some((path, _)) = self.preview_due.take() {
            // A read for another repository is abandoned; its result is
            // dropped when it arrives.
            let (sender, receiver) = mpsc::channel();
            let target = path.clone();
            thread::spawn(move || {
                let text = git::preview(&target)
                    .unwrap_or_else(|error| format!("Cannot preview repository: {error}"));
                let _ = sender.send(text);
            });
            self.preview_job = Some((path, receiver));
        }
    }

    fn filter(&mut self, selected: Option<PathBuf>) {
        let query = self.query.to_lowercase();
        self.visible = self
            .repos
            .iter()
            .enumerate()
            .filter(|(_, repo)| {
                if self.dirty && !repo.dirty {
                    return false;
                }
                if self.attention && !repo.needs_attention() {
                    return false;
                }
                if query.is_empty() {
                    return true;
                }
                let path = self.relative_path(&repo.path);
                let row = format!(
                    "{} {} {} {}",
                    path.display(),
                    repo.branch,
                    repo.status,
                    repo.subject
                );
                query
                    .split_whitespace()
                    .all(|word| self.config.filter_mode.score(&row, word).is_some())
            })
            .map(|(index, _)| index)
            .collect();
        let index = selected
            .and_then(|path| {
                self.visible
                    .iter()
                    .position(|&index| self.repos[index].path == path)
            })
            .unwrap_or_default();
        self.nav.state.select(None);
        self.nav.select(index, self.visible.len());
    }

    pub fn paste(&mut self, text: &str) {
        if self.searching && !self.busy() && self.report.is_none() && self.confirm.is_none() {
            crate::append_paste(&mut self.query, text);
            self.filter(None);
        }
    }

    /// Wheel turns move through the repositories or scroll the preview, a
    /// click selects a repository, and clicking the selected one returns
    /// Enter to open it.
    pub fn mouse(&mut self, event: MouseEvent) -> Option<KeyEvent> {
        if self.report.is_some()
            || self.confirm.is_some()
            || self.confirm_group.is_some()
            || self.group_dialog.is_some()
            || self.busy()
        {
            return None;
        }
        let position = Position::new(event.column, event.row);
        let wheel = match event.kind {
            MouseEventKind::ScrollDown => 1,
            MouseEventKind::ScrollUp => -1,
            MouseEventKind::Down(MouseButton::Left) => 0,
            _ => return None,
        };
        if self.preview_area.contains(position) {
            if wheel == 0 && !self.preview_focus {
                self.focus_preview();
            } else if self.changes_shown {
                self.diff_offset = self.diff_offset.saturating_add_signed(wheel as isize * 3);
            } else {
                self.preview_offset = self.preview_offset.saturating_add_signed(wheel * 3);
            }
            return None;
        }
        if !self.rows_area.contains(position) {
            return None;
        }
        if wheel != 0 {
            let code = if wheel > 0 {
                KeyCode::Down
            } else {
                KeyCode::Up
            };
            self.nav
                .handle(KeyEvent::new(code, KeyModifiers::NONE), self.visible.len());
            return None;
        }
        let index = self.nav.state.offset() + usize::from(event.row - self.rows_area.y);
        if index >= self.visible.len() {
            return None;
        }
        if self.nav.state.selected() == Some(index) {
            self.searching = false;
            return Some(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        }
        self.nav.select(index, self.visible.len());
        None
    }

    /// Move into the preview and list the selected repository's changes,
    /// as if it were open. The view stays when focus returns to the list.
    fn focus_preview(&mut self) {
        // `preview: 0` hides the preview; there is nothing to focus.
        if self.selected().is_none() || self.config.preview == 0 {
            return;
        }
        self.changes_shown = true;
        self.preview_focus = true;
        self.diff_focus = false;
        self.sync_changes();
    }

    /// Close the changes view and show the plain repository preview again.
    fn hide_changes(&mut self) {
        self.changes_shown = false;
        self.preview_focus = false;
        self.diff_focus = false;
    }

    /// Reload the changed files when the selected repository differs from
    /// the one they were read from.
    /// Follow the selected repository: its changed files are read on
    /// another thread once the selection rests, so moving through the
    /// list never waits for Git.
    fn sync_changes(&mut self) {
        let path = self.selected().map(|repo| repo.path.clone());
        if path == self.changes_repo {
            return;
        }
        // A reload of the same repository (after a rescan) keeps the list
        // and the selected file on screen until the new read arrives.
        let same = path.is_some() && path == self.changes_owner;
        self.changes_repo.clone_from(&path);
        if path.is_none() {
            self.changes.clear();
            self.changes_owner = None;
            self.changes_loading = false;
            self.request_changes(None);
            self.change_diff_version += 1;
            self.change_diff = vec!["Select a repository".into()];
            return;
        }
        if !same {
            self.changes.clear();
            self.changes_owner = None;
            self.change_nav = Navigation::default();
            self.diff_offset = 0;
            self.changes_loading = true;
            self.change_diff_version += 1;
            self.change_diff = vec!["Loading…".into()];
        }
        let keep = self.selected_change().map(|file| file.path.clone());
        self.request_changes(Some(ChangesWork::Files { keep }));
    }

    fn selected_change(&self) -> Option<&ChangedFile> {
        self.changes.get(self.change_nav.state.selected()?)
    }

    /// Queue `work` for the shown repository, replacing (and dropping the
    /// reply of) any earlier request.
    fn request_changes(&mut self, work: Option<ChangesWork>) {
        self.changes_generation += 1;
        self.changes_job = None;
        self.changes_due = work.map(|work| (work, std::time::Instant::now()));
    }

    fn tick_changes(&mut self) {
        if let Some(receiver) = &self.changes_job {
            match receiver.try_recv() {
                Ok(reply) => {
                    self.changes_job = None;
                    if reply.generation == self.changes_generation {
                        self.apply_changes(reply);
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.changes_job = None,
            }
        }
        let rested = self
            .changes_due
            .as_ref()
            .is_some_and(|(_, since)| since.elapsed() >= std::time::Duration::from_millis(40));
        if !rested {
            return;
        }
        let (Some((work, _)), Some(repo)) = (self.changes_due.take(), self.changes_repo.clone())
        else {
            return;
        };
        let (sender, receiver) = mpsc::channel();
        let generation = self.changes_generation;
        thread::spawn(move || {
            let _ = sender.send(read_changes(&repo, work, generation));
        });
        self.changes_job = Some(receiver);
    }

    fn apply_changes(&mut self, reply: ChangesReply) {
        if let Some(files) = reply.files {
            self.changes_owner = Some(reply.repo);
            let offset = self.change_nav.state.offset();
            self.changes = files;
            self.changes_loading = false;
            self.change_nav.select(reply.selected, self.changes.len());
            *self.change_nav.state.offset_mut() = offset;
        }
        if self.change_diff != reply.diff {
            self.change_diff_version += 1;
            self.change_diff = reply.diff;
        }
    }

    /// The key after `Ctrl+W`: `l` focuses the changes on the right, `h` the
    /// repository list, and `w`, `Ctrl+W` or `p` switch between them.
    fn window_command(&mut self, key: KeyEvent) {
        let command = if control(key, 'w') {
            Some('w')
        } else {
            match key.code {
                KeyCode::Left => Some('h'),
                KeyCode::Right => Some('l'),
                _ => crate::typed_character(key),
            }
        };
        match command {
            Some('l') if self.preview_focus => self.diff_focus = true,
            Some('l') => self.focus_preview(),
            Some('h') if self.diff_focus => self.diff_focus = false,
            Some('h') => self.preview_focus = false,
            Some('w' | 'W' | 'p') if self.diff_focus => {
                self.preview_focus = false;
                self.diff_focus = false;
            }
            Some('w' | 'W' | 'p') if self.preview_focus => self.diff_focus = true,
            Some('w' | 'W' | 'p') => self.focus_preview(),
            Some('c' | 'q') => self.hide_changes(),
            _ => {}
        }
    }

    /// Read the selected file's diff on another thread; the last diff
    /// stays on screen meanwhile.
    fn load_change_diff(&mut self) {
        self.diff_offset = 0;
        let Some(file) = self.selected_change() else {
            self.request_changes(None);
            self.change_diff_version += 1;
            self.change_diff = vec!["No changes".into()];
            return;
        };
        let work = if file.path == "/" {
            ChangesWork::Whole(self.changes[1..].to_vec())
        } else {
            ChangesWork::File(file.clone())
        };
        self.request_changes(Some(work));
    }

    /// Keys while the preview has focus; `None` lets the dashboard handle
    /// the key (Enter opens the repository, Ctrl shortcuts still work).
    fn handle_preview(&mut self, key: KeyEvent) -> Option<Action> {
        // With the diff focused, `j`/`k`/arrows scroll it instead of moving
        // the file selection.
        let diff_nav = self.diff_focus
            && (matches!(crate::typed_character(key), Some('j' | 'k'))
                || matches!(key.code, KeyCode::Down | KeyCode::Up));
        // A count typed before a scroll key multiplies it (`12J`).
        let scrolls = matches!(crate::typed_character(key), Some('J' | 'K'))
            || diff_nav
            || matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
            || control(key, 'd')
            || control(key, 'u');
        let count = if scrolls {
            self.change_nav.count.take().unwrap_or(1)
        } else {
            1
        };
        let page = self.diff_page.max(1).saturating_mul(count);
        let step = 3usize.saturating_mul(count);
        match (key.code, crate::typed_character(key)) {
            // At full size the list is hidden: Tab only toggles between the
            // file list and the diff.
            (KeyCode::Tab | KeyCode::BackTab, _) if self.screen == ScreenMode::Full => {
                self.diff_focus = !self.diff_focus;
            }
            // Tab steps forward: files → diff → the repository list. Shift+Tab
            // steps back the same way.
            (KeyCode::Tab, _) if !self.diff_focus => self.diff_focus = true,
            (KeyCode::Tab, _) => {
                self.diff_focus = false;
                self.preview_focus = false;
            }
            (KeyCode::BackTab, _) if self.diff_focus => self.diff_focus = false,
            (KeyCode::BackTab, _) => self.preview_focus = false,
            (KeyCode::Left, _) | (_, Some('h')) => {
                self.preview_focus = false;
                self.diff_focus = false;
            }
            // Esc returns to the normal size before it closes the changes.
            (KeyCode::Esc, _) if self.screen != ScreenMode::Normal => {
                self.screen = ScreenMode::Normal;
            }
            (KeyCode::Esc, _) | (_, Some('q')) => self.hide_changes(),
            (_, Some(ch @ ('+' | '_'))) => self.screen = self.screen.step(ch == '+'),
            (_, Some('W')) => {
                git::toggle_wrap_diffs();
            }
            (_, Some('J')) => self.diff_offset = self.diff_offset.saturating_add(step),
            (_, Some('K')) => self.diff_offset = self.diff_offset.saturating_sub(step),
            (KeyCode::Down, _) | (_, Some('j')) if self.diff_focus => {
                self.diff_offset = self.diff_offset.saturating_add(count);
            }
            (KeyCode::Up, _) | (_, Some('k')) if self.diff_focus => {
                self.diff_offset = self.diff_offset.saturating_sub(count);
            }
            (KeyCode::PageDown, _) => self.diff_offset = self.diff_offset.saturating_add(page),
            (KeyCode::PageUp, _) => self.diff_offset = self.diff_offset.saturating_sub(page),
            _ if control(key, 'd') => self.diff_offset = self.diff_offset.saturating_add(page / 2),
            _ if control(key, 'u') => self.diff_offset = self.diff_offset.saturating_sub(page / 2),
            _ => {
                let previous = self.change_nav.state.selected();
                if !self.change_nav.handle(key, self.changes.len()) {
                    return None;
                }
                if self.change_nav.state.selected() != previous {
                    self.load_change_diff();
                }
            }
        }
        Some(Action::Stay)
    }

    pub fn handle(&mut self, key: KeyEvent) -> Action {
        if let Some(help) = &mut self.help {
            if let crate::keys::Outcome::Close = help.handle(key) {
                self.help = None;
            }
            return Action::Stay;
        }
        if !self.searching && self.report.is_none() && crate::typed_character(key) == Some('?') {
            self.help = Some(crate::keys::Help::new(Some("Workspace")));
            return Action::Stay;
        }
        if let Some(report) = &self.report {
            if matches!(key.code, KeyCode::Esc | KeyCode::Enter)
                || crate::typed_character(key) == Some('q')
            {
                self.report = None;
            } else {
                self.report_nav.handle(key, report.len());
            }
            return Action::Stay;
        }
        if self.busy() {
            return Action::Stay;
        }
        if let Some(dialog) = &mut self.group_dialog {
            match dialog.handle(key) {
                crate::group_dialog::Step::Stay => {}
                crate::group_dialog::Step::Cancel => self.group_dialog = None,
                crate::group_dialog::Step::Done(notice, job) => {
                    self.group_dialog = None;
                    self.notice = Some(notice);
                    self.group_job = job;
                }
            }
            return Action::Stay;
        }
        if let Some(listed) = self.confirm_group.take() {
            if crate::typed_character(key) == Some('y') {
                match crate::group_dialog::GroupDialog::open(listed) {
                    Ok(dialog) => self.group_dialog = Some(dialog),
                    Err(error) => self.notice = Some(error),
                }
                return Action::Stay;
            }
            if !(matches!(key.code, KeyCode::Esc) || crate::typed_character(key) == Some('n')) {
                self.confirm_group = Some(listed);
            }
            return Action::Stay;
        }
        if let Some(mode) = self.confirm {
            if matches!(key.code, KeyCode::Esc) || crate::typed_character(key) == Some('n') {
                self.confirm = None;
            } else if crate::typed_character(key) == Some('y') {
                self.confirm = None;
                self.start_batch(mode);
            }
            return Action::Stay;
        }
        if self.window_prefix {
            self.window_prefix = false;
            self.notice = None;
            self.window_command(key);
            return Action::Stay;
        }
        if control(key, 'w') && !self.searching {
            self.window_prefix = true;
            self.notice = Some("Ctrl+W · l changes · h list · w/p switch · c close changes".into());
            return Action::Stay;
        }
        if self.preview_focus
            && let Some(action) = self.handle_preview(key)
        {
            return action;
        }
        if control(key, 's') {
            self.confirm = Some(git::Batch::Sync);
            return Action::Stay;
        }
        if control(key, 'b') {
            self.confirm = Some(git::Batch::Main);
            return Action::Stay;
        }
        if control(key, 'u') {
            self.start_batch(git::Batch::Fetch);
            return Action::Stay;
        }
        if self.changes_shown && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) {
            let page = self.diff_page.max(1);
            self.diff_offset = if key.code == KeyCode::PageUp {
                self.diff_offset.saturating_sub(page)
            } else {
                self.diff_offset.saturating_add(page)
            };
            return Action::Stay;
        }
        if matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) {
            self.preview_offset = if key.code == KeyCode::PageUp {
                self.preview_offset.saturating_sub(8)
            } else {
                self.preview_offset.saturating_add(8)
            };
            return Action::Stay;
        }
        // Enter accepts the search like Vim's `/`, leaving the filtered list
        // in normal mode; a second Enter opens the selection.
        if self.searching && key.code == KeyCode::Enter {
            self.searching = false;
            return Action::Stay;
        }
        if let Some(path) = self.selected().map(|repo| repo.path.clone()) {
            if control(key, 't') || (self.session_mode && key.code == KeyCode::Enter) {
                return Action::Run(self.config.session(&path));
            }
            if control(key, 'e') {
                let mut command = self.config.editor(&path);
                command.arg(&path);
                return Action::Run(command);
            }
            if control(key, 'o') {
                let mut command = Command::new(env::var_os("SHELL").unwrap_or_else(|| "sh".into()));
                command.current_dir(&path);
                return Action::Run(command);
            }
            if control(key, 'g') {
                match git::browser_url(&path) {
                    Ok(url) => return Action::Run(self.config.open_link(&path, &url)),
                    Err(error) => self.notice = Some(error.to_string()),
                }
                return Action::Stay;
            }
            if !self.searching && crate::typed_character(key) == Some('f') {
                self.fetch_selected(path);
                return Action::Stay;
            }
            if key.code == KeyCode::Enter {
                return match crate::viewer(&self.config, &path) {
                    Some(command) => Action::Run(command),
                    None => Action::Open(path),
                };
            }
        }
        if control(key, 'r') {
            self.refresh();
            return Action::Stay;
        }
        if control(key, 'd') {
            let selected = self.selected().map(|repo| repo.path.clone());
            self.dirty = !self.dirty;
            self.filter(selected);
            return Action::Stay;
        }
        if !self.searching && crate::typed_character(key) == Some('a') {
            let listed: Vec<PathBuf> = self
                .visible
                .iter()
                .map(|&index| self.repos[index].path.clone())
                .collect();
            if listed.is_empty() {
                self.notice = Some("No repositories listed".into());
                return Action::Stay;
            }
            self.confirm_group = Some(listed);
            return Action::Stay;
        }
        if !self.searching && crate::typed_character(key) == Some('c') {
            let selected = self.selected().map(|repo| repo.path.clone());
            self.attention = !self.attention;
            self.filter(selected);
            return Action::Stay;
        }
        if key.code == KeyCode::Esc {
            if self.searching {
                self.searching = false;
            } else if self.screen != ScreenMode::Normal {
                self.screen = ScreenMode::Normal;
            } else if self.changes_shown {
                self.hide_changes();
            } else if self.query.is_empty() && self.attention {
                let selected = self.selected().map(|repo| repo.path.clone());
                self.attention = false;
                self.filter(selected);
            } else if self.query.is_empty() {
                return Action::Quit;
            } else {
                self.query.clear();
                self.filter(None);
            }
            return Action::Stay;
        }
        if self.searching {
            if ['n', 'p', 'j', 'k'].into_iter().any(|ch| control(key, ch)) {
                let code = if control(key, 'n') || control(key, 'j') {
                    KeyCode::Down
                } else {
                    KeyCode::Up
                };
                self.nav
                    .handle(KeyEvent::new(code, KeyModifiers::NONE), self.visible.len());
            } else if matches!(key.code, KeyCode::Up | KeyCode::Down) {
                self.nav.handle(key, self.visible.len());
            } else if control(key, 'w') {
                self.query.clear();
                self.filter(None);
            } else if key.code == KeyCode::Backspace {
                self.query.pop();
                self.filter(None);
            } else if let Some(ch) = crate::typed_character(key) {
                self.query.push(ch);
                self.filter(None);
            }
        } else if matches!(key.code, KeyCode::Right | KeyCode::Tab | KeyCode::BackTab)
            || crate::typed_character(key) == Some('l')
        {
            self.focus_preview();
        } else if let Some(ch @ ('+' | '_')) = crate::typed_character(key) {
            self.screen = self.screen.step(ch == '+');
        } else if !self.nav.handle(key, self.visible.len())
            && let Some(ch @ ('/' | 'i' | 'q')) = crate::typed_character(key)
        {
            if ch == 'q' {
                return Action::Quit;
            }
            self.searching = true;
        }
        Action::Stay
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        let [title, search, contents, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(3),
        ])
        .areas(frame.area());
        frame.render_widget(
            Line::styled(
                format!(" yaan / {}", self.place()),
                Color::Cyan,
            ),
            title,
        );
        if let Some(help) = &mut self.help {
            let area = Rect {
                y: search.y,
                height: footer.bottom().saturating_sub(search.y),
                ..search
            };
            help.draw(frame, area);
            return;
        }
        let mode = if self.searching { "SEARCH" } else { "NORMAL" };
        let filter = match (self.attention, self.dirty) {
            (true, _) => "conflicts",
            (false, true) => "dirty",
            (false, false) => "repos",
        };
        let waiting = self
            .repos
            .iter()
            .filter(|repo| repo.needs_attention())
            .count();
        let mut spans = vec![Span::raw(format!(
            " {mode} /{}  [{filter}: {}/{}]",
            self.query,
            self.visible.len(),
            self.repos.len()
        ))];
        if waiting > 0 {
            spans.push(Span::styled(
                format!(
                    "  ⚠ {waiting} repo{} need{} you (merge/rebase/conflicts) · c to show only them",
                    if waiting == 1 { "" } else { "s" },
                    if waiting == 1 { "s" } else { "" },
                ),
                Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
            ));
        }
        frame.render_widget(Line::from(spans), search);

        if let Some(report) = &self.report {
            let list = List::new(report.iter().map(|line| git::label(line)))
                .block(Block::bordered().title("Git batch results · Esc close"))
                .highlight_symbol("› ")
                .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
            self.report_nav.set_page(contents.height);
            frame.render_stateful_widget(list, contents, &mut self.report_nav.state);
            return;
        }
        let [table, preview] = if self.config.preview == 0 {
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(0)]).areas(contents)
        } else if self.screen != ScreenMode::Normal {
            // `+` grows the preview/changes; the list keeps working.
            self.screen
                .layout(contents, Some(100 - self.config.preview))
                .areas(contents)
        } else if contents.width >= 110 {
            Layout::horizontal([
                Constraint::Percentage(100 - self.config.preview),
                Constraint::Percentage(self.config.preview),
            ])
            .areas(contents)
        } else {
            Layout::vertical([
                Constraint::Percentage(100 - self.config.preview),
                Constraint::Percentage(self.config.preview),
            ])
            .areas(contents)
        };
        let [columns, rows] =
            Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(table);
        self.rows_area = rows;
        self.preview_area = preview;
        let widths = self.config.widths;
        let headers: String = ["Repository", "Changes", "Branch", "Updated", "Last commit"]
            .into_iter()
            .zip(widths)
            .map(|(text, width)| column(text, width))
            .collect::<Vec<_>>()
            .join(" ");
        frame.render_widget(
            Line::styled(format!("  {headers}"), Color::DarkGray),
            columns,
        );
        if self.visible.is_empty() {
            let message = if self.repos.is_empty() {
                "No Git repositories found"
            } else {
                "No matching repositories"
            };
            frame.render_widget(Paragraph::new(message), rows);
        } else {
            let list = List::new(self.visible.iter().map(|&index| {
                let repo = &self.repos[index];
                let path = self.relative_path(&repo.path).to_string_lossy();
                let badge = if repo.dirty {
                    &self.config.dirty_icon
                } else {
                    &self.config.clean_icon
                };
                let status = repo
                    .status
                    .replace('↑', "\u{1}")
                    .replace('↓', &self.config.behind_icon)
                    .replace('\u{1}', &self.config.ahead_icon);
                let status = if badge.is_empty() {
                    status
                } else {
                    format!("{badge} {status}")
                };
                // A stopped merge or conflicts lead the column in red.
                let status = match repo.attention_badge() {
                    Some(alert) => format!("{alert} {status}"),
                    None => status,
                };
                let status_style = if repo.needs_attention() {
                    Style::new().fg(Color::Red).add_modifier(Modifier::BOLD)
                } else if repo.dirty {
                    Style::new().fg(Color::Yellow)
                } else {
                    Style::new().fg(Color::Green)
                };
                let row = Line::from(vec![
                    format!("{} ", column(&git::label(&path), widths[0])).into(),
                    Span::styled(column(&status, widths[1]), status_style),
                    " ".into(),
                    Span::styled(column(&repo.branch, widths[2]), Color::Green),
                    " ".into(),
                    Span::styled(column(&repo.updated, widths[3]), Color::Blue),
                    format!(" {}", column(&repo.subject, widths[4])).into(),
                ]);
                ListItem::new(row)
            }))
            .highlight_symbol("› ")
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
            self.nav.set_page(rows.height);
            frame.render_stateful_widget(list, rows, &mut self.nav.state);
        }
        if self.changes_shown && preview.width > 0 && preview.height > 0 {
            self.sync_changes();
            self.draw_changes(frame, preview);
        } else if preview.width > 0 && preview.height > 0 {
            self.ensure_preview();
            // Colored once per preview text, not on every frame.
            let version = self.preview_version;
            if self
                .preview_rows
                .as_ref()
                .is_none_or(|(colored, _)| *colored != version)
            {
                let rows = self.preview.as_ref().map_or_else(
                    || vec![Line::raw("Select a repository")],
                    |(_, text)| {
                        let lines: Vec<String> = text.lines().map(git::label).collect();
                        crate::log_colors::overview(lines.iter().map(String::as_str))
                    },
                );
                self.preview_rows = Some((version, rows));
            }
            let rows = self
                .preview_rows
                .as_ref()
                .map_or(&[][..], |(_, rows)| rows.as_slice());
            let height = usize::from(preview.height.saturating_sub(2));
            let maximum = rows.len().saturating_sub(height);
            self.preview_offset = self
                .preview_offset
                .min(maximum.min(u16::MAX as usize) as u16);
            let text: Vec<Line> = rows
                .iter()
                .skip(usize::from(self.preview_offset))
                .take(height)
                .cloned()
                .collect();
            frame.render_widget(
                Paragraph::new(text)
                    .block(Block::bordered().title("Preview · PgUp/PgDn")),
                preview,
            );
        }
        let esc = if self.searching {
            "Esc normal mode"
        } else if self.screen != ScreenMode::Normal {
            "Esc normal size"
        } else if self.changes_shown {
            "Esc close changes"
        } else if self.attention {
            "Esc show all"
        } else if !self.query.is_empty() {
            "Esc clear search"
        } else {
            "q quit"
        };
        let mut items: Vec<&str> = if self.searching {
            vec!["type to search", "↑/↓ move", "Enter keep", "^W clear"]
        } else if self.diff_focus {
            vec![
                "j/k scroll",
                "Tab file",
                "+/_ size",
                "W wrap",
                "h list",
            ]
        } else if self.preview_focus {
            vec![
                "j/k file",
                "J/K scroll",
                "Tab diff",
                "Enter open",
                "+/_ size",
                "W wrap",
                "h list",
            ]
        } else {
            vec![
                "j/k move",
                "Enter open",
                "l changes",
                "/ search",
                "c conflicts",
                "^D dirty",
                "a group all",
                "+/_ size",
            ]
        };
        items.push(esc);
        let keys = crate::fit_keys(&items, footer.width);
        let tools = [
            ("Enter open", 0),
            ("^T session", 1),
            ("^E editor", 2),
            ("^G web", 3),
            ("^O shell", 4),
            ("^S sync", 5),
            ("^B main", 8),
            ("^U fetch", 6),
            ("^R refresh", 7),
        ]
        .into_iter()
        .map(|(name, index)| {
            let icon = self
                .config
                .shortcut_icons
                .get(index)
                .map_or("", String::as_str);
            if icon.is_empty() {
                name.to_owned()
            } else {
                format!("{icon} {name}")
            }
        })
        .collect::<Vec<_>>()
        .join(" · ");
        let mut lines = vec![
            Line::styled(keys, Color::DarkGray),
            Line::styled(format!(" {tools}"), Color::DarkGray),
        ];
        if let Some(notice) = &self.notice {
            lines.push(Line::styled(
                format!(" {}", git::label(notice)),
                Color::Yellow,
            ));
        } else if let Some(issue) = self.issues.first() {
            lines.push(Line::styled(
                format!(
                    " {} scan issue(s): {}",
                    self.issues.len(),
                    git::label(issue)
                ),
                Color::Yellow,
            ));
        }
        frame.render_widget(Paragraph::new(lines), footer);
        self.draw_confirm(frame);
        self.draw_confirm_group(frame);
        if let Some(dialog) = &mut self.group_dialog {
            dialog.draw(frame);
        }
    }

    /// The Ctrl+S / Ctrl+B confirmation, centered over the list.
    /// The `a` confirmation, centered over the list.
    fn draw_confirm_group(&self, frame: &mut Frame) {
        let Some(listed) = &self.confirm_group else {
            return;
        };
        let scope = if self.query.is_empty() && !self.dirty && !self.attention {
            "every repository in this workspace".to_owned()
        } else {
            "the repositories the list shows (search and filters apply)".to_owned()
        };
        let body = format!(
            "Put {} in a group? That is {scope}.\n\nNext you pick the group or make a new one. Each repository leaves any other group, and when the group has a profile, it is set in each of them.",
            if listed.len() == 1 {
                "1 repository".to_owned()
            } else {
                format!("{} repositories", listed.len())
            }
        );
        let area = frame.area();
        let width = area.width.saturating_sub(4).min(72);
        let inner = usize::from(width.saturating_sub(2).max(1));
        let rows: usize = body
            .lines()
            .map(|line| line.chars().count().div_ceil(inner).max(1))
            .sum();
        let height = u16::try_from(rows).unwrap_or(u16::MAX).saturating_add(3);
        let popup = crate::actions::centered(area, width, height);
        frame.render_widget(Clear, popup);
        frame.render_widget(
            Paragraph::new(body)
                .wrap(ratatui::widgets::Wrap { trim: false })
                .block(
                    Block::bordered()
                        .border_type(BorderType::Rounded)
                        .title(Line::styled(
                            " Group repositories ",
                            Style::new().add_modifier(Modifier::BOLD),
                        ))
                        .title_bottom(Line::styled(" y continue · Esc cancel ", Color::DarkGray)),
                ),
            popup,
        );
    }

    fn draw_confirm(&self, frame: &mut Frame) {
        let Some(batch) = self.confirm else { return };
        let mode = match (&self.group, self.scan.recursive) {
            (Some((_, repos)), _) => format!("the group's {} repositories", repos.len()),
            (None, Some(depth)) => format!("recursive depth {depth}"),
            (None, None) => format!("shallow (fallback depth {})", self.scan.max_depth),
        };
        let (summary, title) = if batch == git::Batch::Main {
            (
                "Fetch origin and fast-forward main/master, stashing local changes (untracked files too) where it is checked out, under:",
                " Sync main branches ",
            )
        } else {
            (
                "Fetch, fast-forward clean branches, and push ahead-only branches under:",
                " Sync workspace ",
            )
        };
        let body = format!(
            "{summary}\n{}\n\nScope: {mode}. Search and dirty filters do not limit this operation.",
            self.place()
        );
        let area = frame.area();
        let width = area.width.saturating_sub(4).min(72);
        // Wrapped lines inside the borders, with a row to spare for words
        // that wrap early.
        let inner = usize::from(width.saturating_sub(2).max(1));
        let rows: usize = body
            .lines()
            .map(|line| line.chars().count().div_ceil(inner).max(1))
            .sum();
        let height = u16::try_from(rows).unwrap_or(u16::MAX).saturating_add(3);
        let popup = crate::actions::centered(area, width, height);
        frame.render_widget(Clear, popup);
        frame.render_widget(
            Paragraph::new(body)
                .wrap(ratatui::widgets::Wrap { trim: false })
                .block(
                    Block::bordered()
                        .border_type(BorderType::Rounded)
                        .title(Line::styled(
                            title,
                            Style::new().add_modifier(Modifier::BOLD),
                        ))
                        .title_bottom(Line::styled(" y sync · Esc cancel ", Color::DarkGray)),
                ),
            popup,
        );
    }
}

impl Dashboard {
    /// The focused preview: the repository's changed files on top and the
    /// selected file's diff below.
    fn draw_changes(&mut self, frame: &mut Frame, area: Rect) {
        let active = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
        let inactive = Style::new().fg(Color::DarkGray);
        let files_focus = if self.preview_focus && !self.diff_focus {
            active
        } else {
            inactive
        };
        let diff_focus_style = if self.diff_focus { active } else { inactive };
        // Zoomed (or wide enough), files sit on the left and the diff on the
        // right, like the repository view; otherwise files stack above.
        let [files, diff] = if self.screen == ScreenMode::Full || area.width >= 140 {
            Layout::horizontal([Constraint::Percentage(30), Constraint::Fill(1)]).areas(area)
        } else {
            let list_height = u16::try_from(self.changes.len())
                .unwrap_or(u16::MAX)
                .saturating_add(2)
                .clamp(3, (area.height / 3).max(3));
            Layout::vertical([Constraint::Length(list_height), Constraint::Fill(1)]).areas(area)
        };
        let name = self.selected().map_or_else(String::new, |repo| {
            git::label(&self.relative_path(&repo.path).to_string_lossy())
        });
        let items: Vec<_> = self
            .changes
            .iter()
            .map(|ChangedFile { status, path, previous, .. }| {
                if path == "/" {
                    return ListItem::new(Line::styled("▼ /", Color::Cyan));
                }
                let path = match previous {
                    Some(previous) => format!("{previous} → {path}"),
                    None => path.clone(),
                };
                let color = if status.starts_with('?') || !status.ends_with('.') {
                    Color::Red
                } else {
                    Color::Green
                };
                ListItem::new(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(format!("{status} "), Color::Yellow),
                    Span::styled(git::label(&path), color),
                ]))
            })
            .collect();
        let keys = if self.preview_focus {
            "j/k file · Tab diff · h list · Esc close · +/_ size · Enter open"
        } else {
            "l focus · Esc close"
        };
        let title = if self.changes_loading {
            format!("{name} · loading… · {keys}")
        } else if items.is_empty() {
            format!("{name} · no changes · {keys}")
        } else {
            format!(
                "{name} · {} changed · {keys}",
                self.changes.len().saturating_sub(1)
            )
        };
        let list = List::new(items)
            .block(Block::bordered().border_style(files_focus).title(title))
            .highlight_symbol("› ")
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        self.change_nav.set_page(files.height);
        frame.render_stateful_widget(list, files, &mut self.change_nav.state);
        self.diff_page = usize::from(diff.height.saturating_sub(2)).max(1);
        let rows = self.change_render.rows(
            self.change_diff_version,
            diff.width.saturating_sub(2),
            || self.change_diff.iter().map(String::as_str),
        );
        self.diff_offset = self
            .diff_offset
            .min(rows.len().saturating_sub(self.diff_page));
        let lines: Vec<_> = rows
            .iter()
            .skip(self.diff_offset)
            .take(self.diff_page)
            .cloned()
            .collect();
        let diff_title = if self.diff_focus {
            "Diff · j/k/J/K PgUp/PgDn scroll · Tab file"
        } else {
            "Diff · J/K PgUp/PgDn scroll"
        };
        frame.render_widget(
            Paragraph::new(lines).block(
                Block::bordered()
                    .border_style(diff_focus_style)
                    .title(diff_title),
            ),
            diff,
        );
    }
}

/// One row of the changes view.
#[derive(Clone, Debug, PartialEq)]
struct ChangedFile {
    /// Porcelain v2 `XY`, such as `.M` or `??`.
    status: String,
    path: String,
    /// The path before a rename or copy.
    previous: Option<String>,
    untracked: bool,
}

impl ChangedFile {
    fn root() -> Self {
        Self {
            status: "▼".into(),
            path: "/".into(),
            previous: None,
            untracked: false,
        }
    }
}

/// What to read for the changes view.
enum ChangesWork {
    /// The changed files, keeping `keep` selected if it is still changed,
    /// and that file's diff (all changes without it).
    Files { keep: Option<String> },
    File(ChangedFile),
    /// Every change: the files after the `/` row.
    Whole(Vec<ChangedFile>),
}

struct ChangesReply {
    generation: u64,
    repo: PathBuf,
    /// The changed files, when the request read them.
    files: Option<Vec<ChangedFile>>,
    selected: usize,
    diff: Vec<String>,
}

fn read_changes(repo: &Path, work: ChangesWork, generation: u64) -> ChangesReply {
    let file_diff = |file: &ChangedFile, files: &[ChangedFile]| {
        if file.path == "/" {
            whole_diff(repo, &files[1..])
        } else {
            diff_lines(single_diff(repo, file))
        }
    };
    match work {
        ChangesWork::Files { keep } => {
            let files = match git::status(repo, true) {
                Ok(status) => status
                    .changes
                    .iter()
                    .map(|change| ChangedFile {
                        status: format!("{}{}", change.index, change.working),
                        path: change.path.to_string_lossy().into_owned(),
                        previous: change
                            .previous_path()
                            .map(|path| path.to_string_lossy().into_owned()),
                        untracked: change.untracked(),
                    })
                    .collect::<Vec<_>>(),
                Err(error) => {
                    return ChangesReply {
                        generation,
                        repo: repo.to_owned(),
                        files: Some(Vec::new()),
                        selected: 0,
                        diff: vec![format!("Cannot read changes: {error}")],
                    };
                }
            };
            if files.is_empty() {
                return ChangesReply {
                    generation,
                    repo: repo.to_owned(),
                    files: Some(files),
                    selected: 0,
                    diff: vec!["No changes".into()],
                };
            }
            // A root entry first, like the repository's file tree: it
            // shows every change at once.
            let files: Vec<_> = std::iter::once(ChangedFile::root()).chain(files).collect();
            let selected = keep
                .and_then(|keep| files.iter().position(|file| file.path == keep))
                .unwrap_or(0);
            let diff = file_diff(&files[selected], &files);
            ChangesReply {
                generation,
                repo: repo.to_owned(),
                files: Some(files),
                selected,
                diff,
            }
        }
        ChangesWork::File(file) => ChangesReply {
            generation,
            repo: repo.to_owned(),
            files: None,
            selected: 0,
            diff: diff_lines(single_diff(repo, &file)),
        },
        ChangesWork::Whole(files) => ChangesReply {
            generation,
            repo: repo.to_owned(),
            files: None,
            selected: 0,
            diff: whole_diff(repo, &files),
        },
    }
}

/// Git's output, or why it failed. `--no-index` exits with 1 when the
/// files differ, which is not a failure.
fn run_diff(repo: &Path, args: &[&str]) -> Result<String, String> {
    let output = git::literal_command(repo)
        .args(args)
        .output()
        .map_err(|error| error.to_string())?;
    let no_index = args.contains(&"--no-index");
    if output.status.success() || (no_index && output.status.code() == Some(1)) {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let error = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Err(if error.is_empty() {
        format!("git diff failed ({})", output.status)
    } else {
        error
    })
}

/// Staged and unstaged changes to `paths` (all when empty), with renames
/// detected. Before the first commit there is no HEAD, so the staged
/// changes are read against the empty tree and the unstaged ones after.
fn tracked_diff(repo: &Path, paths: &[&str]) -> Result<String, String> {
    let with_paths = |args: &[&str]| -> Vec<String> {
        args.iter()
            .chain(std::iter::once(&"--"))
            .chain(paths)
            .map(|arg| (*arg).to_owned())
            .collect()
    };
    let run = |args: &[&str]| {
        let args = with_paths(args);
        run_diff(repo, &args.iter().map(String::as_str).collect::<Vec<_>>())
    };
    let has_head = git::command(repo)
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .output()
        .is_ok_and(|output| output.status.success());
    if has_head {
        run(&["diff", "--no-color", "-M", "HEAD"])
    } else {
        Ok(run(&["diff", "--no-color", "-M", "--cached"])? + &run(&["diff", "--no-color"])?)
    }
}

fn single_diff(repo: &Path, file: &ChangedFile) -> Result<String, String> {
    if file.untracked {
        return run_diff(
            repo,
            &["diff", "--no-color", "--no-index", "--", "/dev/null", &file.path],
        );
    }
    // The old path too, so a rename shows as one.
    let mut paths = vec![file.path.as_str()];
    paths.extend(file.previous.as_deref());
    tracked_diff(repo, &paths)
}

fn diff_lines(diff: Result<String, String>) -> Vec<String> {
    match diff {
        Ok(text) if text.is_empty() => vec!["No textual changes".into()],
        Ok(text) => text.lines().map(str::to_owned).collect(),
        Err(error) => error
            .lines()
            .enumerate()
            .map(|(index, line)| {
                if index == 0 {
                    format!("Cannot read diff: {line}")
                } else {
                    line.to_owned()
                }
            })
            .collect(),
    }
}

/// Every change in the repository: tracked changes against HEAD, then each
/// untracked file (the first 50) as a new file.
fn whole_diff(repo: &Path, changes: &[ChangedFile]) -> Vec<String> {
    let mut text = match tracked_diff(repo, &[]) {
        Ok(text) => text,
        Err(error) => format!("Cannot read diff: {error}\n"),
    };
    for file in changes.iter().filter(|file| file.untracked).take(50) {
        match single_diff(repo, file) {
            Ok(diff) => text.push_str(&diff),
            Err(error) => text.push_str(&format!("Cannot read diff of {}: {error}\n", file.path)),
        }
    }
    diff_lines(Ok(text))
}

fn column(value: &str, width: u16) -> String {
    let mut remaining = usize::from(width);
    let mut output = String::new();
    for ch in value.chars() {
        let cells = ch.width().unwrap_or_default();
        if cells > remaining {
            break;
        }
        remaining -= cells;
        output.push(ch);
    }
    output.extend(std::iter::repeat_n(' ', remaining));
    output
}

/// The deepest folder holding every one of `repos`; for one repository,
/// the folder it is in.
fn shared_folder(repos: &[PathBuf]) -> PathBuf {
    let Some(first) = repos.first() else {
        return PathBuf::from("/");
    };
    let mut shared = if repos.len() == 1 {
        first.parent().unwrap_or(first).to_owned()
    } else {
        first.clone()
    };
    for repo in &repos[1..] {
        while !repo.starts_with(&shared) {
            if !shared.pop() {
                break;
            }
        }
    }
    shared
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(path: &Path, args: &[&str]) {
        git::checked(git::command(path).args(args).output().unwrap()).unwrap();
    }

    fn init(path: &Path) {
        git(path, &["init", "--initial-branch=main"]);
        git(path, &["config", "user.name", "Yaan Test"]);
        git(path, &["config", "user.email", "test@example.invalid"]);
        git(path, &["config", "commit.gpgsign", "false"]);
        git(path, &["config", "core.hooksPath", ".git/hooks"]);
    }

    #[test]
    fn a_group_workspace_lists_only_its_repositories() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (first, second, other) = (
            root.join("clients/a/api"),
            root.join("clients/b/web"),
            root.join("clients/a/other"),
        );
        for repo in [&first, &second, &other] {
            std::fs::create_dir_all(repo).unwrap();
            init(repo);
        }
        let gone = root.join("clients/gone");
        let dashboard = Dashboard::group(
            "clients".into(),
            vec![first.clone(), second.clone(), gone],
            Rc::new(Config::default()),
        );
        assert_eq!(dashboard.root, root.join("clients"));
        let mut listed: Vec<_> = dashboard
            .repos
            .iter()
            .map(|repo| repo.path.clone())
            .collect();
        listed.sort();
        assert_eq!(listed, [first, second]);
        assert_eq!(dashboard.issues.len(), 1, "{:?}", dashboard.issues);
        assert_eq!(dashboard.place(), "group clients");
        assert_eq!(
            shared_folder(&[root.join("x/repo")]),
            root.join("x"),
            "one repository: the folder it is in"
        );
    }

    fn files(repo: &Path) -> (Vec<ChangedFile>, Vec<String>) {
        let reply = read_changes(repo, ChangesWork::Files { keep: None }, 0);
        (reply.files.unwrap(), reply.diff)
    }

    #[test]
    fn changes_before_the_first_commit_show_their_diff() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        init(repo);
        std::fs::write(repo.join("staged"), "new\n").unwrap();
        git(repo, &["add", "staged"]);
        std::fs::write(repo.join("loose"), "untracked\n").unwrap();
        let (files, diff) = files(repo);
        assert_eq!(files.len(), 3, "root, staged, untracked");
        let text = diff.join("\n");
        assert!(text.contains("+new"), "{text}");
        assert!(text.contains("+untracked"), "{text}");
        assert!(!text.contains("Cannot read"), "{text}");
        let staged = files.iter().find(|file| file.path == "staged").unwrap();
        let single = read_changes(repo, ChangesWork::File(staged.clone()), 0).diff;
        assert!(single.join("\n").contains("+new"), "{single:?}");
    }

    #[test]
    fn renamed_files_diff_as_renames() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        init(repo);
        std::fs::write(repo.join("old"), "one\ntwo\nthree\nfour\n").unwrap();
        git(repo, &["add", "old"]);
        git(repo, &["commit", "-m", "first"]);
        git(repo, &["mv", "old", "new"]);
        let (files, _) = files(repo);
        let renamed = files.iter().find(|file| file.path == "new").unwrap();
        assert_eq!(renamed.previous.as_deref(), Some("old"));
        let diff = read_changes(repo, ChangesWork::File(renamed.clone()), 0).diff;
        let text = diff.join("\n");
        assert!(text.contains("rename from old"), "{text}");
        assert!(!text.contains("-one"), "{text}");
    }

    #[test]
    fn diff_errors_are_shown() {
        let temp = tempfile::tempdir().unwrap();
        let file = ChangedFile {
            status: ".M".into(),
            path: "file".into(),
            previous: None,
            untracked: false,
        };
        let diff = read_changes(temp.path(), ChangesWork::File(file), 0).diff;
        assert!(diff[0].starts_with("Cannot read diff:"), "{diff:?}");
    }
}
