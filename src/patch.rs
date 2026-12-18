use std::{
    io::{self, Write},
    path::Path,
    process::Stdio,
};

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
    text::Line,
    widgets::{List, ListItem},
};

use crate::{Navigation, control, git, typed_character};
use git::{Change, DiffSide};

struct Hunk {
    header: usize,
    end: usize,
    old: i64,
}

pub struct Patch {
    raw: Vec<u8>,
    lines: Vec<(usize, usize)>,
    hunks: Vec<Hunk>,
    nav: Navigation,
    anchor: Option<usize>,
    /// A `/` search: the query and whether it is still being typed.
    /// Enter, `n`, and `N` move the cursor to a matching line.
    search: Option<(String, bool)>,
    /// Where the last frame drew the lines, for the mouse.
    area: Rect,
}

pub enum Action {
    Stay,
    Close,
    Toggle,
    Apply(std::ops::RangeInclusive<usize>),
}

impl Patch {
    pub fn load(root: &Path, change: &Change, side: DiffSide) -> io::Result<Self> {
        Self::from_bytes(git::editable_diff(root, change, side)?)
    }

    pub fn historical(root: &Path, revision: &str, path: &str) -> io::Result<Self> {
        let output = git::literal_command(root)
            .args([
                "show",
                "--format=",
                "--no-color",
                "--no-show-signature",
                "--no-notes",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--no-relative",
                "--unified=3",
                "--inter-hunk-context=0",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--output-indicator-new=+",
                "--output-indicator-old=-",
                "--output-indicator-context= ",
                revision,
                "--",
                path,
            ])
            .output()?;
        Self::from_bytes(git::checked(output)?)
    }

    fn from_bytes(raw: Vec<u8>) -> io::Result<Self> {
        let lines: Vec<_> = raw
            .split_inclusive(|byte| *byte == b'\n')
            .scan(0, |offset, line| {
                let start = *offset;
                *offset += line.len();
                Some((start, *offset))
            })
            .collect();
        let mut hunks: Vec<Hunk> = Vec::new();
        for (index, &(start, end)) in lines.iter().enumerate() {
            if let Some(header) = raw[start..end].strip_prefix(b"@@ -") {
                let old = header
                    .split(|byte| matches!(byte, b',' | b' '))
                    .next()
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .and_then(|text| text.parse().ok())
                    .ok_or_else(|| io::Error::other("Git returned an unsupported diff header"))?;
                if let Some(previous) = hunks.last_mut() {
                    previous.end = index;
                }
                hunks.push(Hunk {
                    header: index,
                    end: lines.len(),
                    old,
                });
            }
        }
        let Some(first) = hunks.first() else {
            return Err(io::Error::other("No text hunks to stage on this side"));
        };
        let mut nav = Navigation::default();
        let first_change = (first.header + 1..first.end)
            .find(|&index| matches!(raw[lines[index].0], b'+' | b'-'))
            .unwrap_or(first.header);
        nav.select(first_change, lines.len());
        Ok(Self {
            raw,
            lines,
            hunks,
            nav,
            anchor: None,
            search: None,
            area: Rect::default(),
        })
    }

    fn line(&self, index: usize) -> &[u8] {
        let (start, end) = self.lines[index];
        &self.raw[start..end]
    }

    /// The search query is being typed, so keys are text.
    pub fn typing(&self) -> bool {
        self.search.as_ref().is_some_and(|(_, typing)| *typing)
    }

    /// Lines containing the query, ignoring case.
    fn matches(&self) -> Vec<usize> {
        let Some((query, _)) = &self.search else {
            return Vec::new();
        };
        let query = query.to_lowercase();
        (0..self.lines.len())
            .filter(|&index| {
                String::from_utf8_lossy(self.line(index))
                    .to_lowercase()
                    .contains(&query)
            })
            .collect()
    }

