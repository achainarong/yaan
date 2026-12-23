#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
use std::{
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    io,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Layout, Rect},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{List, ListItem, Paragraph},
};

use crate::{Navigation, config::Config, control, git, typed_character};

#[derive(Clone, Copy, PartialEq, Eq, Hash, clap::ValueEnum)]
pub enum View {
    Branches,
    Commits,
    Tags,
    Stash,
    Worktrees,
    Remotes,
    Submodules,
    Reflog,
    Help,
    #[value(skip)]
    CommitFiles,
    #[value(skip)]
    SubCommits,
    #[value(skip)]
    RemoteBranches,
}

/// The windows reachable with Alt+number and ←/→, left to right (top to
/// bottom in the overview): status, files, then the three side windows.
pub const WINDOWS: [(char, &str); 5] = [
    ('1', "Status"),
    ('2', "Files"),
    ('3', "Branches"),
    ('4', "Commits"),
    ('5', "Stash"),
];

/// Indexes into `WINDOWS`.
pub const STATUS: usize = 0;
pub const FILES: usize = 1;
/// The first side window; side windows have overview slots from here on.
pub const FIRST_SIDE: usize = 2;

impl View {
    pub fn from_key(key: KeyEvent) -> Option<Self> {
        Some(match typed_character(key)? {
            'b' => Self::Branches,
            't' => Self::Tags,
            'z' => Self::Stash,
            'w' => Self::Worktrees,
            'r' => Self::Remotes,
            'S' => Self::Submodules,
            'L' => Self::Reflog,
            '?' => Self::Help,
            _ => return None,
        })
    }

    /// LazyGit's numbered windows: 1 status, 2 files, 3 branches, 4
    /// commits, 5 stash, as indexes into `WINDOWS`. Alt+1–5, since plain
    /// digits are Vim counts. On macOS, Option+digit types a character
    /// unless the terminal sends Option as Meta, so the characters of the
    /// US and German layouts count too (German Option+5 is `[`, which
    /// already switches tabs).
    pub fn window_from_key(key: KeyEvent) -> Option<usize> {
        let KeyCode::Char(ch) = key.code else {
            return None;
        };
        let digit = if key.modifiers.contains(crossterm::event::KeyModifiers::ALT) {
            ch
        } else {
            match ch {
                '¡' => '1',
                '™' | '“' => '2',
                '£' | '¶' => '3',
                '¢' => '4',
                '∞' => '5',
                _ => return None,
            }
        };
        WINDOWS.iter().position(|(key, _)| *key == digit)
    }

    /// The numbered window a view belongs to, in `WINDOWS` order; `None`
    /// is the changed files.
    pub fn window(view: Option<Self>) -> Option<usize> {
        match view {
            None | Some(Self::Worktrees | Self::Submodules) => Some(FILES),
            Some(Self::Branches | Self::Remotes | Self::RemoteBranches | Self::Tags) => {
                Some(FIRST_SIDE)
            }
            Some(Self::Commits | Self::Reflog | Self::CommitFiles | Self::SubCommits) => {
                Some(FIRST_SIDE + 1)
            }
            Some(Self::Stash) => Some(FIRST_SIDE + 2),
            Some(Self::Help) => None,
        }
    }

    /// A stable name for saving the view in the state file.
    pub fn name(self) -> &'static str {
        match self {
            Self::Branches => "branches",
            Self::Commits => "commits",
            Self::Tags => "tags",
            Self::Stash => "stash",
            Self::Worktrees => "worktrees",
            Self::Remotes => "remotes",
            Self::Submodules => "submodules",
            Self::Reflog => "reflog",
            Self::Help => "help",
            Self::CommitFiles => "commit-files",
            Self::SubCommits => "sub-commits",
            Self::RemoteBranches => "remote-branches",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [
            Self::Branches,
            Self::Commits,
            Self::Tags,
            Self::Stash,
            Self::Worktrees,
            Self::Remotes,
            Self::Submodules,
            Self::Reflog,
            Self::Help,
            Self::CommitFiles,
            Self::SubCommits,
            Self::RemoteBranches,
        ]
        .into_iter()
        .find(|view| view.name() == name)
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Branches => "Branches",
            Self::Commits => "Commit graph",
            Self::Tags => "Tags",
            Self::Stash => "Stashes",
            Self::Worktrees => "Worktrees",
            Self::Remotes => "Remotes",
            Self::Submodules => "Submodules",
            Self::Reflog => "Reflog",
            Self::Help => "Repository keys",
            Self::CommitFiles => "Commit files",
            Self::SubCommits => "Branch commits",
            Self::RemoteBranches => "Remote branches",
        }
    }

    fn comparable(self) -> bool {
        matches!(
            self,
            Self::Branches
                | Self::RemoteBranches
                | Self::Commits
                | Self::SubCommits
                | Self::Tags
                | Self::Reflog
        )
    }

    fn commit_list(self) -> bool {
        matches!(self, Self::Commits | Self::SubCommits | Self::Reflog)
    }
}

#[derive(Clone)]
pub struct Item {
    pub id: String,
    pub name: String,
    pub head: bool,
    pub revision: Option<String>,
    label: String,
    followed_paths: Vec<OsString>,
    /// The row drawn with colors, when it has more than plain text (a
    /// branch's upstream); `label` stays its text for filtering.
    spans: Vec<ratatui::text::Span<'static>>,
    /// A pending step of a stopped rebase, listed above the commits: its
    /// position among the todo's instructions.
    pub step: Option<usize>,
}

impl Item {
    pub fn change_status(&self) -> &str {
        self.label.split_whitespace().next().unwrap_or_default()
    }

    pub fn file(path: &Path) -> Option<Self> {
        let path = path.to_str()?.to_owned();
        Some(Self {
            id: path.clone(),
            name: path,
            head: false,
            revision: None,
            label: String::new(),
            followed_paths: Vec::new(),
            step: None,
            spans: Vec::new(),
        })
    }
}

struct FileComparison {
    revision: String,
    base: Option<String>,
    untracked: Option<String>,
}

#[derive(Clone)]
pub enum HistoryFilter {
    Path(PathBuf),
    Author {
        pattern: String,
        literal: bool,
    },
    /// Commits whose message matches a Git pattern, ignoring case.
    Message(String),
    /// Commits made in a date range; either end may be open. Git reads the
    /// dates (`--since`, `--until`), so `2 weeks ago` works too.
    Date {
        since: Option<String>,
        until: Option<String>,
    },
}

impl HistoryFilter {
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Path(path) => Some(path),
            _ => None,
        }
    }

    /// Read `since..until`, `since..`, `..until`, or a lone `since`.
    pub fn date(input: &str) -> Option<Self> {
        let (since, until) = input.split_once("..").unwrap_or((input, ""));
        let end = |text: &str| Some(text.trim().to_owned()).filter(|text| !text.is_empty());
        let (since, until) = (end(since), end(until));
        (since.is_some() || until.is_some()).then_some(Self::Date { since, until })
    }

    /// The `git log` options that select the matching commits.
    pub fn log_args(&self) -> Vec<String> {
        match self {
            Self::Path(_) => Vec::new(),
            Self::Author { pattern, literal } => {
                let mut args = Vec::new();
                if *literal {
                    args.push("--fixed-strings".to_owned());
                }
                args.push(format!("--author={pattern}"));
                args
            }
            Self::Message(pattern) => {
                vec!["--regexp-ignore-case".into(), format!("--grep={pattern}")]
            }
            Self::Date { since, until } => since
                .iter()
                .map(|since| format!("--since={since}"))
                .chain(until.iter().map(|until| format!("--until={until}")))
                .collect(),
        }
    }

    /// The window title's note, e.g. `author: Ana`.
    pub fn title(&self) -> String {
        match self {
            Self::Path(path) => format!("history: {}", git::label(&path.to_string_lossy())),
            Self::Author { pattern, .. } => format!("author: {}", git::label(pattern)),
            Self::Message(pattern) => format!("message: {}", git::label(pattern)),
            Self::Date { since, until } => match (since, until) {
                (Some(since), Some(until)) => {
                    format!("dates: {} .. {}", git::label(since), git::label(until))
                }
                (Some(since), None) => format!("since: {}", git::label(since)),
                (None, Some(until)) => format!("until: {}", git::label(until)),
                (None, None) => String::new(),
            },
        }
    }
}

/// A right-pane search: query, still typing, and the current match.
type PreviewSearch = (String, bool, Option<(usize, usize)>);

pub struct Panel {
    pub view: View,
    config: Rc<Config>,
    diff_options: git::DiffOptions,
    items: Vec<Item>,
    visible: Vec<usize>,
    nav: Navigation,
    /// A `/` filter narrowing the list (branches, tags, stash, ...).
    search: Option<String>,
    /// The filter is still being typed; Enter keeps it and returns to the
    /// list, where keys are commands again.
    search_typing: bool,
    /// A `/` search in a commit list, as in LazyGit: the list stays whole,
    /// matches (hash, subject, refs) are highlighted, and `n`/`N` move
    /// between them. The query and whether it is still being typed.
    find: Option<(String, bool)>,
    preview: String,
    offset: u16,
    mark: Option<String>,
    commit: Option<FileComparison>,
    scope: Option<String>,
    divergence: Option<(String, String)>,
    history_filter: Option<HistoryFilter>,
    limit: usize,
    range_start: Option<String>,
    /// Keys go to the right pane (LazyGit's focused main view): scroll and
    /// `/` search with `n`/`N`.
    preview_focus: bool,
    /// The query, whether it is still being typed, and the current match.
    preview_search: Option<PreviewSearch>,
    preview_page: usize,
    /// A Vim count typed in the focused right pane (`12j`, `5J`, `40G`).
    preview_count: Option<usize>,
    /// When a deferred preview should load, and previews already shown.
    preview_due: Option<Instant>,
    preview_cache: HashMap<String, String>,
    /// Items arrived from a background load; the preview is computed when
    /// the panel is next shown (`ensure_preview`).
    preview_stale: bool,
    /// The preview's inner width at the last draw, for searches over the
    /// same (wrapped) rows.
    preview_width: u16,
    /// Bumped whenever `preview` changes, for `preview_render`.
    preview_version: u64,
    preview_render: git::RenderedDiff,
    /// Remotes whose branches show under them in the Remotes list (Space).
    expanded: Vec<String>,
    /// Remote-tracking branches `Ctrl+F` found gone on the remote, without
    /// pruning them, as `origin/name`; marked in the list instead.
    stale: Vec<String>,
}

