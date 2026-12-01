use std::{
    io::{self, Write},
    path::Path,
    process::Stdio,
};

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Block, List, ListItem},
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
        })
    }

    fn line(&self, index: usize) -> &[u8] {
        let (start, end) = self.lines[index];
        &self.raw[start..end]
    }

    pub fn handle(&mut self, key: KeyEvent) -> Action {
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
                ListItem::new(Line::styled(
                    git::label(&text.trim_end_matches('\n').replace('\t', "    ")),
                    style,
                ))
            })
            .collect();
        let title = match (historical, side) {
            (true, _) => "Historical patch · commit file",
            (_, DiffSide::Unstaged) => "Stage patch · worktree changes",
            (_, DiffSide::Staged) => "Unstage patch · reverse index changes",
        };
        frame.render_stateful_widget(
            List::new(rows)
                .block(Block::bordered().title(title))
                .highlight_symbol("› ")
                .highlight_style(Style::new().add_modifier(Modifier::REVERSED)),
            body,
            &mut self.nav.state,
        );
        let guide = if historical {
            " j/k move · v select range · Space choose action for selection · a choose action for hunk · Esc back"
        } else {
            " j/k move · v select range · Space apply selection · a apply hunk · Tab switch side · Esc back"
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
}
