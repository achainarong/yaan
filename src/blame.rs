//! A blame view: who last changed each line of a file, with a short
//! summary of the selected line's commit below. Enter blames the line's previous version
//! (stepping back through history), Esc steps forward again, then closes.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
};

use crossterm::event::{KeyCode, KeyEvent, MouseEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::{Navigation, git, typed_character};

const UNCOMMITTED: &str = "0000000000000000000000000000000000000000";

#[derive(Clone)]
struct Commit {
    author: String,
    time: i64,
    summary: String,
    /// The commit and path this line came from before `commit` changed it.
    previous: Option<(String, String)>,
}

struct Row {
    commit: String,
    /// The line's number in the commit that last changed it.
    origin: usize,
    text: String,
}

/// A row's text as shown, with its syntax colors.
struct Shown {
    text: String,
    tokens: Vec<(std::ops::Range<usize>, crate::syntax::Token)>,
}

struct Version {
    /// `None` blames the working tree, including uncommitted lines.
    revision: Option<String>,
    path: String,
    rows: Vec<Row>,
    /// One per row.
    shown: Vec<Shown>,
    commits: HashMap<String, Commit>,
    nav: Navigation,
}

pub struct Blame {
    root: PathBuf,
    /// The current version last; Enter pushes an older one. Empty until
    /// the first blame has been read.
    versions: Vec<Version>,
    /// A version being read on another thread, and what it is of.
    loading: Option<(String, Receiver<io::Result<Version>>)>,
    preview: HashMap<String, String>,
    /// The commit summary being read on another thread.
    preview_job: Option<(String, Receiver<String>)>,
    offset: u16,
    search: Option<(String, bool)>,
    area: Rect,
}

pub enum Action {
    Stay,
    Close,
}

impl Blame {
    /// Start blaming `path`; `Git blame` runs on another thread and the view
    /// shows that it is loading until `tick` receives the result.
    pub fn open(root: &Path, revision: Option<&str>, path: &str) -> Self {
        let mut blame = Self {
            root: root.to_owned(),
            versions: Vec::new(),
            loading: None,
            preview: HashMap::new(),
            preview_job: None,
            offset: 0,
            search: None,
            area: Rect::default(),
        };
        blame.load(revision.map(str::to_owned), path.to_owned(), None);
        blame
    }

    fn load(&mut self, revision: Option<String>, path: String, line: Option<usize>) {
        let (sender, receiver) = mpsc::channel();
        let root = self.root.clone();
        let what = path.clone();
        thread::spawn(move || {
            let _ = sender.send(Version::load(&root, revision.as_deref(), &path, line));
        });
        self.loading = Some((what, receiver));
    }

    /// A Git read is running.
    pub fn pending(&self) -> bool {
        self.loading.is_some() || self.preview_job.is_some()
    }

    /// Take finished reads. `Err` carries a message to show; when the
    /// first blame fails there is nothing to show, and `closed` is set.
    pub fn tick(&mut self) -> Result<(), (String, bool)> {
        if let Some((commit, receiver)) = &self.preview_job {
            match receiver.try_recv() {
                Ok(text) => {
                    self.preview.insert(commit.clone(), text);
                    self.preview_job = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.preview_job = None,
            }
        }
        let Some((_, receiver)) = &self.loading else {
            return Ok(());
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(()),
            Err(TryRecvError::Disconnected) => Err(io::Error::other("The blame stopped")),
        };
        self.loading = None;
        match result {
            Ok(version) => {
                self.versions.push(version);
                self.offset = 0;
                Ok(())
            }
            Err(error) => Err((error.to_string(), self.versions.is_empty())),
        }
    }

    fn version(&self) -> Option<&Version> {
        self.versions.last()
    }

    fn version_mut(&mut self) -> Option<&mut Version> {
        self.versions.last_mut()
    }

    pub fn typing(&self) -> bool {
        self.search.as_ref().is_some_and(|(_, typing)| *typing)
    }

    fn selected(&self) -> Option<&Row> {
        let version = self.version()?;
        version.rows.get(version.nav.state.selected()?)
    }

    fn matches(&self) -> Vec<usize> {
        let Some((query, _)) = &self.search else {
            return Vec::new();
        };
        let query = query.to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        let Some(version) = self.version() else {
            return Vec::new();
        };
        version
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                let commit = version.commits.get(&row.commit);
                row.text.to_lowercase().contains(&query)
                    || row.commit.starts_with(&query)
                    || commit.is_some_and(|commit| commit.author.to_lowercase().contains(&query))
            })
            .map(|(index, _)| index)
            .collect()
    }

    fn jump(&mut self, forward: bool, here: bool) {
        let matches = self.matches();
        let Some(version) = self.version_mut() else {
            return;
        };
        let selected = version.nav.state.selected().unwrap_or_default();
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
            version.nav.select(row, version.rows.len());
        }
        self.offset = 0;
    }

    /// Blame the selected line's previous version: the file as it was
    /// before the commit that last changed the line.
    fn step_back(&mut self) -> io::Result<()> {
        if self.loading.is_some() {
            return Err(io::Error::other("Still reading the blame"));
        }
        let version = self
            .version()
            .ok_or_else(|| io::Error::other("Still reading the blame"))?;
        let row = self
            .selected()
            .ok_or_else(|| io::Error::other("No line selected"))?;
        if row.commit == UNCOMMITTED {
            return Err(io::Error::other("This line is not committed yet"));
        }
        let (parent, path) = version
            .commits
            .get(&row.commit)
            .and_then(|commit| commit.previous.clone())
            .ok_or_else(|| io::Error::other("The line was added in this commit"))?;
        let origin = row.origin;
        self.load(Some(parent), path, Some(origin));
        Ok(())
    }

    pub fn mouse(&mut self, event: MouseEvent) {
        let area = self.area;
        let Some(version) = self.version_mut() else {
            return;
        };
        let len = version.rows.len();
        if crate::list_mouse(&mut version.nav, area, len, event) == crate::ListMouse::Moved {
            self.offset = 0;
        }
    }

    /// Returns an error message to show, or whether to close.
    pub fn handle(&mut self, key: KeyEvent) -> Result<Action, String> {
        if self.versions.is_empty() {
            // Only closing works before the blame is read.
            return Ok(
                if key.code == KeyCode::Esc || typed_character(key) == Some('q') {
                    Action::Close
                } else {
                    Action::Stay
                },
            );
        }
        if let Some((query, typing @ true)) = &mut self.search {
            match key.code {
                KeyCode::Esc => self.search = None,
                KeyCode::Enter if query.is_empty() => self.search = None,
                KeyCode::Enter => {
                    *typing = false;
                    self.jump(true, true);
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
            return Ok(Action::Stay);
        }
        match (key.code, typed_character(key)) {
            (_, Some('/')) => {
                self.search = Some((String::new(), true));
                return Ok(Action::Stay);
            }
            (_, Some(ch @ ('n' | 'N'))) if self.search.is_some() => {
                let count = self
                    .version_mut()
                    .and_then(|version| version.nav.count.take())
                    .unwrap_or(1)
                    .min(1000);
                for _ in 0..count {
                    self.jump(ch == 'n', false);
                }
                return Ok(Action::Stay);
            }
            (KeyCode::Esc, _) if self.search.take().is_some() => return Ok(Action::Stay),
            // Esc stops reading an older version first.
            (KeyCode::Esc, _) if self.loading.take().is_some() => return Ok(Action::Stay),
            (KeyCode::Esc, _) | (_, Some('q')) => {
                if self.versions.len() > 1 {
                    self.versions.pop();
                    self.offset = 0;
                    return Ok(Action::Stay);
                }
                return Ok(Action::Close);
            }
            (KeyCode::Enter, _) => {
                self.step_back().map_err(|error| error.to_string())?;
                return Ok(Action::Stay);
            }
            (_, Some('J')) | (KeyCode::PageDown, _) => {
                self.offset = self
                    .offset
                    .saturating_add(if key.code == KeyCode::PageDown { 12 } else { 3 });
                return Ok(Action::Stay);
            }
            (_, Some('K')) | (KeyCode::PageUp, _) => {
                self.offset =
                    self.offset
                        .saturating_sub(if key.code == KeyCode::PageUp { 12 } else { 3 });
                return Ok(Action::Stay);
            }
            _ => {}
        }
        let Some(version) = self.version_mut() else {
            return Ok(Action::Stay);
        };
        let previous = version.nav.state.selected();
        let len = version.rows.len();
        version.nav.handle(key, len);
        if version.nav.state.selected() != previous {
            self.offset = 0;
        }
        Ok(Action::Stay)
    }

    /// The commit's summary, read on another thread the first time.
    fn commit_preview(&mut self, commit: &str) -> String {
        if commit == UNCOMMITTED {
            return "Not committed yet".into();
        }
        if let Some(text) = self.preview.get(commit) {
            return text.clone();
        }
        if self
            .preview_job
            .as_ref()
            .is_none_or(|(job, _)| job != commit)
        {
            let (sender, receiver) = mpsc::channel();
            let root = self.root.clone();
            let target = commit.to_owned();
            thread::spawn(move || {
                let _ = sender.send(read_commit(&root, &target));
            });
            self.preview_job = Some((commit.to_owned(), receiver));
        }
        "Loading…".into()
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let theme = crate::theme::get();
        let [body, footer] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
        // The code gets the full width; the commit is a short summary below
        // (a few lines, at most a third of the height).
        let summary = (body.height / 3).clamp(3, 9);
        let [list_area, preview_area] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(summary)]).areas(body);
        let query = self
            .search
            .as_ref()
            .map(|(query, _)| query.to_lowercase())
            .filter(|query| !query.is_empty());
        let Some(version) = self.version() else {
            let what = self
                .loading
                .as_ref()
                .map_or_else(String::new, |(path, _)| git::label(path));
            frame.render_widget(
                Paragraph::new("Loading…").block(
                    theme
                        .block(true)
                        .title(format!("Blame {what}"))
                        .border_style(theme.active_border),
                ),
                body,
            );
            frame.render_widget(
                Line::styled("Esc close", theme.options_text),
                footer,
            );
            return;
        };
        let author_width = version
            .commits
            .values()
            .map(|commit| commit.author.width())
            .max()
            .unwrap_or(0)
            .min(14);
        let mut last_commit = None;
        // The first line on screen names its commit too.
        // (Where the list will scroll to, as ratatui's List does it.)
        let rows = usize::from(list_area.height.saturating_sub(2)).max(1);
        let selected = version.nav.state.selected().unwrap_or(0);
        let previous = version.nav.state.offset();
        let top = if selected < previous {
            selected
        } else if selected >= previous + rows {
            selected + 1 - rows
        } else {
            previous
        };
        // Only the rows on screen are built: a long file would otherwise
        // be formatted and colored in full on every frame.
        let items: Vec<_> = version
            .rows
            .iter()
            .enumerate()
            .skip(top)
            .take(rows)
            .map(|(index, row)| {
                let first = last_commit != Some(&row.commit) || index == top;
                last_commit = Some(&row.commit);
                let gutter = if row.commit == UNCOMMITTED {
                    format!("{:<7} {:<author_width$} {:<10}", "-", "Not committed", "")
                } else if let Some(commit) = version.commits.get(&row.commit).filter(|_| first) {
                    let author: String = commit.author.chars().take(author_width).collect();
                    format!(
                        "{} {:<author_width$} {}",
                        &row.commit[..7],
                        author,
                        date(commit.time)
                    )
                } else {
                    " ".repeat(7 + 1 + author_width + 1 + 10)
                };
                let color = if row.commit == UNCOMMITTED {
                    Color::Yellow
                } else {
                    color_for(&row.commit)
                };
                let shown = &version.shown[index];
                let mut spans = vec![
                    Span::styled(gutter, Style::new().fg(color)),
                    Span::styled(" │ ", Color::DarkGray),
                ];
                spans.extend(crate::syntax::spans(
                    &shown.text,
                    &shown.tokens,
                    Style::new(),
                ));
                let line = Line::from(spans);
                ListItem::new(match &query {
                    Some(query) => git::highlight(line, query),
                    None => line,
                })
            })
            .collect();
        let where_ = match &version.revision {
            Some(revision) => format!(" at {}", &revision[..revision.len().min(8)]),
            None => String::new(),
        };
        let mut title = format!(
            "Blame {}{where_}{}{}",
            git::label(&version.path),
            if self.versions.len() > 1 {
                format!(" · {} back", self.versions.len() - 1)
            } else {
                String::new()
            },
            if self.loading.is_some() {
                " · reading the older version (Esc stops)"
            } else {
                ""
            }
        );
        if let Some((query, typing)) = &self.search {
            title.push_str(&format!(
                " · /{}{}",
                git::label(query),
                if *typing { "▏" } else { "" }
            ));
        }
        let list = List::new(items)
            .block(theme.block(true).title(title).border_style(theme.active_border))
            .highlight_style(theme.selected_line);
        self.area = list_area;
        let commit = self.selected().map(|row| row.commit.clone());
        if let Some(version) = self.version_mut() {
            version.nav.set_page(list_area.height);
            *version.nav.state.offset_mut() = top;
            let mut shown = ListState::default().with_selected(Some(selected - top));
            frame.render_stateful_widget(list, list_area, &mut shown);
        }
        let preview = commit
            .map(|commit| self.commit_preview(&commit))
            .unwrap_or_default();
        frame.render_widget(
            Paragraph::new(
                preview
                    .lines()
                    .map(|line| Line::from(git::label(line)))
                    .collect::<Vec<_>>(),
            )
            .scroll((self.offset, 0))
            .wrap(ratatui::widgets::Wrap { trim: false })
            .block(theme.block(false).title("Commit · J/K scroll")),
            preview_area,
        );
        frame.render_widget(
            Line::styled(
                crate::fit_keys(
                    &[
                        "j/k line",
                        "Enter blame the line's previous version",
                        "Esc back/close",
                        "/ search",
                        "J/K scroll commit",
                    ],
                    footer.width,
                ),
                theme.options_text.add_modifier(Modifier::empty()),
            ),
            footer,
        );
    }
}