/// Everything a background thread needs to read a panel's items.
pub struct LoadRequest {
    pub path: PathBuf,
    pub view: View,
    pub filter: Option<HistoryFilter>,
    pub limit: usize,
    pub config: Config,
    pub scope: Option<String>,
    pub expanded: Vec<String>,
    pub stale: Vec<String>,
}

impl LoadRequest {
    pub fn run(&self) -> io::Result<Vec<Item>> {
        let items = load(
            &self.path,
            self.view,
            self.filter.as_ref(),
            self.limit,
            &self.config,
            self.scope.as_deref(),
            &self.stale,
        )?;
        remote_tree(
            &self.path,
            self.view,
            items,
            &self.expanded,
            &self.config,
            &self.stale,
        )
    }
}

/// In the Remotes list, mark each remote ▸ or ▾ and put the branches of
/// the expanded ones under it, indented. Other lists pass through.
fn remote_tree(
    path: &Path,
    view: View,
    items: Vec<Item>,
    expanded: &[String],
    config: &Config,
    stale: &[String],
) -> io::Result<Vec<Item>> {
    if view != View::Remotes {
        return Ok(items);
    }
    let mut tree = Vec::with_capacity(items.len());
    for mut remote in items {
        let open = expanded.contains(&remote.id);
        remote.label = format!("{} {}", if open { "▾" } else { "▸" }, remote.label);
        let id = remote.id.clone();
        tree.push(remote);
        if !open {
            continue;
        }
        let branches = load(
            path,
            View::RemoteBranches,
            None,
            0,
            config,
            Some(&id),
            stale,
        )?;
        for mut branch in branches {
            branch.label = format!("  {}", branch.label);
            if !branch.spans.is_empty() {
                branch.spans.insert(0, ratatui::text::Span::raw("  "));
            }
            tree.push(branch);
        }
    }
    Ok(tree)
}

pub enum Action {
    Stay,
    Close,
    Menu,
    Activate,
}

impl Panel {
    pub fn new(
        path: &Path,
        view: View,
        history_filter: Option<&HistoryFilter>,
        config: Rc<Config>,
        diff_options: git::DiffOptions,
    ) -> Self {
        let mut panel = Self::pending(view, config, diff_options);
        panel.refresh(path, history_filter);
        panel
    }

    /// A panel without items yet: they come from a background `LoadRequest`
    /// through `apply_items`.
    pub fn pending(view: View, config: Rc<Config>, diff_options: git::DiffOptions) -> Self {
        Self {
            view,
            diff_options,
            config,
            items: Vec::new(),
            visible: Vec::new(),
            nav: Navigation::default(),
            search: None,
            search_typing: false,
            find: None,
            preview: String::new(),
            offset: 0,
            mark: None,
            commit: None,
            scope: None,
            divergence: None,
            history_filter: None,
            limit: 250,
            range_start: None,
            preview_focus: false,
            preview_search: None,
            preview_page: 1,
            preview_count: None,
            preview_due: None,
            preview_cache: HashMap::new(),
            preview_stale: false,
            preview_width: 1,
            preview_version: 0,
            preview_render: git::RenderedDiff::default(),
            expanded: Vec::new(),
            stale: Vec::new(),
        }
    }

    pub fn files(&self, path: &Path, filter: Option<&Path>) -> Option<Self> {
        let selected = self.selected()?;
        let revision = crate::rebase::commit_id(path, &selected.id).ok()?;
        let mut panel = Self::new(
            path,
            View::CommitFiles,
            None,
            Rc::clone(&self.config),
            self.diff_options,
        );
        let untracked = if self.view == View::Stash {
            stash_untracked_parent(path, &revision)
        } else {
            None
        };
        panel.commit = Some(FileComparison {
            revision,
            base: self.mark.clone(),
            untracked,
        });
        panel.refresh(path, None);
        let primary_path = selected.followed_paths.last().map(Path::new).or(filter);
        let previous_path = selected.followed_paths.first().map(Path::new);
        if let Some(index) = [primary_path, previous_path]
            .into_iter()
            .flatten()
            .find_map(|file| {
                panel
                    .visible
                    .iter()
                    .position(|&index| Path::new(&panel.items[index].id).starts_with(file))
            })
        {
            panel.nav.select(index, panel.visible.len());
            panel.load_preview(path);
        }
        Some(panel)
    }

    pub fn scoped(&self, path: &Path, view: View, filter: Option<&HistoryFilter>) -> Option<Self> {
        let scope = self.selected()?.id.clone();
        let mut panel = Self::new(path, view, None, Rc::clone(&self.config), self.diff_options);
        panel.scope = Some(scope);
        panel.refresh(path, filter);
        Some(panel)
    }

    pub fn divergence(&self, path: &Path, branch: String, other: String) -> io::Result<Self> {
        let mut panel = Self::new(
            path,
            View::SubCommits,
            None,
            Rc::clone(&self.config),
            self.diff_options,
        );
        panel.items = divergent_commits(path, &branch, &other, panel.limit)?;
        panel.divergence = Some((branch, other));
        panel.filter(None);
        panel.load_preview(path);
        Ok(panel)
    }

    pub fn selected(&self) -> Option<&Item> {
        self.visible
            .get(self.nav.state.selected()?)
            .map(|&index| &self.items[index])
    }

    /// What the selection is: a branch row under an expanded remote acts
    /// as a remote branch, every other row as the list's own kind.
    pub fn item_view(&self) -> View {
        match self.selected() {
            Some(item) if self.view == View::Remotes && item.id.starts_with("refs/remotes/") => {
                View::RemoteBranches
            }
            _ => self.view,
        }
    }

    /// Space on a remote in the Remotes list: show or hide its branches
    /// under it. False when the selection is not a remote.
    pub fn toggle_remote(&mut self, path: &Path) -> bool {
        let Some(item) = self.selected() else {
            return false;
        };
        if self.view != View::Remotes || item.id.starts_with("refs/") {
            return false;
        }
        let id = item.id.clone();
        match self.expanded.iter().position(|remote| *remote == id) {
            Some(index) => {
                self.expanded.remove(index);
            }
            None => self.expanded.push(id),
        }
        let filter = self.history_filter.clone();
        self.refresh(path, filter.as_ref());
        true
    }

    /// Set the scope without reading the items, for a background load.
    pub fn set_pending_scope(&mut self, scope: Option<String>) {
        self.scope = scope;
    }

    /// Remote-tracking branches gone on the remote (`Ctrl+F` checked
    /// without pruning them); picked up on the next `refresh`.
    pub fn set_stale(&mut self, stale: Vec<String>) {
        self.stale = stale;
    }

    /// What reading this panel's items takes, or `None` for lists that are
    /// not plain views (a commit's files, divergent commits).
    pub fn load_request(
        &mut self,
        path: &Path,
        history_filter: Option<&HistoryFilter>,
    ) -> Option<LoadRequest> {
        if self.commit.is_some() || self.divergence.is_some() {
            return None;
        }
        self.history_filter = history_filter.cloned();
        Some(LoadRequest {
            path: path.to_owned(),
            view: self.view,
            filter: self.history_filter.clone(),
            limit: self.limit,
            config: (*self.config).clone(),
            scope: self.scope.clone(),
            expanded: self.expanded.clone(),
            stale: self.stale.clone(),
        })
    }

    /// Show items read in the background. The preview waits until the
    /// panel is shown.
    pub fn apply_items(&mut self, items: io::Result<Vec<Item>>) {
        self.preview_cache.clear();
        if self.apply(items) {
            self.offset = 0;
            self.preview_due = None;
            self.preview_stale = true;
        }
    }

    /// Compute a preview left stale by `apply_items`.
    pub fn ensure_preview(&mut self, path: &Path) {
        if self.preview_stale {
            self.load_preview(path);
        }
    }

    pub fn scope(&self) -> Option<&str> {
        self.scope.as_deref()
    }

    /// Select the list row at `row` lines below the list's first visible
    /// line. Returns whether that row was already selected.
    pub fn click_row(&mut self, path: &Path, row: usize) -> bool {
        let index = self.nav.state.offset() + row;
        if index >= self.visible.len() {
            return false;
        }
        if self.nav.state.selected() == Some(index) {
            return true;
        }
        self.nav.select(index, self.visible.len());
        self.load_preview(path);
        false
    }

    /// Move the selection by `rows` after the list changed under it, such
    /// as commits moved down or up.
    pub fn shift_selection(&mut self, rows: isize) {
        let current = self.nav.state.selected().unwrap_or_default();
        self.nav
            .select(current.saturating_add_signed(rows), self.visible.len());
    }

    /// Forget a `v` range selection, as LazyGit does once an action runs.
    pub fn clear_range(&mut self, path: &Path) {
        if self.range_start.take().is_some() {
            self.load_preview(path);
        }
    }

    /// Move the selection by `rows` (mouse wheel), loading the preview once
    /// the wheel stops.
    pub fn scroll_list(&mut self, rows: i32) {
        let current = self.nav.state.selected().unwrap_or_default();
        let next = current.saturating_add_signed(rows as isize);
        self.nav.select(next, self.visible.len());
        if self.nav.state.selected() != Some(current) {
            self.defer_preview();
        }
    }

    /// Rows `J`/`K` scroll (`gui.scrollHeight`).
    fn step(&self) -> i32 {
        i32::try_from(self.config.scroll_height).unwrap_or(3)
    }

