use std::{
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

use crate::{Navigation, config::Config, control, git};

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
    searching: bool,
    query: String,
    repos: Vec<git::Summary>,
    issues: Vec<String>,
    visible: Vec<usize>,
    nav: Navigation,
    preview: Option<(PathBuf, String)>,
    preview_offset: u16,
    batch: Option<Receiver<Vec<String>>>,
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
    preview_zoom: bool,
    /// Changed files (status, path) of the repository the preview shows.
    changes: Vec<(String, String, bool)>,
    change_nav: Navigation,
    change_diff: Vec<String>,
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
            batch: None,
            report: None,
            report_nav: Navigation::default(),
            confirm_sync: false,
            notice: None,
            rows_area: Rect::default(),
            preview_area: Rect::default(),
            preview_focus: false,
            preview_zoom: false,
            changes: Vec::new(),
            change_nav: Navigation::default(),
            change_diff: Vec::new(),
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
        let selected = self.selected().map(|repo| repo.path.clone());
        (self.repos, self.issues) = git::scan(&self.root, self.scan);
        self.preview = None;
        self.filter(selected);
    }

    pub fn set_config(&mut self, config: Rc<Config>) {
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
            self.refresh();
        }
    }

    pub fn tick(&mut self) {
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

    fn ensure_preview(&mut self) {
        let Some(repo) = self.selected() else {
            self.preview = None;
            return;
        };
        if self
            .preview
            .as_ref()
            .is_some_and(|(path, _)| path == &repo.path)
        {
            return;
        }
        let path = repo.path.clone();
        let text = git::preview(&path)
            .unwrap_or_else(|error| format!("Cannot preview repository: {error}"));
        self.preview = Some((path, text));
        self.preview_offset = 0;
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
            } else if self.preview_focus {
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
    /// as if it were open.
    fn focus_preview(&mut self) {
        let Some(path) = self.selected().map(|repo| repo.path.clone()) else {
            return;
        };
        self.changes = match git::status(&path, true) {
            Ok(status) => status
                .changes
                .iter()
                .map(|change| {
                    (
                        format!("{}{}", change.index, change.working),
                        change.path.to_string_lossy().into_owned(),
                        change.untracked(),
                    )
                })
                .collect(),
            Err(error) => {
                self.notice = Some(format!("Cannot read changes: {error}"));
                return;
            }
        };
        // A root entry first, like the repository's file tree: it shows
        // every change at once.
        if !self.changes.is_empty() {
            self.changes.insert(0, ("▼".into(), "/".into(), false));
        }
        self.preview_focus = true;
        self.change_nav = Navigation::default();
        self.change_nav.select(0, self.changes.len());
        self.load_change_diff();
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
            self.change_diff = vec!["No changes".into()];
            return;
        };
        if file == "/" {
            self.change_diff = whole_diff(&repo, &self.changes[1..]);
            return;
        }
        let mut command = git::command(&repo);
        if *untracked {
            command.args(["diff", "--no-color", "--no-index", "--", "/dev/null", file]);
        } else {
            command.args(["diff", "--no-color", "HEAD", "--", file]);
        }
        self.change_diff = match command.output() {
            Ok(output) => String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(str::to_owned)
                .collect(),
            Err(error) => vec![format!("Cannot read diff: {error}")],
        };
        if self.change_diff.is_empty() {
            self.change_diff = vec!["No textual changes".into()];
        }
    }

    /// Keys while the preview has focus; `None` lets the dashboard handle
    /// the key (Enter opens the repository, Ctrl shortcuts still work).
    fn handle_preview(&mut self, key: KeyEvent) -> Option<Action> {
        let page = self.diff_page.max(1);
        match (key.code, crate::typed_character(key)) {
            (KeyCode::Left | KeyCode::Esc | KeyCode::Tab, _) | (_, Some('h' | 'q')) => {
                self.preview_focus = false;
            }
            (_, Some('+')) => self.preview_zoom = !self.preview_zoom,
            (_, Some('J')) => self.diff_offset = self.diff_offset.saturating_add(3),
            (_, Some('K')) => self.diff_offset = self.diff_offset.saturating_sub(3),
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
        if key.code == KeyCode::Esc {
            if self.searching {
                self.searching = false;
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
        } else if matches!(key.code, KeyCode::Right | KeyCode::Tab)
            || crate::typed_character(key) == Some('l')
        {
            self.focus_preview();
        } else if crate::typed_character(key) == Some('+') {
            self.preview_zoom = !self.preview_zoom;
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
        let mode = if self.searching { "SEARCH" } else { "NORMAL" };
        let filter = if self.dirty { "dirty" } else { "all" };
        frame.render_widget(
            Line::from(format!(
                " {mode} /{}  [{filter}: {}/{}]",
                self.query,
                self.visible.len(),
                self.repos.len()
            )),
            search,
        );

        if let Some(report) = &self.report {
            let list = List::new(report.iter().map(|line| git::label(line)))
                .block(Block::bordered().title("Git batch results · Esc close"))
                .highlight_symbol("› ")
                .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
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
        let [table, preview] = if self.preview_zoom {
            Layout::horizontal([Constraint::Length(0), Constraint::Fill(1)]).areas(contents)
        } else if self.config.preview == 0 {
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(0)]).areas(contents)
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
                let row = Line::from(vec![
                    format!("{} ", column(&git::label(&path), widths[0])).into(),
                    Span::styled(
                        column(&status, widths[1]),
                        if repo.dirty {
                            Color::Yellow
                        } else {
                            Color::Green
                        },
                    ),
                    format!(
                        " {} {} {}",
                        column(&repo.branch, widths[2]),
                        column(&repo.updated, widths[3]),
                        column(&repo.subject, widths[4])
                    )
                    .into(),
                ]);
                ListItem::new(row)
            }))
            .highlight_symbol("› ")
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
            frame.render_stateful_widget(list, rows, &mut self.nav.state);
        }
        if self.preview_focus && preview.width > 0 && preview.height > 0 {
            self.draw_changes(frame, preview);
        } else if preview.width > 0 && preview.height > 0 {
            self.ensure_preview();
            let text = self.preview.as_ref().map_or_else(
                || "Select a repository".into(),
                |(_, text)| text.lines().map(git::label).collect::<Vec<_>>().join("\n"),
            );
            let maximum = text
                .lines()
                .count()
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
        let keys = if self.searching {
            " type search · ↑/↓ or ^N/^P move · Enter/Esc normal mode · ^W clear · ^D dirty · ^R refresh"
        } else {
            " j/k move · l preview changes · + zoom preview · Enter open · / search · ^D dirty · q quit"
        };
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
        let focus = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
        // Zoomed (or wide enough), files sit on the left and the diff on the
        // right, like the repository view; otherwise files stack above.
        let [files, diff] = if self.preview_zoom || area.width >= 140 {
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
        let title = if items.is_empty() {
            format!("{name} · no changes · h back")
        } else {
            format!(
                "{name} · {} changed · j/k file · h back · + zoom · Enter open",
                self.changes.len().saturating_sub(1)
            )
        };
        let list = List::new(items)
            .block(Block::bordered().border_style(focus).title(title))
            .highlight_symbol("› ")
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        frame.render_stateful_widget(list, files, &mut self.change_nav.state);
        self.diff_page = usize::from(diff.height.saturating_sub(2)).max(1);
        let rows = git::diff_lines(
            self.change_diff.iter().map(String::as_str),
            diff.width.saturating_sub(2),
        );
        self.diff_offset = self
            .diff_offset
            .min(rows.len().saturating_sub(self.diff_page));
        let lines: Vec<_> = rows
            .into_iter()
            .skip(self.diff_offset)
            .take(self.diff_page)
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