    /// Move to the next (or previous) matching line, wrapping around;
    /// `here` accepts a match on the current line.
    fn jump_to_match(&mut self, forward: bool, here: bool) {
        let matches = self.matches();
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
            self.nav.select(row, self.lines.len());
        }
    }

    pub fn handle(&mut self, key: KeyEvent) -> Action {
        if let Some((query, typing @ true)) = &mut self.search {
            match key.code {
                KeyCode::Esc => self.search = None,
                KeyCode::Enter if query.is_empty() => self.search = None,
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
        match typed_character(key) {
            Some('/') => {
                self.nav.count = None;
                self.search = Some((String::new(), true));
                return Action::Stay;
            }
            Some(ch @ ('n' | 'N')) if self.search.is_some() => {
                let count = self.nav.count.take().unwrap_or(1).min(1000);
                for _ in 0..count {
                    self.jump_to_match(ch == 'n', false);
                }
                return Action::Stay;
            }
            _ => {}
        }
        if key.code == KeyCode::Esc && self.search.take().is_some() {
            return Action::Stay;
        }
        let selected = self.nav.state.selected().unwrap_or_default();
        if matches!(key.code, KeyCode::Esc) {
            if self.anchor.take().is_none() {
                return Action::Close;
            }
            return Action::Stay;
        }
        if key.code == KeyCode::Tab {
            return Action::Toggle;
        }
        let hunk_step = match (key.code, typed_character(key)) {
            (KeyCode::Left, _) | (_, Some('h' | '[' | '{')) => Some(false),
            (KeyCode::Right, _) | (_, Some('l' | ']' | '}')) => Some(true),
            _ => None,
        };
        if let Some(forward) = hunk_step {
            let count = self.nav.count.take().unwrap_or(1).min(1000);
            for _ in 0..count {
                self.jump_hunk(forward);
            }
            return Action::Stay;
        }
        if control(key, 'u')
            || control(key, 'd')
            || matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
        {
            let up = control(key, 'u') || key.code == KeyCode::PageUp;
            let next = if up {
                selected.saturating_sub(12)
            } else {
                selected.saturating_add(12)
            };
            self.nav.select(next, self.lines.len());
        } else if !self.nav.handle(key, self.lines.len()) {
            match typed_character(key) {
                Some('q') => return Action::Close,
                Some('v') if self.anchor.is_some() => self.anchor = None,
                Some('v') => self.anchor = Some(selected),
                Some(' ') => {
                    let start = self.anchor.unwrap_or(selected);
                    return Action::Apply(start.min(selected)..=start.max(selected));
                }
                Some('a') => {
                    if let Some(hunk) = self
                        .hunks
                        .iter()
                        .find(|hunk| (hunk.header..hunk.end).contains(&selected))
                    {
                        return Action::Apply(hunk.header..=hunk.end - 1);
                    }
                }
                _ => {}
            }
        }
        Action::Stay
    }

    /// Move to the first changed line of the next or previous hunk,
    /// like LazyGit's ←/→ in the staging view. Stays put at either end.
    fn jump_hunk(&mut self, forward: bool) {
        let selected = self.nav.state.selected().unwrap_or_default();
        let current = self
            .hunks
            .iter()
            .position(|hunk| (hunk.header..hunk.end).contains(&selected));
        let target = match (current, forward) {
            (Some(index), true) => index + 1,
            (Some(0) | None, false) => return,
            (Some(index), false) => index - 1,
            (None, true) => self
                .hunks
                .iter()
                .position(|hunk| hunk.header > selected)
                .unwrap_or(self.hunks.len()),
        };
        let Some(hunk) = self.hunks.get(target) else {
            return;
        };
        let line = (hunk.header + 1..hunk.end)
            .find(|&line| {
                let (start, _) = self.lines[line];
                matches!(self.raw.get(start), Some(b'+' | b'-'))
            })
            .unwrap_or(hunk.header);
        self.nav.select(line, self.lines.len());
    }

    /// The wheel moves the cursor and a click puts it on a line.
    pub fn mouse(&mut self, event: crossterm::event::MouseEvent) {
        crate::list_mouse(&mut self.nav, self.area, self.lines.len(), event);
    }

    pub fn selected_patch(&self, range: std::ops::RangeInclusive<usize>) -> io::Result<Vec<u8>> {
        let first = &self.hunks[0];
        let mut patch = Vec::new();
        let deletion =
            (0..first.header).any(|index| self.line(index).starts_with(b"deleted file mode "));
        let selected_hunks: Vec<_> = self
            .hunks
            .iter()
            .filter(|hunk| {
                (hunk.header + 1..hunk.end).any(|index| {
                    range.contains(&index) && matches!(self.line(index)[0], b'+' | b'-')
                })
            })
            .collect();
        if selected_hunks.is_empty() {
            return Err(io::Error::other(
                "Select a changed line or use a to apply the hunk",
            ));
        }
        let whole_deletion = deletion
            && self.hunks.iter().all(|hunk| {
                (hunk.header + 1..hunk.end)
                    .all(|index| self.line(index)[0] != b'-' || range.contains(&index))
            });
        for index in 0..first.header {
            let line = self.line(index);
            if line.starts_with(b"old mode ") || line.starts_with(b"new mode ") {
                continue;
            }
            if deletion && !whole_deletion {
                if line.starts_with(b"deleted file mode ") || line.starts_with(b"index ") {
                    continue;
                }
                if line.starts_with(b"+++ /dev/null") {
                    // Modifying only part of a deleted file leaves an index entry.
                    let old = (0..index)
                        .find_map(|index| self.line(index).strip_prefix(b"--- "))
                        .ok_or_else(|| {
                            io::Error::other("Git returned a deletion without a source path")
                        })?;
                    patch.extend_from_slice(b"+++ ");
                    patch.extend_from_slice(old);
                    continue;
                }
            }
            patch.extend_from_slice(line);
        }
        let mut delta = 0i64;
        for hunk in selected_hunks {
            let mut body = Vec::new();
            let (mut old_count, mut new_count) = (0i64, 0i64);
            let mut included = false;
            for index in hunk.header + 1..hunk.end {
                let line = self.line(index);
                let selected = range.contains(&index);
                match line[0] {
                    b'+' if selected => {
                        new_count += 1;
                        included = true;
                        body.extend_from_slice(line);
                    }
                    b'+' => included = false,
                    b'-' if selected => {
                        old_count += 1;
                        included = true;
                        body.extend_from_slice(line);
                    }
                    b'-' | b' ' => {
                        old_count += 1;
                        new_count += 1;
                        included = true;
                        body.push(b' ');
                        body.extend_from_slice(&line[1..]);
                    }
                    b'\\' if included => body.extend_from_slice(line),
                    _ => {}
                }
            }
            let new_start =
                hunk.old + delta + i64::from(old_count == 0) - i64::from(new_count == 0);
            writeln!(
                patch,
                "@@ -{},{} +{},{} @@",
                hunk.old, old_count, new_start, new_count
            )?;
            patch.extend_from_slice(&body);
            delta += new_count - old_count;
        }
        Ok(patch)
    }

    pub fn apply(
        &self,
        root: &Path,
        change: &Change,
        side: DiffSide,
        range: std::ops::RangeInclusive<usize>,
    ) -> io::Result<()> {
        if self.raw != git::editable_diff(root, change, side)? {
            return Err(io::Error::other(
                "Diff changed on disk; reopen it before staging",
            ));
        }
        let patch = self.selected_patch(range)?;
        apply_bytes(root, &patch, false, false)
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, side: DiffSide, historical: bool) {
        let [body, footer] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
        let selected = self.nav.state.selected().unwrap_or_default();
        let range = self
            .anchor
            .map(|anchor| anchor.min(selected)..=anchor.max(selected));
        let query = self
            .search
            .as_ref()
            .map(|(query, _)| query.to_lowercase())
            .filter(|query| !query.is_empty());
        let rows: Vec<_> = (0..self.lines.len())
            .map(|index| {
                let bytes = self.line(index);
                let color = match bytes[0] {
                    b'+' => Color::Green,
                    b'-' => Color::Red,
                    b'@' => Color::Cyan,
                    _ => Color::Reset,
                };
                let style = if range.as_ref().is_some_and(|range| range.contains(&index)) {
                    Style::new().fg(color).bg(Color::DarkGray)
                } else {
                    Style::new().fg(color)
                };
                let text = String::from_utf8_lossy(bytes);
                let line = Line::styled(
                    git::label(&text.trim_end_matches('\n').replace('\t', "    ")),
                    style,
                );
                ListItem::new(match &query {
                    Some(query) => git::highlight(line, query),
                    None => line,
                })
            })
            .collect();
        let title = match (historical, side) {
            (true, _) => "Historical patch · commit file",
            (_, DiffSide::Unstaged) => "Stage patch · worktree changes",
            (_, DiffSide::Staged) => "Unstage patch · reverse index changes",
        };
        let title = match &self.search {
            Some((query, true)) => format!("{title} · /{query}▏ · Enter jump · Esc cancel"),
            Some((query, false)) => {
                let matches = self.matches();
                match matches.iter().position(|&row| row == selected) {
                    Some(index) => format!(
                        "{title} · /{query} · match {}/{} · n/N · Esc clear",
                        index + 1,
                        matches.len()
                    ),
                    None if matches.is_empty() => format!("{title} · /{query} · no matches"),
                    None => format!(
                        "{title} · /{query} · {} matches · n/N · Esc clear",
                        matches.len()
                    ),
                }
            }
            None => title.to_owned(),
        };
        self.nav.set_page(body.height);
        self.area = body;
        frame.render_stateful_widget(
            List::new(rows)
                .block(crate::theme::get().block(true).title(title))
                .highlight_symbol("› ")
                .highlight_style(crate::theme::get().selected_line),
            body,
            &mut self.nav.state,
        );
        let guide = if historical {
            " j/k move · ←/→ hunk · v select range · Space choose action for selection · a choose action for hunk · / search · Esc back"
        } else {
            " j/k move · ←/→ hunk · v select range · Space apply selection · a apply hunk · Tab switch side · / search · Esc back"
        };
        frame.render_widget(Line::from(guide), footer);
    }
}

pub fn apply_bytes(root: &Path, patch: &[u8], worktree: bool, reverse: bool) -> io::Result<()> {
    let mut command = git::command(root);
    command.args(["apply", "--whitespace=nowarn"]);
    command.arg(if worktree { "--index" } else { "--cached" });
    if reverse {
        command.arg("--reverse");
    }
    let mut child = command
        .arg("--")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let written = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("Git patch input is unavailable"))
        .and_then(|mut stdin| stdin.write_all(patch));
    git::checked(child.wait_with_output()?)?;
    written
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn search_moves_to_matching_lines_with_counts_and_wraps() {
        use crossterm::event::KeyModifiers;
        let raw = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,4 +1,4 @@\n one\n-Alpha old\n+alpha new\n keep\n two alpha\n".to_vec();
        let mut patch = Patch::from_bytes(raw).unwrap();
        let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
        let press = |patch: &mut Patch, keys: &str| {
            for ch in keys.chars() {
                patch.handle(key(ch));
            }
        };
        let selected = |patch: &Patch| patch.nav.state.selected().unwrap();
        patch.nav.select(0, patch.lines.len());
        press(&mut patch, "/ALPHA");
        assert!(patch.typing());
        // Typing `n` is text, not a jump.
        assert_eq!(selected(&patch), 0);
        patch.handle(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!patch.typing());
        assert_eq!(selected(&patch), 5);
        press(&mut patch, "n");
        assert_eq!(selected(&patch), 6);
        press(&mut patch, "2n");
        assert_eq!(selected(&patch), 5, "wraps around");
        press(&mut patch, "N");
        assert_eq!(selected(&patch), 8);
        // Esc clears the search before it would close the patch.
        assert!(matches!(
            patch.handle(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Action::Stay
        ));
        assert!(patch.search.is_none());
    }

    fn fixture() -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for args in [
            ["init", "-b", "main"].as_slice(),
            &["config", "user.name", "Patch Test"],
            &["config", "user.email", "patch@example.invalid"],
            &["config", "commit.gpgsign", "false"],
            &["config", "core.hooksPath", ".git/hooks"],
        ] {
            git::output(root, args).unwrap();
        }
        temp
    }

    fn find_line(patch: &Patch, prefix: &[u8]) -> usize {
        (0..patch.lines.len())
            .find(|&index| patch.line(index) == prefix)
            .unwrap()
    }

    #[test]
    fn stage_and_unstage_one_line_without_changing_neighboring_lines() {
        let temp = fixture();
        let root = temp.path();
        fs::write(root.join("file name"), "old first\nmiddle\nold last\n").unwrap();
        git::output(root, ["add", "file name"]).unwrap();
        git::commit(root, "initial").unwrap();
        fs::write(root.join("file name"), "new first\nmiddle\nnew last\n").unwrap();
        let status = git::status(root, true).unwrap();
        let file = &status.changes[0];
        let patch = Patch::load(root, file, DiffSide::Unstaged).unwrap();
        let start = find_line(&patch, b"-old first\n");
        let end = find_line(&patch, b"+new first\n");
        patch
            .apply(root, file, DiffSide::Unstaged, start..=end)
            .unwrap();
        assert_eq!(
            git::text(root, ["show", ":file name"]).unwrap(),
            "new first\nmiddle\nold last"
        );
        let status = git::status(root, true).unwrap();
        let file = &status.changes[0];
        let patch = Patch::load(root, file, DiffSide::Staged).unwrap();
        let start = find_line(&patch, b"-new first\n");
        let end = find_line(&patch, b"+old first\n");
        patch
            .apply(root, file, DiffSide::Staged, start..=end)
            .unwrap();
        assert_eq!(
            git::text(root, ["show", ":file name"]).unwrap(),
            "old first\nmiddle\nold last"
        );
        assert_eq!(
            fs::read_to_string(root.join("file name")).unwrap(),
            "new first\nmiddle\nnew last\n"
        );
    }

    #[test]
    fn handles_partial_add_and_delete_and_refuses_a_stale_patch() {
        let temp = fixture();
        let root = temp.path();
        fs::write(root.join("new"), "keep staged\nleave out\n").unwrap();
        let status = git::status(root, true).unwrap();
        let file = &status.changes[0];
        let patch = Patch::load(root, file, DiffSide::Unstaged).unwrap();
        let start = find_line(&patch, b"+keep staged\n");
        fs::write(root.join("new"), "keep staged\nleave out\nextra\n").unwrap();
        assert!(
            patch
                .apply(root, file, DiffSide::Unstaged, start..=start)
                .is_err()
        );
        let patch = Patch::load(root, file, DiffSide::Unstaged).unwrap();
        let start = find_line(&patch, b"+keep staged\n");
        patch
            .apply(root, file, DiffSide::Unstaged, start..=start)
            .unwrap();
        assert_eq!(git::text(root, ["show", ":new"]).unwrap(), "keep staged");

        git::output(root, ["add", "new"]).unwrap();
        git::commit(root, "added").unwrap();
        fs::remove_file(root.join("new")).unwrap();
        let status = git::status(root, true).unwrap();
        let file = &status.changes[0];
        let patch = Patch::load(root, file, DiffSide::Unstaged).unwrap();
        let start = find_line(&patch, b"-leave out\n");
        patch
            .apply(root, file, DiffSide::Unstaged, start..=start)
            .unwrap();
        assert_eq!(
            git::text(root, ["show", ":new"]).unwrap(),
            "keep staged\nextra"
        );
        assert!(!root.join("new").exists());
    }

    #[test]
    fn unstages_part_of_a_staged_new_file() {
        let temp = fixture();
        let root = temp.path();
        fs::write(root.join("added"), "first\nsecond\n").unwrap();
        git::output(root, ["add", "added"]).unwrap();
        let status = git::status(root, true).unwrap();
        let file = &status.changes[0];
        let patch = Patch::load(root, file, DiffSide::Staged).unwrap();
        let line = (0..patch.lines.len())
            .find(|&index| patch.line(index)[1..] == *b"second\n")
            .unwrap();
        patch
            .apply(root, file, DiffSide::Staged, line..=line)
            .unwrap();
        assert_eq!(git::text(root, ["show", ":added"]).unwrap(), "first");
        assert_eq!(
            fs::read_to_string(root.join("added")).unwrap(),
            "first\nsecond\n"
        );
    }
}