    /// `]`/`[` in the preview: scroll to the next file's `diff --git`
    /// header, or back to the start of this file or the one before.
    /// False when there is no file further that way.
    pub fn jump_file(&mut self, forward: bool) -> bool {
        let rows = self
            .preview_render
            .rows(self.preview_version, self.preview_width, || {
                self.preview.lines()
            });
        let current = usize::from(self.offset);
        match git::file_header_row(rows, current, self.preview_page, forward) {
            Some(row) => {
                self.offset = u16::try_from(row).unwrap_or(u16::MAX);
                true
            }
            None => false,
        }
    }

    pub fn scroll_preview(&mut self, lines: i32) {
        self.offset = self
            .offset
            .saturating_add_signed(lines.clamp(-1000, 1000) as i16);
    }

    /// The first preview row on screen.
    pub fn preview_top(&self) -> usize {
        usize::from(self.offset)
    }

    /// The preview's rows `from..=to` as text for the clipboard.
    pub fn preview_copy(&self, from: usize, to: usize) -> String {
        self.preview_render.copy_text(from, to)
    }

    /// Visible rows whose hash, subject, or refs contain the search query.
    fn find_matches(&self) -> Vec<usize> {
        let Some((query, _)) = &self.find else {
            return Vec::new();
        };
        let query = query.to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        self.visible
            .iter()
            .enumerate()
            .filter(|(_, index)| {
                let item = &self.items[**index];
                item.label.to_lowercase().contains(&query)
                    || item.id.to_lowercase().contains(&query)
            })
            .map(|(row, _)| row)
            .collect()
    }

    /// Select the next (or previous) match, wrapping around; `here`
    /// accepts the selected row itself (while typing).
    fn find_next(&mut self, forward: bool, here: bool) {
        let matches = self.find_matches();
        let selected = self.nav.state.selected().unwrap_or_default();
        let target = if forward {
            matches
                .iter()
                .find(|&&row| row > selected || (here && row == selected))
                .or(matches.first())
        } else {
            matches
                .iter()
                .rev()
                .find(|&&row| row < selected)
                .or(matches.last())
        };
        if let Some(&row) = target {
            self.nav.select(row, self.visible.len());
            self.defer_preview();
        }
    }

    /// Whether a commit-list search is active, so `n`/`N` move between
    /// its matches.
    pub fn finding(&self) -> bool {
        self.find.is_some()
    }

    pub fn editing(&self) -> bool {
        self.typing() || self.preview_focus
    }

    /// A search runs in the focused right pane, so Esc clears it first.
    pub fn searching_preview(&self) -> bool {
        self.preview_search.is_some()
    }

    pub fn preview_focused(&self) -> bool {
        self.preview_focus
    }

    /// Text input owns the keyboard: the list filter or a preview search
    /// still being typed.
    pub fn typing(&self) -> bool {
        (self.search.is_some() && self.search_typing)
            || self.find.as_ref().is_some_and(|(_, typing)| *typing)
            || self
                .preview_search
                .as_ref()
                .is_some_and(|(_, typing, _)| *typing)
    }

    pub fn set_preview_focus(&mut self, focus: bool) {
        self.preview_focus = focus;
    }

