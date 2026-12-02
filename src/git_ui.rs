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
    widgets::{Block, BorderType, List, ListItem, Paragraph},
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

/// The windows reachable with number keys and ←/→, left to right.
pub const WINDOWS: [(char, &str, Option<View>); 4] = [
    ('2', "Files", None),
    ('3', "Branches", Some(View::Branches)),
    ('4', "Commits", Some(View::Commits)),
    ('5', "Stash", Some(View::Stash)),
];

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

    /// LazyGit's numbered windows: 1 status and 2 files (both the native
    /// changed-files view, `None`), 3 branches, 4 commits, 5 stash.
    /// Alt+1–5, since plain digits are Vim counts. On macOS, Option+digit
    /// types a character unless the terminal sends Option as Meta, so the
    /// characters of the US and German layouts count too (German Option+5
    /// is `[`, which already switches tabs).
    pub fn window_from_key(key: KeyEvent) -> Option<Option<Self>> {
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
        Some(match digit {
            '1' | '2' => None,
            '3' => Some(Self::Branches),
            '4' => Some(Self::Commits),
            '5' => Some(Self::Stash),
            _ => return None,
        })
    }

    /// The numbered window a view belongs to, in `WINDOWS` order.
    pub fn window(view: Option<Self>) -> Option<usize> {
        match view {
            None | Some(Self::Worktrees | Self::Submodules) => Some(0),
            Some(Self::Branches | Self::Remotes | Self::RemoteBranches | Self::Tags) => Some(1),
            Some(Self::Commits | Self::Reflog | Self::CommitFiles | Self::SubCommits) => Some(2),
            Some(Self::Stash) => Some(3),
            Some(Self::Help) => None,
        }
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
    Author { pattern: String, literal: bool },
}

impl HistoryFilter {
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Path(path) => Some(path),
            Self::Author { .. } => None,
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
    search: Option<String>,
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
    /// When a deferred preview should load, and previews already shown.
    preview_due: Option<Instant>,
    preview_cache: HashMap<String, String>,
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
        let mut panel = Self {
            view,
            diff_options,
            config,
            items: Vec::new(),
            visible: Vec::new(),
            nav: Navigation::default(),
            search: None,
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
            preview_due: None,
            preview_cache: HashMap::new(),
        };
        panel.refresh(path, history_filter);
        panel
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