fn read_commit(root: &Path, commit: &str) -> String {
    let text = git::text(
        root,
        [
            "show",
            "--shortstat",
            "--no-color",
            "--no-show-signature",
            "--date=format:%Y-%m-%d %H:%M",
            "--format=%h · %an · %ad%n%n%B",
            commit,
            "--",
        ],
    )
    .unwrap_or_else(|error| error.to_string());
    // One blank line at most between the header, message, and stats.
    let mut text = text.trim_end().to_owned();
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    text
}

impl Version {
    /// Blame `path` at `revision` and select the line numbered `line` (from
    /// 1), when given.
    fn load(
        root: &Path,
        revision: Option<&str>,
        path: &str,
        line: Option<usize>,
    ) -> io::Result<Self> {
        let mut command = git::literal_command(root);
        command.args(["blame", "--porcelain", "--no-progress"]);
        if let Some(revision) = revision {
            command.arg(revision);
        }
        command.arg("--").arg(path);
        let output = git::checked(command.output()?)?;
        let (rows, commits) = parse_porcelain(&output);
        if rows.is_empty() {
            return Err(io::Error::other("Nothing to blame: the file is empty"));
        }
        let mut nav = Navigation::default();
        nav.select(line.unwrap_or(1).saturating_sub(1), rows.len());
        let mut highlighter =
            crate::syntax::detect(path, rows.first().map(|row| row.text.as_str()))
                .map(crate::syntax::Highlighter::new);
        let shown = rows
            .iter()
            .map(|row| {
                let text = git::label(&row.text.replace('\t', "    "));
                let tokens = highlighter
                    .as_mut()
                    .map(|highlighter| highlighter.tokens(&text))
                    .unwrap_or_default();
                Shown { text, tokens }
            })
            .collect();
        Ok(Self {
            revision: revision.map(str::to_owned),
            path: path.to_owned(),
            rows,
            shown,
            commits,
            nav,
        })
    }
}