    /// Keys while the right pane has focus. Esc clears a search, then
    /// returns to the list; Tab returns at once.
    fn handle_preview(&mut self, key: KeyEvent) -> Action {
        if let Some((query, typing @ true, _)) = &mut self.preview_search {
            match key.code {
                KeyCode::Esc => self.preview_search = None,
                KeyCode::Enter if query.is_empty() => self.preview_search = None,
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
            return Action::Stay;
        }
        let typed = typed_character(key);
        if let Some(digit) = typed.and_then(|ch| ch.to_digit(10))
            && (digit > 0 || self.preview_count.is_some())
        {
            let count = self.preview_count.unwrap_or(0);
            self.preview_count = Some(count.saturating_mul(10).saturating_add(digit as usize));
            return Action::Stay;
        }
        let counted = self.preview_count.take();
        let count = i32::try_from(counted.unwrap_or(1)).unwrap_or(i32::MAX);
        let page = i32::try_from(self.preview_page).unwrap_or(i32::MAX);
        match (key.code, typed) {
            (KeyCode::Tab, _) => self.preview_focus = false,
            (KeyCode::Esc, _) if self.preview_search.is_some() => self.preview_search = None,
            (KeyCode::Esc, _) | (_, Some('q')) => self.preview_focus = false,
            (_, Some('/')) => self.preview_search = Some((String::new(), true, None)),
            (_, Some(ch @ ('n' | 'N'))) if self.preview_search.is_some() => {
                for _ in 0..count.min(1000) {
                    self.jump_to_match(ch == 'n', false);
                }
            }
            // The next or previous file of the diff; past the last (or
            // first) one, the next (or previous) item, as `]`/`[` step
            // through files in the files window.
            (_, Some(ch @ (']' | '['))) => {
                let forward = ch == ']';
                for _ in 0..count.min(1000) {
                    if !self.jump_file(forward) {
                        self.scroll_list(if forward { 1 } else { -1 });
                        break;
                    }
                }
            }
            (KeyCode::Down, _) | (_, Some('j')) => self.scroll_preview(count),
            (KeyCode::Up, _) | (_, Some('k')) => self.scroll_preview(-count),
            (_, Some('J')) => self.scroll_preview(count.saturating_mul(self.step())),
            (_, Some('K')) => self.scroll_preview(-count.saturating_mul(self.step())),
            (KeyCode::PageDown, _) => self.scroll_preview(page.saturating_mul(count)),
            (KeyCode::PageUp, _) => self.scroll_preview(-page.saturating_mul(count)),
            _ if control(key, 'd') => self.scroll_preview((page / 2).saturating_mul(count)),
            _ if control(key, 'u') => self.scroll_preview(-(page / 2).saturating_mul(count)),
            // Vim: `gg` is the top and `12G` is line 12.
            (_, Some('g')) => self.offset = 0,
            (_, Some('G')) => {
                self.offset = counted.map_or(u16::MAX, |line| {
                    u16::try_from(line.saturating_sub(1)).unwrap_or(u16::MAX)
                });
            }
            _ => {}
        }
        Action::Stay
    }

    /// Scroll to the next (or previous) preview match, wrapping around,
    /// with it a third of the way down the pane.
    fn jump_to_match(&mut self, forward: bool, start: bool) {
        let Some((query, _, _)) = &self.preview_search else {
            return;
        };
        let query = query.to_lowercase();
        let rows = self
            .preview_render
            .rows(self.preview_version, self.preview_width, || {
                self.preview.lines()
            });
        let matches = git::matching_rows(rows, &query);
        let Some((_, _, current)) = &mut self.preview_search else {
            return;
        };
        if matches.is_empty() {
            *current = Some((0, 0));
            return;
        }
        let lead = self.preview_page / 3;
        let row = usize::from(self.offset) + lead;
        let next = if forward {
            matches
                .iter()
                .position(|&match_row| {
                    if start {
                        match_row >= row
                    } else {
                        match_row > row
                    }
                })
                .unwrap_or(0)
        } else {
            matches
                .iter()
                .rposition(|&match_row| match_row < row)
                .unwrap_or(matches.len() - 1)
        };
        *current = Some((next + 1, matches.len()));
        self.offset = u16::try_from(matches[next].saturating_sub(lead)).unwrap_or(u16::MAX);
    }

    pub fn set_diff_options(&mut self, path: &Path, options: git::DiffOptions) {
        self.diff_options = options;
        self.preview_cache.clear();
        self.load_preview(path);
    }

    pub fn set_config(&mut self, config: Rc<Config>, diff_options: git::DiffOptions) {
        self.config = config;
        self.diff_options = diff_options;
    }

    fn selection_range(&self) -> Option<std::ops::RangeInclusive<usize>> {
        let current = self.nav.state.selected()?;
        let start = self
            .range_start
            .as_ref()
            .and_then(|id| {
                self.visible
                    .iter()
                    .position(|&index| &self.items[index].id == id)
            })
            .unwrap_or(current);
        Some(start.min(current)..=start.max(current))
    }

    pub fn commit_range(&self) -> Option<(&str, &str)> {
        let (oldest, newest) = self.range_items()?;
        Some((&oldest.id, &newest.id))
    }

    pub fn selected_commits(&self) -> Vec<String> {
        if !self.view.commit_list() {
            return Vec::new();
        }
        self.selection_range()
            .into_iter()
            .flatten()
            .map(|row| self.items[self.visible[row]].id.clone())
            .collect()
    }

    fn range_items(&self) -> Option<(&Item, &Item)> {
        if !self.view.commit_list() {
            return None;
        }
        let range = self.selection_range()?;
        Some((
            &self.items[self.visible[*range.end()]],
            &self.items[self.visible[*range.start()]],
        ))
    }

    fn range_preview(&self, path: &Path, oldest: &Item, newest: &Item) -> io::Result<String> {
        let (from, to) = (oldest.id.as_str(), newest.id.as_str());
        let parent =
            git::text(path, ["rev-parse", "--verify", &format!("{from}^1")]).or_else(|_| {
                let output = git::command(path)
                    .args(["hash-object", "-t", "tree", "--stdin"])
                    .stdin(std::process::Stdio::null())
                    .output()?;
                Ok::<_, io::Error>(
                    String::from_utf8_lossy(&git::checked(output)?)
                        .trim()
                        .to_owned(),
                )
            })?;
        let paths = [oldest.followed_paths.first(), newest.followed_paths.last()];
        let filters = paths.into_iter().flatten().map(OsString::as_os_str);
        let fallback = self.history_path().filter(|_| paths == [None, None]);
        let diff = self.diff_options.text(
            path,
            &["diff"],
            [
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--find-renames",
                "--stat",
                "--patch",
                &parent,
                to,
                "--",
            ]
            .into_iter()
            .map(OsStr::new)
            .chain(filters)
            .chain(fallback),
        )?;
        let from = from.get(..12).unwrap_or(from);
        let to = to.get(..12).unwrap_or(to);
        Ok(format!("Showing diff for range {from} → {to}\n\n{diff}"))
    }

    fn history_path(&self) -> Option<&OsStr> {
        self.history_filter
            .as_ref()
            .and_then(HistoryFilter::path)
            .map(Path::as_os_str)
    }

    pub fn refresh(&mut self, path: &Path, history_filter: Option<&HistoryFilter>) {
        // Refs may have moved; previews keyed by a branch name go stale.
        self.preview_cache.clear();
        self.history_filter = history_filter
            .cloned()
            .filter(|_| self.divergence.is_none());
        let items = match &self.commit {
            Some(commit) => (|| {
                let mut files = commit_files(path, &commit.revision, commit.base.as_deref())?;
                if let Some(untracked) = &commit.untracked {
                    files.extend(commit_files(path, untracked, None)?);
                    files.sort_by(|left, right| left.name.cmp(&right.name));
                }
                Ok(files)
            })(),
            None => match &self.divergence {
                Some((branch, other)) => divergent_commits(path, branch, other, self.limit),
                None => load(
                    path,
                    self.view,
                    history_filter,
                    self.limit,
                    &self.config,
                    self.scope.as_deref(),
                    &self.stale,
                )
                .and_then(|items| {
                    remote_tree(
                        path,
                        self.view,
                        items,
                        &self.expanded,
                        &self.config,
                        &self.stale,
                    )
                }),
            },
        };
        if self.apply(items) {
            self.load_preview(path);
        }
    }

    /// Put freshly read items in place, keeping the selection; false when
    /// reading failed (the preview then shows the error).
    fn apply(&mut self, items: io::Result<Vec<Item>>) -> bool {
        // A selection on the first row follows new items (such as a fresh
        // commit) instead of the item that was there.
        let previous = self
            .selected()
            .filter(|_| self.nav.state.selected() != Some(0))
            .map(|item| item.name.clone());
        match items {
            Ok(items) => {
                let row = self.nav.state.selected();
                self.items = items;
                self.filter(previous.as_deref());
                // Rewritten history has new commit ids: stay on the same row.
                if let (Some(name), Some(row)) = (&previous, row)
                    && self.selected().is_none_or(|item| &item.name != name)
                {
                    self.nav.select(row, self.visible.len());
                }
                true
            }
            Err(error) => {
                self.items.clear();
                self.filter(None);
                self.preview_stale = false;
                self.preview = format!("Cannot read {}: {error}", self.view.title().to_lowercase());
                self.preview_version += 1;
                false
            }
        }
    }

    fn filter(&mut self, select: Option<&str>) {
        let filter = self.search.as_deref().unwrap_or_default();
        self.visible = self.config.filter_mode.filter(
            self.items
                .iter()
                .enumerate()
                .map(|(index, item)| (index, item.label.as_str())),
            filter,
        );
        let next = select
            .and_then(|name| {
                self.visible
                    .iter()
                    .position(|&index| self.items[index].name == name)
            })
            .unwrap_or_default();
        self.nav.state.select(None);
        self.nav.select(next, self.visible.len());
    }

    /// Load the selection's preview now, from the cache when this
    /// selection was shown before.
    fn load_preview(&mut self, path: &Path) {
        self.preview_stale = false;
        self.offset = 0;
        self.preview_due = None;
        let key = self
            .selected()
            .map(|item| format!("{}\0{:?}\0{:?}", item.id, self.mark, self.range_start));
        if let Some(text) = key.as_ref().and_then(|key| self.preview_cache.get(key)) {
            self.preview = text.clone();
            self.preview_version += 1;
            return;
        }
        self.preview = self.compute_preview(path);
        self.preview_version += 1;
        if let Some(key) = key {
            if self.preview_cache.len() >= 256 {
                self.preview_cache.clear();
            }
            self.preview_cache.insert(key, self.preview.clone());
        }
    }

    /// Show the new selection's preview once keys pause, so holding `j` or
    /// typing a count moves the list without waiting for `git show`.
    fn defer_preview(&mut self) {
        self.offset = 0;
        self.preview_due = Some(Instant::now() + Duration::from_millis(80));
    }

    /// Whether a deferred preview still has to load.
    pub fn preview_pending(&self) -> bool {
        self.preview_due.is_some()
    }

    /// Load a deferred preview whose delay has passed.
    pub fn tick(&mut self, path: &Path) {
        if self.preview_due.is_some_and(|due| Instant::now() >= due) {
            self.load_preview(path);
        }
    }

    fn compute_preview(&self, path: &Path) -> String {
        // The changed-files summary fits the pane (the last drawn width;
        // 60 before the first frame).
        let stat = format!("--stat={}", self.preview_width.max(60));
        let Some(item) = self.selected() else {
            return if self.divergence.is_some() && self.items.is_empty() {
                "No divergent commits".into()
            } else {
                String::new()
            };
        };
        let id = item.id.as_str();
        let history_path = self.history_path();
        let followed = item.followed_paths.iter().map(OsString::as_os_str);
        let filtered_paths = followed.chain(
            history_path.filter(|_| self.view.commit_list() && item.followed_paths.is_empty()),
        );
        let details = if let Some(mark) = &self.mark {
            let marked_path = self
                .items
                .iter()
                .find(|candidate| candidate.id == *mark)
                .and_then(|candidate| candidate.followed_paths.last())
                .map(OsString::as_os_str);
            self.diff_options.text(
                path,
                &["diff"],
                [
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    "--find-renames",
                    mark,
                    id,
                    "--",
                ]
                .into_iter()
                .map(OsStr::new)
                .chain(filtered_paths)
                .chain(marked_path),
            )
        } else if let Some((oldest, newest)) = self
            .range_items()
            .filter(|(oldest, newest)| oldest.id != newest.id)
        {
            self.range_preview(path, oldest, newest)
        } else {
            match self.item_view() {
                View::Branches | View::RemoteBranches => git::text(
                    path,
                    [
                        "log",
                        "-24",
                        "--graph",
                        "--no-color",
                        "--no-show-signature",
                        "--format=%h %d %s",
                        id,
                        "--",
                    ],
                ),
                View::Commits | View::SubCommits | View::Tags | View::Reflog => {
                    self.diff_options.text(
                        path,
                        &["show"],
                        [
                            "--no-ext-diff",
                            "--no-textconv",
                            "--no-color",
                            "--no-show-signature",
                            "--find-renames",
                            "--format=fuller",
                            // What changed, above the diff.
                            &stat,
                            "--compact-summary",
                            "--patch",
                            id,
                            "--",
                        ]
                        .into_iter()
                        .map(OsStr::new)
                        .chain(filtered_paths),
                    )
                }
                View::Stash => self.diff_options.text(
                    path,
                    &["stash", "show"],
                    [
                        "--include-untracked",
                        &stat,
                        "--compact-summary",
                        "--patch",
                        "--no-color",
                        "--no-ext-diff",
                        "--no-textconv",
                        id,
                    ],
                ),
                View::Worktrees => git::preview(Path::new(id)),
                View::Remotes => git::text(
                    path,
                    [
                        "for-each-ref",
                        "--format=%(refname:short) %(subject)",
                        &format!("refs/remotes/{id}/"),
                    ],
                ),
                View::Help => Ok(String::new()),
                View::Submodules => {
                    git::literal_text(path, ["submodule", "summary", "--files", "--", id])
                }
                View::CommitFiles => {
                    if let (Some(commit), Some(revision)) = (&self.commit, &item.revision) {
                        match commit
                            .base
                            .as_ref()
                            .filter(|_| *revision == commit.revision)
                        {
                            Some(base) => self.diff_options.text(
                                path,
                                &["diff"],
                                [
                                    "--no-ext-diff",
                                    "--no-textconv",
                                    "--no-color",
                                    base,
                                    revision,
                                    "--",
                                    id,
                                ],
                            ),
                            None => self.diff_options.text(
                                path,
                                &["show"],
                                [
                                    "--format=",
                                    "--diff-merges=first-parent",
                                    "--no-ext-diff",
                                    "--no-textconv",
                                    "--no-color",
                                    "--no-show-signature",
                                    revision,
                                    "--",
                                    id,
                                ],
                            ),
                        }
                    } else {
                        Ok(String::new())
                    }
                }
            }
        };
        match details {
            Ok(text) if !text.is_empty() => text,
            Ok(_) => "No details for this selection".into(),
            Err(error) => error.to_string(),
        }
    }

    pub fn paste(&mut self, path: &Path, text: &str) {
        if let Some((query, true)) = &mut self.find {
            crate::append_paste(query, text);
            self.find_next(true, true);
        } else if let (Some(search), true) = (&mut self.search, self.search_typing) {
            crate::append_paste(search, text);
            self.filter(None);
            self.load_preview(path);
        }
    }

    pub fn handle(
        &mut self,
        key: KeyEvent,
        path: &Path,
        history_filter: Option<&HistoryFilter>,
    ) -> Action {
        if self.preview_focus {
            return self.handle_preview(key);
        }
        if let Some((query, true)) = &mut self.find {
            match key.code {
                KeyCode::Esc => self.find = None,
                KeyCode::Enter if query.is_empty() => self.find = None,
                KeyCode::Enter => {
                    if let Some((_, typing)) = &mut self.find {
                        *typing = false;
                    }
                }
                KeyCode::Backspace => {
                    query.pop();
                    self.find_next(true, true);
                }
                _ => {
                    if let Some(ch) = typed_character(key) {
                        query.push(ch);
                        // Incremental, like Vim's incsearch.
                        self.find_next(true, true);
                    }
                }
            }
            return Action::Stay;
        }
        if self.search.is_some() && self.search_typing && key.code == KeyCode::Enter {
            self.search_typing = false;
            if self.search.as_deref() == Some("") {
                self.search = None;
            }
            return Action::Stay;
        }
        if key.code == KeyCode::Tab && !self.typing() {
            self.preview_focus = true;
            return Action::Stay;
        }
        if control(key, 'r') {
            self.refresh(path, history_filter);
            return Action::Stay;
        }
        if control(key, 'd') || key.code == KeyCode::PageDown {
            self.offset = self.offset.saturating_add(10);
            return Action::Stay;
        }
        if control(key, 'u') || key.code == KeyCode::PageUp {
            self.offset = self.offset.saturating_sub(10);
            return Action::Stay;
        }
        // LazyGit's keys for scrolling the main view.
        if !self.typing() && matches!(typed_character(key), Some('J' | 'K')) {
            self.scroll_preview(if typed_character(key) == Some('J') {
                self.step()
            } else {
                -self.step()
            });
            return Action::Stay;
        }
        if key.code == KeyCode::Enter {
            return Action::Activate;
        }
        if let (Some(search), true) = (&mut self.search, self.search_typing) {
            match key.code {
                KeyCode::Esc => {
                    self.search = None;
                    self.filter(None);
                    self.load_preview(path);
                }
                KeyCode::Up | KeyCode::Down => {
                    self.nav.handle(key, self.visible.len());
                    self.defer_preview();
                }
                _ => {
                    if key.code == KeyCode::Backspace {
                        search.pop();
                    } else if let Some(ch) = typed_character(key) {
                        search.push(ch);
                    } else {
                        return Action::Stay;
                    }
                    self.filter(None);
                    self.defer_preview();
                }
            }
            return Action::Stay;
        }
        if let (Some(_), Some(ch @ ('n' | 'N'))) = (&self.find, typed_character(key)) {
            let count = self.nav.count.take().unwrap_or(1).min(1000);
            for _ in 0..count {
                self.find_next(ch == 'n', false);
            }
            return Action::Stay;
        }
        if key.code == KeyCode::Esc && self.find.take().is_some() {
            return Action::Stay;
        }
        if key.code == KeyCode::Esc && self.search.take().is_some() {
            self.filter(None);
            self.load_preview(path);
            return Action::Stay;
        }
        if key.code == KeyCode::Esc && self.range_start.take().is_some() {
            self.load_preview(path);
            return Action::Stay;
        }
        if key.code == KeyCode::Esc || typed_character(key) == Some('q') {
            return Action::Close;
        }
        let previous = self.nav.state.selected();
        if self.nav.handle(key, self.visible.len()) {
            if self.nav.state.selected() != previous {
                // Like LazyGit, load more history on reaching the end.
                let last = self.visible.len().checked_sub(1);
                if self.view.commit_list()
                    && self.divergence.is_none()
                    && self.search.is_none()
                    && self.items.len() >= self.limit
                    && self.nav.state.selected() == last
                {
                    self.limit = self.limit.saturating_add(250);
                    self.refresh(path, history_filter);
                    self.nav
                        .select(last.unwrap_or_default(), self.visible.len());
                }
                self.defer_preview();
            }
            return Action::Stay;
        }
        match typed_character(key) {
            Some('/') if self.view.commit_list() => {
                self.find = Some((String::new(), true));
            }
            Some('/') => {
                self.range_start = None;
                self.search = Some(String::new());
                self.search_typing = true;
                self.filter(None);
            }
            Some('v') if self.view.commit_list() && self.divergence.is_none() => {
                if self.range_start.take().is_none() {
                    self.range_start = self.selected().map(|item| item.id.clone());
                }
                self.load_preview(path);
            }
            Some('m') => return Action::Menu,
            Some(']') if self.view.commit_list() => {
                self.limit = self.limit.saturating_add(250);
                self.refresh(path, history_filter);
            }
            Some('[') if self.view.commit_list() => {
                self.limit = self.limit.saturating_sub(250).max(250);
                self.refresh(path, history_filter);
            }
            Some('D') if self.view.comparable() => {
                self.mark = if self.mark.is_some() {
                    None
                } else {
                    self.selected().and_then(|item| {
                        git::text(
                            path,
                            ["rev-parse", "--verify", &format!("{}^{{commit}}", item.id)],
                        )
                        .ok()
                    })
                };
                self.load_preview(path);
            }
            _ => {}
        }
        Action::Stay
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, split: Layout) {
        let [list_area, preview] = split.areas(area);
        self.draw_list(frame, list_area, None, true, &[]);
        self.draw_preview(frame, preview);
    }

    /// Draw the list. In the overview, `window` labels the box with its
    /// number key and `focused` marks whether it receives keys.
    pub fn draw_list(
        &mut self,
        frame: &mut Frame,
        list_area: Rect,
        window: Option<char>,
        focused: bool,
        tabs: &[(String, bool)],
    ) {
        let mut title = self.divergence.as_ref().map_or_else(
            || self.view.title().to_owned(),
            |(branch, other)| format!("{} ↑ ↔ {} ↓", short_branch(branch), short_branch(other)),
        );
        let query_note = match (&self.find, &self.search) {
            (Some((query, true)), _) => format!(" · /{query}▏ Enter keep · Esc cancel"),
            (Some((query, false)), _) => {
                let matches = self.find_matches();
                let selected = self.nav.state.selected().unwrap_or_default();
                match matches.iter().position(|&row| row == selected) {
                    _ if matches.is_empty() => format!(" · /{query} · no matches"),
                    Some(index) => format!(
                        " · /{query} · {}/{} · n/N · Esc clear",
                        index + 1,
                        matches.len()
                    ),
                    None => format!(" · /{query} · {} matches · n/N", matches.len()),
                }
            }
            (None, Some(query)) if self.search_typing => {
                format!(" · filter /{query}▏ Enter keep · Esc clear")
            }
            (None, Some(query)) => format!(" · filter /{query} · Esc clear"),
            (None, None) => String::new(),
        };
        title.push_str(&query_note);
        if let (View::RemoteBranches, Some(remote)) = (self.view, &self.scope)
            && window.is_none()
        {
            title = format!("{title} · {}", git::label(remote));
        }
        if let Some(key) = window {
            let name = match self.view {
                View::Commits => "Recent commits",
                View::Stash => "Stash",
                _ => &title,
            };
            title = format!("[{key}] {name}{query_note}");
        }
        // In the overview, list the window's tabs with the current one lit.
        let title = if let (Some(key), false) = (window, tabs.is_empty()) {
            let mut spans = vec![ratatui::text::Span::raw(format!("[{key}] "))];
            for (index, (name, current)) in tabs.iter().enumerate() {
                if index > 0 {
                    spans.push(ratatui::text::Span::styled(" · ", Color::DarkGray));
                }
                spans.push(if *current {
                    ratatui::text::Span::styled(
                        name.clone(),
                        Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                    )
                } else {
                    ratatui::text::Span::styled(name.clone(), Color::DarkGray)
                });
            }
            if !query_note.is_empty() {
                spans.push(ratatui::text::Span::styled(
                    query_note.clone(),
                    Color::Yellow,
                ));
            }
            Line::from(spans)
        } else {
            Line::from(title)
        };
        let range = self
            .range_start
            .as_ref()
            .and_then(|_| self.selection_range());
        let find_query = self
            .find
            .as_ref()
            .map(|(query, _)| query.to_lowercase())
            .filter(|query| !query.is_empty());
        let selected_row = self.nav.state.selected();
        // A reversed selection would turn colored text into colored blocks;
        // a background color keeps the row's colors readable.
        let plain_selection = crate::theme::get()
            .selection(focused)
            .add_modifier
            .contains(Modifier::REVERSED);
        let items: Vec<_> = self
            .visible
            .iter()
            .enumerate()
            .map(|(row, &index)| {
                let label = &self.items[index].label;
                let spans = &self.items[index].spans;
                let line = match label.strip_prefix("◆ ") {
                    // The selected row is drawn reversed, which would turn
                    // colored text into colored blocks.
                    _ if !(spans.is_empty() || plain_selection && Some(row) == selected_row) => {
                        Line::from(spans.clone())
                    }
                    Some(rest) if self.view.commit_list() => Line::from(vec![
                        ratatui::text::Span::styled("◆ ", Color::Cyan),
                        rest.to_owned().into(),
                    ]),
                    _ => Line::from(label.clone()),
                };
                let item = ListItem::new(match &find_query {
                    Some(query) => git::highlight(line, query),
                    None => line,
                });
                if range.as_ref().is_some_and(|range| range.contains(&row)) {
                    item.style(Style::new().bg(Color::DarkGray))
                } else {
                    item
                }
            })
            .collect();
        let theme = crate::theme::get();
        let visually_focused = if window.is_some() {
            focused
        } else {
            self.typing()
        };
        let mut block = theme.block(visually_focused).title(title);
        if window.is_some() {
            block = block.border_style(theme.border_style(focused, self.typing()));
        } else if self.typing() {
            block = block.border_style(theme.searching_border);
        }
        let list = List::new(items)
            .block(block)
            .highlight_symbol(if focused { "› " } else { "  " })
            .highlight_style(theme.selection(focused));
        self.nav.set_page(list_area.height);
        frame.render_stateful_widget(list, list_area, &mut self.nav.state);
    }

    pub fn draw_preview(&mut self, frame: &mut Frame, preview: Rect) {
        self.preview_page = usize::from(preview.height.saturating_sub(2)).max(1);
        self.preview_width = preview.width.saturating_sub(2);
        let lines = self
            .preview_render
            .rows(self.preview_version, self.preview_width, || {
                self.preview.lines()
            });
        // While searching, the last match may sit a third of the way down.
        let slack = if self.preview_search.is_some() {
            self.preview_page / 3
        } else {
            0
        };
        let offset_max = (lines.len() + slack).saturating_sub(self.preview_page);
        self.offset = self
            .offset
            .min(u16::try_from(offset_max).unwrap_or(u16::MAX));
        let mut title = self.mark.as_ref().map_or_else(
            || "Details".into(),
            |mark| format!("Compare to {}", &mark[..mark.len().min(12)]),
        );
        match &self.preview_search {
            Some((query, true, _)) => title.push_str(&format!(" · /{}▏", git::label(query))),
            Some((query, false, Some((0, _)))) => {
                title.push_str(&format!(" · /{} · no matches", git::label(query)));
            }
            Some((query, false, Some((index, total)))) => title.push_str(&format!(
                " · /{} · {index}/{total} · n/N",
                git::label(query)
            )),
            Some((query, false, None)) => title.push_str(&format!(" · /{}", git::label(query))),
            None if self.preview_focus => title.push_str(" · j/k scroll · / search · Esc back"),
            None => {}
        }
        let query = self
            .preview_search
            .as_ref()
            .map(|(query, _, _)| query.to_lowercase())
            .filter(|query| !query.is_empty());
        let lines: Vec<_> = lines
            .iter()
            .skip(usize::from(self.offset))
            .take(self.preview_page)
            .cloned()
            .map(|line| match &query {
                Some(query) => git::highlight(line, query),
                None => line,
            })
            .collect();
        let theme = crate::theme::get();
        let mut block = theme.block(self.preview_focus).title(title);
        if self.preview_focus {
            block = block.border_style(theme.active_border);
        }
        frame.render_widget(Paragraph::new(lines).block(block), preview);
    }
}

fn short_branch(reference: &str) -> &str {
    reference
        .strip_prefix("refs/heads/")
        .or_else(|| reference.strip_prefix("refs/remotes/"))
        .unwrap_or(reference)
}

fn divergent_commits(
    path: &Path,
    branch: &str,
    other: &str,
    limit: usize,
) -> io::Result<Vec<Item>> {
    let range = format!("{other}...{branch}");
    let count = format!("--max-count={limit}");
    let mut items = Vec::new();
    for (side, arrow) in [("--left-only", '↓'), ("--right-only", '↑')] {
        let output = git::text(
            path,
            [
                "log",
                "--topo-order",
                "--no-color",
                "--no-show-signature",
                "--format=%H%x09%h%d %s",
                &count,
                side,
                &range,
                "--",
            ],
        )?;
        items.extend(output.lines().filter_map(|line| {
            let (id, label) = line.split_once('\t')?;
            Some(Item {
                id: id.into(),
                name: id.into(),
                head: false,
                revision: None,
                label: format!("{arrow} {}", git::label(label)),
                followed_paths: Vec::new(),
                step: None,
                spans: Vec::new(),
            })
        }));
    }
    Ok(items)
}

/// A local branch's upstream as LazyGit shows it: `✓` when in sync,
/// `↑ahead↓behind` otherwise, `gone` when the upstream was deleted, then
/// the upstream's name. `None` without an upstream. `stale_gone` forces the
/// same "gone" status when `Ctrl+F` found the upstream missing on the
/// remote without pruning it, so Git's own tracking state still says
/// otherwise.
fn tracking(upstream: &str, track: &str, stale_gone: bool) -> Option<Vec<(String, Color)>> {
    if upstream.is_empty() {
        return None;
    }
    let count = |word: &str| {
        track
            .split(", ")
            .find_map(|part| part.strip_prefix(word))
            .and_then(|number| number.trim().parse::<usize>().ok())
            .unwrap_or(0)
    };
    let status = if track == "gone" || stale_gone {
        ("upstream gone".to_owned(), Color::Red)
    } else {
        let (ahead, behind) = (count("ahead "), count("behind "));
        match (ahead, behind) {
            (0, 0) => ("✓".to_owned(), Color::Green),
            (ahead, 0) => (format!("↑{ahead}"), Color::Yellow),
            (0, behind) => (format!("↓{behind}"), Color::Yellow),
            (ahead, behind) => (format!("↑{ahead}↓{behind}"), Color::Yellow),
        }
    };
    Some(vec![status, (git::label(upstream), Color::DarkGray)])
}

pub(crate) fn load(
    path: &Path,
    view: View,
    filter: Option<&HistoryFilter>,
    limit: usize,
    config: &Config,
    scope: Option<&str>,
    stale: &[String],
) -> io::Result<Vec<Item>> {
    let rows = match view {
        View::Branches | View::RemoteBranches | View::Tags => {
            let remote = scope.map(|remote| format!("refs/remotes/{remote}"));
            let namespace = match view {
                // Remote branches have their own tabs, one per remote.
                View::Branches => ["refs/heads", "refs/heads"],
                View::RemoteBranches => {
                    let Some(remote) = remote.as_deref() else {
                        return Ok(Vec::new());
                    };
                    [remote, remote]
                }
                _ => ["refs/tags", "refs/tags"],
            };
            let prefix = match view {
                View::Branches | View::RemoteBranches => ["refs/heads/", "refs/remotes/"],
                _ => ["refs/tags/", ""],
            };
            if matches!(view, View::Branches | View::RemoteBranches) {
                load_remotes(path);
            }
            let text = raw_text(
                path,
                [
                    "for-each-ref",
                    // Tags newest first, as LazyGit lists them; branches by
                    // name.
                    if view == View::Tags {
                        "--sort=-creatordate"
                    } else {
                        "--sort=refname"
                    },
                    "--format=%(HEAD)%09%(refname)%09%(symref)%09%(upstream:short)%09%(upstream:track,nobracket)%09%(subject)",
                    namespace[0],
                    namespace[1],
                ],
            )?;
            let mut items = text
                .lines()
                .filter_map(|line| {
                    let columns: Vec<_> = line.splitn(6, '\t').collect();
                    let [head, id, symref, upstream, track, subject] = columns.as_slice() else {
                        return None;
                    };
                    if !symref.is_empty() {
                        return None;
                    }
                    let name = prefix
                        .iter()
                        .find_map(|prefix| id.strip_prefix(prefix))
                        .unwrap_or(id);
                    // Remote branches already sit on their remote's tab, and
                    // their name starts with the remote (`origin/main`).
                    let shown = name.to_owned();
                    let subject = git::label(subject);
                    let stale_upstream = stale.iter().any(|branch| branch == upstream);
                    let tracking = tracking(upstream, track, stale_upstream);
                    // The remote branch itself, found gone by `Ctrl+F`
                    // without being pruned.
                    let gone = view == View::RemoteBranches && stale.contains(&shown);
                    let mut label = format!("{head} {shown}");
                    let mut spans = Vec::new();
                    let current = *head == "*";
                    if tracking.is_some() || current || gone {
                        // The checked-out branch stands out in bold green.
                        spans.push(if current {
                            ratatui::text::Span::styled(
                                label.clone(),
                                Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
                            )
                        } else if gone {
                            ratatui::text::Span::styled(label.clone(), Color::Red)
                        } else {
                            ratatui::text::Span::raw(label.clone())
                        });
                    }
                    if let Some(parts) = &tracking {
                        for (text, color) in parts {
                            label.push(' ');
                            label.push_str(text);
                            spans.push(ratatui::text::Span::raw(" "));
                            spans.push(ratatui::text::Span::styled(text.clone(), *color));
                        }
                    }
                    if gone {
                        label.push_str(" deleted upstream");
                        spans.push(ratatui::text::Span::raw(" "));
                        spans.push(ratatui::text::Span::styled(
                            "deleted upstream".to_owned(),
                            Color::Red,
                        ));
                    }
                    if !spans.is_empty() {
                        spans.push(ratatui::text::Span::raw(format!("  {subject}")));
                    }
                    label.push_str(&format!("  {subject}"));
                    Some(Item {
                        id: (*id).into(),
                        name: name.into(),
                        head: *head == "*",
                        revision: None,
                        label,
                        followed_paths: Vec::new(),
                        step: None,
                        spans,
                    })
                })
                .collect::<Vec<_>>();
            // The checked-out branch leads; the rest keep Git's order.
            items.sort_by_key(|item| !item.head);
            items
        }
        View::Commits | View::SubCommits | View::Reflog | View::Stash => {
            let count = format!("--max-count={limit}");
            let args = match view {
                View::Commits | View::SubCommits => vec![
                    "log",
                    count.as_str(),
                    "--no-color",
                    "--no-show-signature",
                    "--format=%H%x09%an%x09%h%x09%D%x09%s",
                ],
                View::Reflog => vec![
                    "reflog",
                    count.as_str(),
                    "--no-color",
                    "--no-show-signature",
                    "--format=%H%x09%h %gd %gs",
                ],
                _ => vec!["stash", "list", "--no-color", "--format=%gd%x09%gs"],
            };
            if view == View::Commits && git::text(path, ["rev-parse", "--verify", "HEAD"]).is_err()
            {
                return Ok(Vec::new());
            }
            let mut command = git::literal_command(path);
            command.args(args);
            let path_filter = filter.and_then(HistoryFilter::path);
            let follow = path_filter.filter(|filter| {
                matches!(view, View::Commits | View::SubCommits)
                    && !path.join(filter).is_dir()
                    && !filter.as_os_str().as_encoded_bytes().ends_with(b"/")
            });
            if view.commit_list()
                && let Some(filter) = filter
            {
                command.args(filter.log_args());
            }
            if matches!(view, View::Commits | View::SubCommits) {
                if follow.is_some() {
                    command.args([
                        "--follow",
                        "--find-renames",
                        "--no-notes",
                        "--name-status",
                        "-z",
                        "--format=tformat:%x00%H%x09%an%x09%h%x09%D%x09%s",
                    ]);
                } else if config.log_graph {
                    command.arg("--graph");
                }
                if view == View::Commits && config.log_all {
                    command.arg("--all");
                }
                if config.log_order != "default" {
                    command.arg(format!("--{}", config.log_order));
                }
            }
            if view == View::SubCommits {
                let Some(reference) = scope else {
                    return Ok(Vec::new());
                };
                command.arg(reference);
            }
            if let Some(filter) = path_filter.filter(|_| view != View::Stash) {
                command.arg("--").arg(filter);
            }
            // The graph of a followed file comes from a second log: the
            // first one's -z name-status records can't carry graph lines.
            let mut graph_command = (follow.is_some() && config.log_graph).then(|| {
                let mut graph = git::literal_command(path);
                graph.args([
                    "log",
                    count.as_str(),
                    "--no-color",
                    "--no-show-signature",
                    "--graph",
                    "--follow",
                    "--format=%H",
                ]);
                graph
            });
            for argument in command.get_args().skip(5) {
                if let Some(graph) = &mut graph_command
                    && argument != "--follow"
                    && !argument.to_string_lossy().starts_with("--format")
                    && !matches!(
                        argument.to_str(),
                        Some("--find-renames" | "--no-notes" | "--name-status" | "-z")
                    )
                {
                    graph.arg(argument);
                }
            }
            let remotes = load_remotes(path);
            let output = git::checked(command.output()?)?;
            if let Some(filter) = follow {
                let mut items = followed_history(&output, filter, &remotes);
                if let Some(mut graph) = graph_command
                    && let Ok(text) = graph.output().and_then(git::checked)
                {
                    let text = String::from_utf8_lossy(&text);
                    let prefixes: HashMap<&str, &str> = text
                        .lines()
                        .filter_map(|line| {
                            let (graph, id) = line.rsplit_once(' ').unwrap_or(("", line));
                            (id.len() >= 40).then_some((id, graph))
                        })
                        .collect();
                    for item in &mut items {
                        if let Some(graph) = prefixes.get(item.id.as_str()) {
                            item.label = format!("{graph}{}", item.label);
                            item.spans.splice(0..0, crate::log_colors::graph(graph));
                        }
                    }
                }
                mark_stack_heads(path, config, scope, &mut items);
                return Ok(items);
            }
            let text = String::from_utf8_lossy(&output);
            let mut items: Vec<_> = text
                .lines()
                .filter_map(|line| {
                    let (prefix, rest) = line.split_once('\t')?;
                    let (graph, id) = prefix
                        .rsplit_once(' ')
                        .map_or(("", prefix), |(graph, id)| (graph, id));
                    if view == View::Stash
                        && let Some(filter) = path_filter
                    {
                        let parent = format!("{id}^1");
                        let tracked_match = git::literal_command(path)
                            .args([
                                "diff",
                                "--no-ext-diff",
                                "--no-textconv",
                                "--quiet",
                                &parent,
                                id,
                                "--",
                            ])
                            .arg(filter)
                            .status()
                            .ok()
                            .and_then(|status| status.code())
                            == Some(1);
                        let untracked_match = || {
                            stash_untracked_parent(path, id).is_some_and(|untracked| {
                                git::literal_command(path)
                                    .args(["ls-tree", "-r", "--name-only", "-z", &untracked, "--"])
                                    .arg(filter)
                                    .output()
                                    .and_then(git::checked)
                                    .is_ok_and(|files| !files.is_empty())
                            })
                        };
                        if !tracked_match && !untracked_match() {
                            return None;
                        }
                    }
                    let (label, spans) = match view {
                        View::Stash => (format!("{id}  {}", git::label(rest)), Vec::new()),
                        View::Reflog => reflog_row(graph, rest),
                        _ => commit_row(graph, rest, &remotes),
                    };
                    Some(Item {
                        id: id.into(),
                        name: id.into(),
                        head: false,
                        revision: None,
                        label,
                        followed_paths: Vec::new(),
                        step: None,
                        spans,
                    })
                })
                .collect();
            if matches!(view, View::Commits | View::SubCommits) {
                mark_stack_heads(path, config, scope, &mut items);
            }
            if view == View::Commits && filter.is_none() {
                items.splice(0..0, rebase_steps(path));
            }
            items
        }
        View::Remotes => raw_text(path, ["remote"])?
            .lines()
            .map(|name| Item {
                id: name.into(),
                name: name.into(),
                head: false,
                revision: None,
                label: git::label(name),
                followed_paths: Vec::new(),
                step: None,
                spans: Vec::new(),
            })
            .collect(),
        View::Worktrees => {
            let bytes = git::output(path, ["worktree", "list", "--porcelain", "-z"])?;
            bytes
                .split(|byte| *byte == 0)
                .filter_map(|record| {
                    let path = record.strip_prefix(b"worktree ")?;
                    let id = std::str::from_utf8(path).ok()?;
                    Some(Item {
                        id: id.into(),
                        name: id.into(),
                        head: false,
                        revision: None,
                        label: git::label(id),
                        followed_paths: Vec::new(),
                        step: None,
                        spans: Vec::new(),
                    })
                })
                .collect()
        }
        View::Help | View::CommitFiles => Vec::new(),
        View::Submodules => {
            if !path.join(".gitmodules").is_file() {
                return Ok(Vec::new());
            }
            let entries = git::output(
                path,
                ["config", "--file", ".gitmodules", "--null", "--list"],
            )?;
            entries
                .split(|byte| *byte == 0)
                .filter_map(|record| {
                    let entry = std::str::from_utf8(record).ok()?;
                    let (key, id) = entry.split_once('\n')?;
                    key.strip_prefix("submodule.")
                        .and_then(|key| key.strip_suffix(".path"))
                        .map(|name| Item {
                            id: id.into(),
                            name: name.into(),
                            head: false,
                            revision: None,
                            label: git::label(id),
                            followed_paths: Vec::new(),
                            step: None,
                            spans: Vec::new(),
                        })
                })
                .collect()
        }
    };
    Ok(rows)
}

/// LazyGit lists a rebase's remaining steps above the commits, newest step
/// first, and marks where the rebase stopped.
fn rebase_steps(path: &Path) -> Vec<Item> {
    let todo = git::rebase_todo(path);
    if todo.is_empty() {
        return Vec::new();
    }
    let mut items: Vec<_> = todo
        .into_iter()
        .enumerate()
        .rev()
        .map(|(step, (action, id, rest))| {
            let short = id.get(..id.len().min(8)).unwrap_or(&id).to_owned();
            Item {
                id: if id.is_empty() {
                    format!("todo:{action} {rest}")
                } else {
                    id.clone()
                },
                name: id,
                head: false,
                revision: None,
                label: format!("  {action:<6} {short} {}", git::label(&rest)),
                followed_paths: Vec::new(),
                step: Some(step),
                spans: Vec::new(),
            }
        })
        .collect();
    if let Some(last) = items.last_mut() {
        last.label.push_str("  ◀ next");
    }
    items
}

fn mark_stack_heads(path: &Path, config: &Config, scope: Option<&str>, items: &mut [Item]) {
    let Ok(branches) = raw_text(
        path,
        [
            "for-each-ref",
            "--format=%(HEAD)%09%(objectname)%09%(refname)",
            "refs/heads",
        ],
    ) else {
        return;
    };
    let heads: HashSet<_> = branches
        .lines()
        .filter_map(|line| {
            let (head, rest) = line.split_once('\t')?;
            let (id, reference) = rest.split_once('\t')?;
            let name = reference.strip_prefix("refs/heads/")?;
            (head != "*"
                && scope != Some(reference)
                && !config.main_branches.iter().any(|main| main == name))
            .then_some(id)
        })
        .collect();
    let focus = scope.unwrap_or("HEAD");
    let shared_tip = crate::rebase::commit_id(path, focus)
        .ok()
        .filter(|tip| heads.contains(tip.as_str()));
    let mark_shared_tip = shared_tip.is_some()
        && git::text(
            path,
            ["config", "--type=bool", "--get", "rebase.updateRefs"],
        )
        .is_ok_and(|value| value == "true");
    for item in items {
        if heads.contains(item.id.as_str())
            && (mark_shared_tip || shared_tip.as_deref() != Some(&item.id))
        {
            let marker = if item.label.starts_with(' ') {
                "◆"
            } else {
                "◆ "
            };
            item.label.insert_str(0, marker);
            if !item.spans.is_empty() {
                item.spans
                    .insert(0, ratatui::text::Span::styled(marker, Color::Cyan));
            }
        }
    }
}

/// The repository's remote names, also kept for coloring previews.
fn load_remotes(path: &Path) -> Vec<String> {
    let remotes: Vec<String> = raw_text(path, ["remote"])
        .map(|text| text.lines().map(str::to_owned).collect())
        .unwrap_or_default();
    crate::log_colors::set_remotes(remotes.clone());
    remotes
}

/// A commit row from the log's `%an`, `%h`, `%D`, and `%s` fields (tab
/// separated) after `graph`: its text, and the same text in colors.
fn commit_row(
    graph: &str,
    fields: &str,
    remotes: &[String],
) -> (String, Vec<ratatui::text::Span<'static>>) {
    use crate::log_colors;
    use ratatui::text::Span;
    let mut fields = fields.splitn(4, '\t');
    let author = fields.next().unwrap_or_default();
    let hash = fields.next().unwrap_or_default();
    let refs = git::label(fields.next().unwrap_or_default());
    let subject = git::label(fields.next().unwrap_or_default());
    let mut spans = log_colors::graph(graph);
    spans.push(Span::raw(" "));
    spans.push(Span::styled(hash.to_owned(), log_colors::HASH));
    spans.push(Span::raw(" "));
    spans.push(Span::styled(
        log_colors::initials(&git::label(author)),
        log_colors::author_color(author),
    ));
    spans.push(Span::raw(" "));
    if !refs.is_empty() {
        spans.extend(log_colors::decorations(&refs, remotes));
        spans.push(Span::raw(" "));
    }
    spans.push(Span::raw(subject));
    (spans_text(&spans), spans)
}

/// A reflog row from `%h %gd %gs` after `graph`.
fn reflog_row(graph: &str, fields: &str) -> (String, Vec<ratatui::text::Span<'static>>) {
    use crate::log_colors;
    use ratatui::text::Span;
    let fields = git::label(fields);
    let (hash, rest) = fields.split_once(' ').unwrap_or((&fields, ""));
    let (selector, message) = rest.split_once(' ').unwrap_or((rest, ""));
    let mut spans = log_colors::graph(graph);
    spans.push(Span::raw(" "));
    spans.push(Span::styled(hash.to_owned(), log_colors::HASH));
    spans.push(Span::raw(" "));
    spans.push(Span::styled(selector.to_owned(), Color::DarkGray));
    spans.push(Span::raw(format!(" {message}")));
    (spans_text(&spans), spans)
}

fn spans_text(spans: &[ratatui::text::Span<'_>]) -> String {
    spans.iter().map(|span| span.content.as_ref()).collect()
}

fn followed_history(output: &[u8], filter: &Path, remotes: &[String]) -> Vec<Item> {
    // Each commit starts with a NUL and a hash/label record. Git then emits
    // NUL-delimited status/path records, with two paths for copies and renames.
    let mut records = output.split(|&byte| byte == 0).peekable();
    let mut items = Vec::new();
    let mut directory = false;
    while let Some(header) = records.next() {
        let header = String::from_utf8_lossy(header);
        let Some((id, summary)) = header.split_once('\t') else {
            continue;
        };
        let mut followed_paths = Vec::new();
        while let Some(status) = records.next_if(|record| !record.is_empty()) {
            let status = status.strip_prefix(b"\n").unwrap_or(status);
            let path_count = if matches!(status.first(), Some(b'R' | b'C')) {
                2
            } else {
                1
            };
            followed_paths.extend(records.by_ref().take(path_count).filter_map(git_path));
        }
        directory |= followed_paths
            .iter()
            .map(Path::new)
            .any(|path| path != filter && path.starts_with(filter));
        let (label, spans) = commit_row("", summary, remotes);
        items.push(Item {
            id: id.into(),
            name: id.into(),
            head: false,
            revision: None,
            label,
            followed_paths,
            spans,
            step: None,
        });
    }
    if directory {
        // A deleted directory need not exist in the worktree. Keep its full
        // pathspec in previews instead of picking an arbitrary child.
        for item in &mut items {
            item.followed_paths.clear();
        }
    }
    items
}

fn git_path(bytes: &[u8]) -> Option<OsString> {
    #[cfg(unix)]
    return Some(OsString::from_vec(bytes.to_vec()));
    #[cfg(not(unix))]
    std::str::from_utf8(bytes).ok().map(OsString::from)
}

fn stash_untracked_parent(path: &Path, stash: &str) -> Option<String> {
    git::text(
        path,
        ["rev-parse", "--verify", "--quiet", &format!("{stash}^3")],
    )
    .ok()
}

fn commit_files(path: &Path, revision: &str, base: Option<&str>) -> io::Result<Vec<Item>> {
    let bytes = if let Some(base) = base {
        git::output(
            path,
            [
                "diff",
                "--no-renames",
                "--name-status",
                "-z",
                base,
                revision,
                "--",
            ],
        )?
    } else {
        git::output(
            path,
            [
                "diff-tree",
                "--root",
                "--no-commit-id",
                "--no-renames",
                "--name-status",
                "--diff-merges=first-parent",
                "-r",
                "-z",
                revision,
                "--",
            ],
        )?
    };
    let mut records = bytes.split(|byte| *byte == 0);
    let mut items = Vec::new();
    while let (Some(status), Some(file)) = (records.next(), records.next()) {
        let Ok(file) = std::str::from_utf8(file) else {
            continue;
        };
        items.push(Item {
            id: file.into(),
            name: file.into(),
            head: false,
            revision: Some(revision.into()),
            label: format!("{}  {}", String::from_utf8_lossy(status), git::label(file)),
            followed_paths: Vec::new(),
            step: None,
            spans: Vec::new(),
        });
    }
    Ok(items)
}

fn raw_text<const N: usize>(path: &Path, args: [&str; N]) -> io::Result<String> {
    String::from_utf8(git::output(path, args)?).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_out_branch_leads_the_branch_list() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let run = |args: &[&str]| {
            git::checked(git::command(repo).args(args).output().unwrap()).unwrap();
        };
        run(&["init", "--initial-branch=main"]);
        run(&["config", "user.name", "Yaan Test"]);
        run(&["config", "user.email", "test@example.invalid"]);
        run(&["commit", "--allow-empty", "-m", "a"]);
        run(&["branch", "alpha"]);
        run(&["switch", "-c", "zulu"]);
        let names = |items: Vec<Item>| items.into_iter().map(|item| item.name).collect::<Vec<_>>();
        let branches = load(repo, View::Branches, None, 0, &Config::default(), None, &[]).unwrap();
        assert_eq!(names(branches), ["zulu", "alpha", "main"]);
    }

    #[test]
    fn tags_list_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let run = |args: &[&str], date: &str| {
            let output = git::command(repo)
                .args(args)
                .env("GIT_COMMITTER_DATE", date)
                .env("GIT_AUTHOR_DATE", date)
                .output()
                .unwrap();
            git::checked(output).unwrap();
        };
        let old = "2026-01-01T10:00:00Z";
        run(&["init", "--initial-branch=main"], old);
        run(&["config", "user.name", "Yaan Test"], old);
        run(&["config", "user.email", "test@example.invalid"], old);
        run(&["commit", "--allow-empty", "-m", "a"], old);
        // Names sort the other way round, so only the dates order them.
        run(&["tag", "-a", "v0.10.0", "-m", "newest"], "2026-03-01T10:00:00Z");
        run(&["tag", "-a", "v0.9.0", "-m", "middle"], "2026-02-01T10:00:00Z");
        run(&["tag", "v0.1.0"], old);
        let tags = load(repo, View::Tags, None, 0, &Config::default(), None, &[]).unwrap();
        let names: Vec<_> = tags.into_iter().map(|item| item.name).collect();
        assert_eq!(names, ["v0.10.0", "v0.9.0", "v0.1.0"]);
    }

