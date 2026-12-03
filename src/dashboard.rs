use std::{
    collections::HashMap,
    env, io,
    path::{Path, PathBuf},
    process::Command,
    rc::Rc,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, List, ListItem, Paragraph},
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
    confirm_sync: bool,
    notice: Option<String>,
    /// The repository rows and preview drawn in the last frame.
    rows_area: Rect,
    preview_area: Rect,
    /// Keys go to the preview, which lists the selected repository's
    /// changed files with the selected file's diff below.
    preview_focus: bool,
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
    /// Changed files (status, path) of the repository the preview shows.
    changes: Vec<(String, String, bool)>,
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
        crate::theme::set(config.theme);
        let scan = git::Scan {
            recursive,
            max_depth: config.max_depth,
            jobs: config.jobs,
        };
        let mut dashboard = Self {
            root,
            scan,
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
            confirm_sync: false,
            notice: None,
            rows_area: Rect::default(),
            preview_area: Rect::default(),
            preview_focus: false,
            screen: ScreenMode::Normal,
            attention: false,
            changes_shown: false,
            changes_repo: None,
            window_prefix: false,
            changes: Vec::new(),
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
        let scan = git::scan(&self.root, self.scan);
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
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let result = git::scan(&root, scan);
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
        self.scanning.is_some() || self.revisit.is_some()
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
        self.searching && !self.confirm_sync && self.report.is_none() && !self.busy()
    }

    pub fn refresh_if_idle(&mut self) {
        if !self.busy() && self.report.is_none() && !self.confirm_sync {
            self.refresh_in_background();
        }
    }

    pub fn tick(&mut self) {
        self.tick_preview();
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

    fn start_batch(&mut self, sync: bool) {
        let (sender, receiver) = mpsc::channel();
        let root = self.root.clone();
        let scan = self.scan;
        self.notice = Some(
            if sync {
                "Syncing repositories…"
            } else {
                "Fetching repositories…"
            }
            .into(),
        );
        self.batch = Some(receiver);
        thread::spawn(move || {
            let _ = sender.send(git::batch(&root, scan, sync));
        });
    }

    /// Show the selected repository's preview: the last one read at once
    /// (or a placeholder), with a fresh read queued for when the selection
    /// rests, so moving through the list and returning from a repository
    /// never wait for Git.
    fn ensure_preview(&mut self) {
        let Some(repo) = self.selected() else {
            self.preview = None;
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
        self.preview_due.is_some() || self.preview_job.is_some()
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
                let row = row.to_lowercase();
                query.split_whitespace().all(|word| fuzzy_match(&row, word))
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
        if self.searching && !self.busy() && self.report.is_none() && !self.confirm_sync {
            crate::append_paste(&mut self.query, text);
            self.filter(None);
        }
    }

    /// Wheel turns move through the repositories or scroll the preview, a
    /// click selects a repository, and clicking the selected one returns
    /// Enter to open it.
    pub fn mouse(&mut self, event: MouseEvent) -> Option<KeyEvent> {
        if self.report.is_some() || self.confirm_sync || self.busy() {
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
        if self.selected().is_none() {
            return;
        }
        self.changes_shown = true;
        self.preview_focus = true;
        self.sync_changes();
    }

    /// Close the changes view and show the plain repository preview again.
    fn hide_changes(&mut self) {
        self.changes_shown = false;
        self.preview_focus = false;
    }

    /// Reload the changed files when the selected repository differs from
    /// the one they were read from.
    fn sync_changes(&mut self) {
        let path = self.selected().map(|repo| repo.path.clone());
        if path == self.changes_repo {
            return;
        }
        self.changes_repo.clone_from(&path);
        self.changes.clear();
        self.change_nav = Navigation::default();
        self.diff_offset = 0;
        let Some(path) = path else {
            self.change_diff_version += 1;
            self.change_diff = vec!["Select a repository".into()];
            return;
        };
        match git::status(&path, true) {
            Ok(status) => {
                self.changes = status
                    .changes
                    .iter()
                    .map(|change| {
                        (
                            format!("{}{}", change.index, change.working),
                            change.path.to_string_lossy().into_owned(),
                            change.untracked(),
                        )
                    })
                    .collect();
            }
            Err(error) => {
                self.change_diff_version += 1;
                self.change_diff = vec![format!("Cannot read changes: {error}")];
                return;
            }
        }
        // A root entry first, like the repository's file tree: it shows
        // every change at once.
        if !self.changes.is_empty() {
            self.changes.insert(0, ("▼".into(), "/".into(), false));
        }
        self.change_nav.select(0, self.changes.len());
        self.load_change_diff();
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
            Some('l') => self.focus_preview(),
            Some('h') => self.preview_focus = false,
            Some('w' | 'W' | 'p') if self.preview_focus => self.preview_focus = false,
            Some('w' | 'W' | 'p') => self.focus_preview(),
            Some('c' | 'q') => self.hide_changes(),
            _ => {}
        }
    }

    /// The selected file's staged and unstaged changes against HEAD (or the
    /// whole file when it is untracked).
    fn load_change_diff(&mut self) {
        self.diff_offset = 0;
        let (Some(repo), Some((_, file, untracked))) = (
            self.selected().map(|repo| repo.path.clone()),
            self.change_nav
                .state
                .selected()
                .and_then(|index| self.changes.get(index)),
        ) else {
            self.change_diff_version += 1;
            self.change_diff = vec!["No changes".into()];
            return;
        };
        if file == "/" {
            self.change_diff_version += 1;
            self.change_diff = whole_diff(&repo, &self.changes[1..]);
            return;
        }
        let mut command = git::command(&repo);
        if *untracked {
            command.args(["diff", "--no-color", "--no-index", "--", "/dev/null", file]);
        } else {
            command.args(["diff", "--no-color", "HEAD", "--", file]);
        }
        self.change_diff_version += 1;
        self.change_diff = match command.output() {
            Ok(output) => String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(str::to_owned)
                .collect(),
            Err(error) => vec![format!("Cannot read diff: {error}")],
        };
        if self.change_diff.is_empty() {
            self.change_diff_version += 1;
            self.change_diff = vec!["No textual changes".into()];
        }
    }

    /// Keys while the preview has focus; `None` lets the dashboard handle
    /// the key (Enter opens the repository, Ctrl shortcuts still work).
    fn handle_preview(&mut self, key: KeyEvent) -> Option<Action> {
        // A count typed before a scroll key multiplies it (`12J`).
        let scrolls = matches!(crate::typed_character(key), Some('J' | 'K'))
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
            (KeyCode::Left | KeyCode::Tab | KeyCode::BackTab, _) | (_, Some('h')) => {
                self.preview_focus = false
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
        if self.confirm_sync {
            if matches!(key.code, KeyCode::Esc) || crate::typed_character(key) == Some('n') {
                self.confirm_sync = false;
            } else if crate::typed_character(key) == Some('y') {
                self.confirm_sync = false;
                self.start_batch(true);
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
            self.confirm_sync = true;
            return Action::Stay;
        }
        if control(key, 'u') {
            self.start_batch(false);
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
                format!(" yaan / {}", git::label(&self.root.to_string_lossy())),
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
            (false, false) => "all",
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
        if self.confirm_sync {
            let mode = self.scan.recursive.map_or_else(
                || format!("shallow (fallback depth {})", self.scan.max_depth),
                |depth| format!("recursive depth {depth}"),
            );
            frame.render_widget(
                Paragraph::new(format!(
                    "Fetch, fast-forward clean branches, and push ahead-only branches under:\n{}\n\nScope: {mode}. Search and dirty filters do not limit this operation.\n\nPress y to sync or Esc to cancel.",
                    git::label(&self.root.to_string_lossy())
                )).block(Block::bordered().title("Confirm workspace sync")),
                contents,
            );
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
            let text: Vec<Line> = self.preview.as_ref().map_or_else(
                || vec![Line::raw("Select a repository")],
                |(_, text)| {
                    let lines: Vec<String> = text.lines().map(git::label).collect();
                    crate::log_colors::overview(lines.iter().map(String::as_str))
                },
            );
            let maximum = text
                .len()
                .saturating_sub(usize::from(preview.height.saturating_sub(2)));
            self.preview_offset = self
                .preview_offset
                .min(maximum.min(u16::MAX as usize) as u16);
            frame.render_widget(
                Paragraph::new(text)
                    .scroll((self.preview_offset, 0))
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
        } else if self.preview_focus {
            vec![
                "j/k file",
                "J/K scroll",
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
            ("^U fetch", 6),
            ("^R refresh", 7),
        ]
        .into_iter()
        .map(|(name, index)| {
            let icon = &self.config.shortcut_icons[index];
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
    }
}

impl Dashboard {
    /// The focused preview: the repository's changed files on top and the
    /// selected file's diff below.
    fn draw_changes(&mut self, frame: &mut Frame, area: Rect) {
        let focus = if self.preview_focus {
            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(Color::DarkGray)
        };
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
            .map(|(status, path, _)| {
                if path == "/" {
                    return ListItem::new(Line::styled("▼ /", Color::Cyan));
                }
                let color = if status.starts_with('?') || !status.ends_with('.') {
                    Color::Red
                } else {
                    Color::Green
                };
                ListItem::new(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(format!("{status} "), Color::Yellow),
                    Span::styled(git::label(path), color),
                ]))
            })
            .collect();
        let keys = if self.preview_focus {
            "j/k file · h list · Esc close · +/_ size · Enter open"
        } else {
            "l focus · Esc close"
        };
        let title = if items.is_empty() {
            format!("{name} · no changes · {keys}")
        } else {
            format!(
                "{name} · {} changed · {keys}",
                self.changes.len().saturating_sub(1)
            )
        };
        let list = List::new(items)
            .block(Block::bordered().border_style(focus).title(title))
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
        frame.render_widget(
            Paragraph::new(lines).block(Block::bordered().title("Diff · J/K PgUp/PgDn scroll")),
            diff,
        );
    }
}

/// Every change in the repository: tracked changes against HEAD, then each
/// untracked file (the first 50) as a new file.
fn whole_diff(repo: &Path, changes: &[(String, String, bool)]) -> Vec<String> {
    let diff = |args: &[&str]| {
        git::command(repo)
            .args(args)
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_else(|error| format!("Cannot read diff: {error}\n"))
    };
    let mut text = diff(&["diff", "--no-color", "HEAD"]);
    for (_, file, _) in changes
        .iter()
        .filter(|(_, _, untracked)| *untracked)
        .take(50)
    {
        text.push_str(&diff(&[
            "diff",
            "--no-color",
            "--no-index",
            "--",
            "/dev/null",
            file,
        ]));
    }
    let lines: Vec<String> = text.lines().map(str::to_owned).collect();
    if lines.is_empty() {
        vec!["No textual changes".into()]
    } else {
        lines
    }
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

fn fuzzy_match(text: &str, query: &str) -> bool {
    let mut text = text.chars();
    query
        .chars()
        .all(|ch| text.any(|candidate| candidate == ch))
}