fn parse_porcelain(output: &[u8]) -> (Vec<Row>, HashMap<String, Commit>) {
    let text = String::from_utf8_lossy(output);
    let mut rows = Vec::new();
    let mut commits: HashMap<String, Commit> = HashMap::new();
    let mut current: Option<(String, usize)> = None;
    for line in text.lines() {
        if let Some(content) = line.strip_prefix('\t') {
            if let Some((commit, origin)) = current.take() {
                rows.push(Row {
                    commit,
                    origin,
                    text: content.to_owned(),
                });
            }
            continue;
        }
        let mut fields = line.split(' ');
        let first = fields.next().unwrap_or_default();
        if first.len() == 40 && first.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            let origin = fields
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(1);
            commits.entry(first.to_owned()).or_insert(Commit {
                author: String::new(),
                time: 0,
                summary: String::new(),
                previous: None,
            });
            current = Some((first.to_owned(), origin));
            continue;
        }
        let Some((commit, _)) = &current else {
            continue;
        };
        let Some(entry) = commits.get_mut(commit) else {
            continue;
        };
        let value = line.split_once(' ').map_or("", |(_, value)| value);
        match first {
            "author" => entry.author = value.to_owned(),
            "author-time" => entry.time = value.parse().unwrap_or(0),
            "summary" => entry.summary = value.to_owned(),
            "previous" => {
                entry.previous = value
                    .split_once(' ')
                    .map(|(commit, path)| (commit.to_owned(), path.to_owned()));
            }
            _ => {}
        }
    }
    (rows, commits)
}