    #[test]
    fn gone_upstream_branches_are_marked_without_being_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("work");
        let bare = dir.path().join("remote.git");
        std::fs::create_dir_all(&repo).unwrap();
        let run = |args: &[&str]| {
            git::checked(git::command(&repo).args(args).output().unwrap()).unwrap();
        };
        git::checked(
            git::command(dir.path())
                .args(["init", "--bare", "remote.git"])
                .output()
                .unwrap(),
        )
        .unwrap();
        run(&["init", "--initial-branch=main"]);
        run(&["config", "user.name", "Yaan Test"]);
        run(&["config", "user.email", "test@example.invalid"]);
        run(&["commit", "--allow-empty", "-m", "a"]);
        run(&["remote", "add", "origin", bare.to_str().unwrap()]);
        run(&["push", "-u", "origin", "main"]);
        run(&["branch", "feature"]);
        run(&["push", "-u", "origin", "feature"]);

        // `feature`'s upstream still resolves locally (nothing was pruned),
        // so only the `stale` list says it is gone on the remote.
        let stale = vec!["origin/feature".to_owned()];
        let branches = load(
            &repo,
            View::Branches,
            None,
            0,
            &Config::default(),
            None,
            &stale,
        )
        .unwrap();
        let feature = branches.iter().find(|item| item.name == "feature").unwrap();
        assert!(feature.label.contains("upstream gone"), "{}", feature.label);
        assert!(
            feature
                .spans
                .iter()
                .any(|span| span.content.contains("upstream gone")
                    && span.style.fg == Some(Color::Red)),
            "{:?}",
            feature.spans
        );