    /// Show the items under `scope`, such as one remote's branches.
    pub fn set_scope(&mut self, path: &Path, scope: &str, filter: Option<&HistoryFilter>) {
        self.scope = Some(scope.to_owned());
        self.refresh(path, filter);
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

    pub fn scroll_preview(&mut self, lines: i32) {
        self.offset = self
            .offset
            .saturating_add_signed(lines.clamp(-1000, 1000) as i16);
    }

    pub fn editing(&self) -> bool {
        self.search.is_some() || self.preview_focus
    }

    pub fn preview_focused(&self) -> bool {
        self.preview_focus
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
        let page = i32::try_from(self.preview_page).unwrap_or(i32::MAX);
        match (key.code, typed_character(key)) {
            (KeyCode::Tab, _) => self.preview_focus = false,
            (KeyCode::Esc, _) if self.preview_search.is_some() => self.preview_search = None,
            (KeyCode::Esc, _) | (_, Some('q')) => self.preview_focus = false,
            (_, Some('/')) => self.preview_search = Some((String::new(), true, None)),
            (_, Some(ch @ ('n' | 'N'))) if self.preview_search.is_some() => {
                self.jump_to_match(ch == 'n', false);
            }
            (KeyCode::Down, _) | (_, Some('j')) => self.scroll_preview(1),
            (KeyCode::Up, _) | (_, Some('k')) => self.scroll_preview(-1),
            (_, Some('J')) => self.scroll_preview(3),
            (_, Some('K')) => self.scroll_preview(-3),
            (KeyCode::PageDown, _) => self.scroll_preview(page),
            (KeyCode::PageUp, _) => self.scroll_preview(-page),
            _ if control(key, 'd') => self.scroll_preview(page / 2),
            _ if control(key, 'u') => self.scroll_preview(-page / 2),
            (_, Some('g')) => self.offset = 0,
            (_, Some('G')) => self.offset = u16::MAX,
            _ => {}
        }
        Action::Stay
    }

    /// Scroll to the next (or previous) preview match, wrapping around,
    /// with it a third of the way down the pane.
    fn jump_to_match(&mut self, forward: bool, start: bool) {
        let Some((query, _, current)) = &mut self.preview_search else {
            return;
        };
        let matches = git::matching_rows(
            &git::diff_lines(self.preview.lines(), 1),
            &query.to_lowercase(),
        );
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
        // A selection on the first row follows new items (such as a fresh
        // commit) instead of the item that was there.
        let previous = self
            .selected()
            .filter(|_| self.nav.state.selected() != Some(0))
            .map(|item| item.name.clone());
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
                ),
            },
        };
        match items {
            Ok(items) => {
                self.items = items;
                self.filter(previous.as_deref());
                self.load_preview(path);
            }
            Err(error) => {
                self.items.clear();
                self.filter(None);
                self.preview = format!("Cannot read {}: {error}", self.view.title().to_lowercase());
            }
        }
    }

    fn filter(&mut self, select: Option<&str>) {
        let filter = self.search.as_deref().unwrap_or_default().to_lowercase();
        self.visible = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.label.to_lowercase().contains(&filter))
            .map(|(index, _)| index)
            .collect();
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
        self.offset = 0;
        self.preview_due = None;
        let key = self
            .selected()
            .map(|item| format!("{}\0{:?}\0{:?}", item.id, self.mark, self.range_start));
        if let Some(text) = key.as_ref().and_then(|key| self.preview_cache.get(key)) {
            self.preview = text.clone();
            return;
        }
        self.preview = self.compute_preview(path);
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
            match self.view {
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
        if let Some(search) = &mut self.search {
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
        if key.code == KeyCode::Tab && self.search.is_none() {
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
        if self.search.is_none() && matches!(typed_character(key), Some('J' | 'K')) {
            self.scroll_preview(if typed_character(key) == Some('J') {
                3
            } else {
                -3
            });
            return Action::Stay;
        }
        if key.code == KeyCode::Enter {
            return Action::Activate;
        }
        if let Some(search) = &mut self.search {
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
            Some('/') => {
                self.range_start = None;
                self.search = Some(String::new());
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
        if self.view == View::Help {
            frame.render_widget(
                Paragraph::new(
                    "FILES       j/k select, gg/G jump, Enter stage lines in the diff, / search diff (n/N next/prev), Tab staged/unstaged, s stage, u unstage, c commit\n\
                     FILE TREE   ` toggle tree, Enter toggle directory, -/= collapse/expand, v range, Space stage/unstage\n\
                     PATCH       j/k move, v select range, Space apply lines, a apply hunk\n\
                     WINDOWS     h/l or ←/→ move, Alt+1-5 jump, [/] tabs, Enter open, + full screen, Space checkout branch, J/K scroll preview\n\
                     PANELS      b branches, t tags, z stash, w worktrees, r remotes, S submodules, L reflog\n\
                     PANEL KEYS  / filter, v commit range, D compare, Enter open, Ctrl+D/U scroll\n\
                     ACTIONS     m lists contextual and repository commands, p pull, P push, : shell, O diff in pager\n\
                     COUNTS      12j/12k move 12 rows, 12G or 12gg go to row 12\n\
                     GENERAL     +/_ resize details, Ctrl+R refresh, Esc back, Ctrl+C exit",
                ).block(Block::bordered().title("Repository keys · Esc back")),
                area,
            );
            return;
        }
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
        if let Some(query) = &self.search {
            title.push_str(&format!(" · /{query}"));
        }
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
            title = format!("[{key}] {name}");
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
            Line::from(spans)
        } else {
            Line::from(title)
        };
        let range = self
            .range_start
            .as_ref()
            .and_then(|_| self.selection_range());
        let items: Vec<_> = self
            .visible
            .iter()
            .enumerate()
            .map(|(row, &index)| {
                let label = &self.items[index].label;
                let item = match label.strip_prefix("◆ ") {
                    Some(rest) if self.view.commit_list() => ListItem::new(Line::from(vec![
                        ratatui::text::Span::styled("◆ ", Color::Cyan),
                        rest.into(),
                    ])),
                    _ => ListItem::new(label.as_str()),
                };
                if range.as_ref().is_some_and(|range| range.contains(&row)) {
                    item.style(Style::new().bg(Color::DarkGray))
                } else {
                    item
                }
            })
            .collect();
        let mut block = Block::bordered().title(title);
        let mut highlight = Style::new().add_modifier(Modifier::REVERSED);
        if window.is_some() {
            block = block.border_type(BorderType::Rounded);
            if focused {
                block =
                    block.border_style(Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD));
            } else {
                block = block.border_style(Color::DarkGray);
                highlight = Style::new().add_modifier(Modifier::BOLD);
            }
        }
        let list = List::new(items)
            .block(block)
            .highlight_symbol(if focused { "› " } else { "  " })
            .highlight_style(highlight);
        frame.render_stateful_widget(list, list_area, &mut self.nav.state);
    }

    pub fn draw_preview(&mut self, frame: &mut Frame, preview: Rect) {
        self.preview_page = usize::from(preview.height.saturating_sub(2)).max(1);
        let lines = git::diff_lines(self.preview.lines(), preview.width.saturating_sub(2));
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
            .into_iter()
            .skip(usize::from(self.offset))
            .take(self.preview_page)
            .map(|line| match &query {
                Some(query) => git::highlight(line, query),
                None => line,
            })
            .collect();
        let mut block = Block::bordered().title(title);
        if self.preview_focus {
            block = block.border_style(Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD));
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
            })
        }));
    }
    Ok(items)
}