/// A commit's date as `YYYY-MM-DD` (UTC).
fn date(time: i64) -> String {
    let days = time.div_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// A stable color per commit, so neighboring commits are told apart.
fn color_for(commit: &str) -> Color {
    const COLORS: [Color; 6] = [
        Color::Cyan,
        Color::Green,
        Color::Magenta,
        Color::Blue,
        Color::LightCyan,
        Color::LightGreen,
    ];
    let index = commit.bytes().take(6).fold(0usize, |acc, byte| {
        acc.wrapping_mul(31).wrapping_add(usize::from(byte))
    });
    COLORS[index % COLORS.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wait for the background read to finish.
    fn settle(blame: &mut Blame) -> Result<(), (String, bool)> {
        while blame.loading.is_some() {
            blame.tick()?;
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Ok(())
    }

    #[test]
    fn parses_porcelain_and_follows_previous_versions() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for args in [
            ["init", "-q", "-b", "main"].as_slice(),
            &["config", "user.name", "Blame Test"],
            &["config", "user.email", "blame@example.invalid"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git::output(root, args).unwrap();
        }
        std::fs::write(root.join("file"), "one\ntwo\n").unwrap();
        git::output(root, ["add", "file"]).unwrap();
        git::commit(root, "first").unwrap();
        std::fs::write(root.join("file"), "one\nTWO\nthree\n").unwrap();
        git::output(root, ["add", "file"]).unwrap();
        git::commit(root, "second").unwrap();
        std::fs::write(root.join("file"), "one\nTWO\nthree\nlocal\n").unwrap();

        let mut blame = Blame::open(root, None, "file");
        settle(&mut blame).unwrap();
        let version = blame.version().unwrap();
        assert_eq!(version.rows.len(), 4);
        assert_eq!(version.rows[3].commit, UNCOMMITTED);
        let second = &version.rows[1].commit;
        assert_eq!(version.commits[second].summary, "second");
        assert_eq!(version.commits[second].author, "Blame Test");
        // Line 2 was "two" before the second commit changed it.
        blame.version_mut().unwrap().nav.select(1, 4);
        blame.step_back().unwrap();
        settle(&mut blame).unwrap();
        let older = blame.version().unwrap();
        assert_eq!(older.rows.len(), 2);
        assert_eq!(older.rows[1].text, "two");
        assert_eq!(older.nav.state.selected(), Some(1));
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(1_700_000_000), "2023-11-14");
    }

    #[test]
    fn a_failed_first_blame_closes_the_view() {
        let temp = tempfile::tempdir().unwrap();
        git::output(temp.path(), ["init", "-q"]).unwrap();
        let mut blame = Blame::open(temp.path(), None, "missing");
        let (_, closed) = settle(&mut blame).unwrap_err();
        assert!(closed);
    }

    #[test]
    fn draws_only_the_rows_on_screen() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        git::output(root, ["init", "-q"]).unwrap();
        let text: String = (0..5000).map(|i| format!("line {i}\n")).collect();
        std::fs::write(root.join("file"), text).unwrap();
        for args in [
            ["config", "user.name", "Blame Test"].as_slice(),
            &["config", "user.email", "blame@example.invalid"],
            &["config", "commit.gpgsign", "false"],
            &["add", "file"],
        ] {
            git::output(root, args).unwrap();
        }
        git::commit(root, "lines").unwrap();
        let mut blame = Blame::open(root, None, "file");
        settle(&mut blame).unwrap();
        blame.version_mut().unwrap().nav.select(4000, 5000);
        let backend = ratatui::backend::TestBackend::new(80, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| blame.draw(frame, frame.area())).unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("line 4000"), "the selected line is shown");
        let top = blame.version().unwrap().nav.state.offset();
        assert!(top <= 4000 && 4000 < top + 30, "offset {top}");
    }
}
