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
            self.preview_offset = self.preview_offset.saturating_add_signed(wheel * 3);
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
        let [table, preview] = if self.config.preview == 0 {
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
        if preview.width > 0 && preview.height > 0 {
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
            " j/k move · gg/G jump · Enter open · / search · ^D dirty · ^R refresh · q quit"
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