pub(crate) fn load(
    path: &Path,
    view: View,
    filter: Option<&HistoryFilter>,
    limit: usize,
    config: &Config,
    scope: Option<&str>,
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
            let text = raw_text(
                path,
                [
                    "for-each-ref",
                    "--format=%(HEAD)%09%(refname)%09%(symref)%09%(subject)",
                    namespace[0],
                    namespace[1],
                ],
            )?;
            text.lines()
                .filter_map(|line| {
                    let columns: Vec<_> = line.splitn(4, '\t').collect();
                    let [head, id, symref, subject] = columns.as_slice() else {
                        return None;
                    };
                    if !symref.is_empty() {
                        return None;
                    }
                    let name = prefix
                        .iter()
                        .find_map(|prefix| id.strip_prefix(prefix))
                        .unwrap_or(id);
                    let label = format!(
                        "{head} {}  {}",
                        if id.starts_with("refs/remotes/") {
                            format!("remote/{name}")
                        } else {
                            name.into()
                        },
                        git::label(subject)
                    );
                    Some(Item {
                        id: (*id).into(),
                        name: name.into(),
                        head: *head == "*",
                        revision: None,
                        label,
                        followed_paths: Vec::new(),
                    })
                })
                .collect()
        }
        View::Commits | View::SubCommits | View::Reflog | View::Stash => {
            let count = format!("--max-count={limit}");
            let args = match view {
                View::Commits | View::SubCommits => vec![
                    "log",
                    count.as_str(),
                    "--no-color",
                    "--no-show-signature",
                    "--format=%H%x09%h%d %s",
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
                && let Some(HistoryFilter::Author { pattern, literal }) = filter
            {
                if *literal {
                    command.arg("--fixed-strings");
                }
                command.arg(format!("--author={pattern}"));
            }
            if matches!(view, View::Commits | View::SubCommits) {
                if follow.is_some() {
                    command.args([
                        "--follow",
                        "--find-renames",
                        "--no-notes",
                        "--name-status",
                        "-z",
                        "--format=tformat:%x00%H%x09%h%d %s",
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
            let output = git::checked(command.output()?)?;
            if let Some(filter) = follow {
                let mut items = followed_history(&output, filter);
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
                    let label = if view == View::Stash {
                        format!("{id}  {}", git::label(rest))
                    } else {
                        format!("{graph} {}", git::label(rest))
                    };
                    Some(Item {
                        id: id.into(),
                        name: id.into(),
                        head: false,
                        revision: None,
                        label,
                        followed_paths: Vec::new(),
                    })
                })
                .collect();
            if matches!(view, View::Commits | View::SubCommits) {
                mark_stack_heads(path, config, scope, &mut items);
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
                        })
                })
                .collect()
        }
    };
    Ok(rows)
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
            if item.label.starts_with(' ') {
                item.label.insert(0, '◆');
            } else {
                item.label.insert_str(0, "◆ ");
            }
        }
    }
}

fn followed_history(output: &[u8], filter: &Path) -> Vec<Item> {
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
        items.push(Item {
            id: id.into(),
            name: id.into(),
            head: false,
            revision: None,
            label: format!(" {}", git::label(summary)),
            followed_paths,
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
    fn followed_history_keeps_rename_paths_with_tabs_and_newlines() {
        let output = b"\0rename\tRename file\0\nR100\0old\tfile\0new\nfile\0\0root\tAdd file\0\nA\0old\tfile\0";
        let rows = followed_history(output, Path::new("new\nfile"));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "rename");
        assert_eq!(rows[0].followed_paths, ["old\tfile", "new\nfile"]);
        assert_eq!(rows[1].id, "root");
        assert_eq!(rows[1].followed_paths, ["old\tfile"]);
    }

    #[test]
    fn a_deleted_directory_keeps_its_directory_filter_for_ranges() {
        let output = b"\0delete\tDelete directory\0\nD\0dir/one\0D\0dir/two\0";
        let rows = followed_history(output, Path::new("dir"));
        assert_eq!(rows.len(), 1);
        assert!(rows[0].followed_paths.is_empty());
    }
}