        let remote_branches = load(
            &repo,
            View::RemoteBranches,
            None,
            0,
            &Config::default(),
            Some("origin"),
            &stale,
        )
        .unwrap();
        let remote_feature = remote_branches
            .iter()
            .find(|item| item.name == "origin/feature")
            .unwrap();
        assert!(
            remote_feature.label.contains("deleted upstream"),
            "{}",
            remote_feature.label
        );
        assert!(
            remote_feature
                .spans
                .iter()
                .any(|span| span.content.contains("deleted upstream")
                    && span.style.fg == Some(Color::Red)),
            "{:?}",
            remote_feature.spans
        );
    }

    #[test]
    fn date_filters_read_ranges_and_open_ends() {
        let args = |input: &str| HistoryFilter::date(input).map(|filter| filter.log_args());
        assert_eq!(
            args("2026-01-01..2026-06-30"),
            Some(vec![
                "--since=2026-01-01".into(),
                "--until=2026-06-30".into()
            ])
        );
        assert_eq!(
            args("2 weeks ago.."),
            Some(vec!["--since=2 weeks ago".into()])
        );
        assert_eq!(args("..yesterday"), Some(vec!["--until=yesterday".into()]));
        assert_eq!(args("monday"), Some(vec!["--since=monday".into()]));
        assert!(args(" .. ").is_none());
    }

    #[test]
    fn followed_history_keeps_rename_paths_with_tabs_and_newlines() {
        let output = b"\0rename\tRename file\0\nR100\0old\tfile\0new\nfile\0\0root\tAdd file\0\nA\0old\tfile\0";
        let rows = followed_history(output, Path::new("new\nfile"), &[]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "rename");
        assert_eq!(rows[0].followed_paths, ["old\tfile", "new\nfile"]);
        assert_eq!(rows[1].id, "root");
        assert_eq!(rows[1].followed_paths, ["old\tfile"]);
    }

    #[test]
    fn a_deleted_directory_keeps_its_directory_filter_for_ranges() {
        let output = b"\0delete\tDelete directory\0\nD\0dir/one\0D\0dir/two\0";
        let rows = followed_history(output, Path::new("dir"), &[]);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].followed_paths.is_empty());
    }

    #[test]
    fn commit_rows_show_initials_and_decorations() {
        let (label, spans) = commit_row(
            "*",
            "Apiseg Chainarong\tc9d53e6\tHEAD -> main, origin/main, tag: v1\tUpdate\tthings",
            &["origin".into()],
        );
        assert_eq!(
            label,
            "* c9d53e6 AC (HEAD -> main, origin/main, tag: v1) Update\tthings"
                .replace('\t', &git::label("\t"))
        );
        assert_eq!(spans_text(&spans), label);
        let (label, _) = commit_row("", "Christoph\tbe59b39\t\tfix typo", &[]);
        assert_eq!(label, " be59b39 Ch fix typo");
    }
}
