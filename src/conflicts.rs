use std::{
    fs,
    io::{self, Write},
    ops::Range,
    path::{Path, PathBuf},
};

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    widgets::{Block, Paragraph},
};

use crate::{Navigation, git, typed_character};

#[derive(Clone, Copy)]
enum Choice {
    Current,
    Incoming,
    Both,
}

struct Hunk {
    marked: Range<usize>,
    current: Range<usize>,
    incoming: Range<usize>,
    choice: Option<Choice>,
}

pub struct Conflict {
    pub path: PathBuf,
    original: Vec<u8>,
    index_entries: Vec<u8>,
    hunks: Vec<Hunk>,
    nav: Navigation,
    offset: u16,
}

pub enum Action {
    Stay,
    Close,
    Save,
}

impl Conflict {
    pub fn load(root: &Path, path: &Path) -> io::Result<Self> {
        let target = worktree_file(root, path)?;
        let index_entries = index_entries(root, path)?;
        if index_entries.is_empty() {
            return Err(io::Error::other("The file is no longer unmerged"));
        }
        let attributes = git::checked(
            git::literal_command(root)
                .args(["check-attr", "-z", "conflict-marker-size", "--"])
                .arg(path)
                .output()?,
        )?;
        let width = attributes
            .split(|&byte| byte == 0)
            .nth(2)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|&width| width > 0)
            .unwrap_or(7);
        let original = fs::read(target)?;
        let hunks = parse_hunks(&original, width)?;
        if hunks.is_empty() {
            return Err(io::Error::other(
                "No inline conflicts remain; stage the file after reviewing it",
            ));
        }
        let mut nav = Navigation::default();
        nav.select(0, hunks.len());
        Ok(Self {
            path: path.to_owned(),
            original,
            index_entries,
            hunks,
            nav,
            offset: 0,
        })
    }

    fn resolved_contents(&self) -> io::Result<Vec<u8>> {
        let mut output = Vec::with_capacity(self.original.len());
        let mut previous = 0;
        for hunk in &self.hunks {
            let choice = hunk
                .choice
                .ok_or_else(|| io::Error::other("Choose a resolution for every conflict first"))?;
            output.extend_from_slice(&self.original[previous..hunk.marked.start]);
            if matches!(choice, Choice::Current | Choice::Both) {
                output.extend_from_slice(&self.original[hunk.current.clone()]);
            }
            if matches!(choice, Choice::Incoming | Choice::Both) {
                output.extend_from_slice(&self.original[hunk.incoming.clone()]);
            }
            previous = hunk.marked.end;
        }
        output.extend_from_slice(&self.original[previous..]);
        Ok(output)
    }

    /// Write the chosen resolution, returning the conflicted bytes it
    /// replaced and the bytes written, so the resolution can be undone.
    pub fn save(&self, root: &Path) -> io::Result<(Vec<u8>, Vec<u8>)> {
        let resolution = self.resolved_contents()?;
        let target = worktree_file(root, &self.path)?;
        let directory = target
            .parent()
            .ok_or_else(|| io::Error::other("No parent directory"))?;
        let mut temp = tempfile::NamedTempFile::new_in(directory)?;
        temp.write_all(&resolution)?;
        let metadata = fs::symlink_metadata(&target)?;
        if !metadata.is_file()
            || fs::read(&target)? != self.original
            || index_entries(root, &self.path)? != self.index_entries
        {
            return Err(io::Error::other(
                "The file or its Git conflict changed on disk; reopen it",
            ));
        }
        temp.as_file().set_permissions(metadata.permissions())?;
        temp.persist(target).map_err(|error| error.error)?;
        Ok((self.original.clone(), resolution))
    }

    /// The wheel scrolls both sides of the conflict.
    pub fn scroll(&mut self, lines: i16) {
        self.offset = self.offset.saturating_add_signed(lines);
    }

    pub fn handle(&mut self, key: KeyEvent) -> Action {
        match key.code {
            KeyCode::Esc => return Action::Close,
            KeyCode::Enter => return Action::Save,
            KeyCode::PageUp => self.offset = self.offset.saturating_sub(12),
            KeyCode::PageDown => self.offset = self.offset.saturating_add(12),
            _ => {
                let choice = match typed_character(key) {
                    Some('o') => Some(Choice::Current),
                    Some('t') => Some(Choice::Incoming),
                    Some('b') => Some(Choice::Both),
                    Some('u') => None,
                    _ => {
                        if self.nav.handle(key, self.hunks.len()) {
                            self.offset = 0;
                        }
                        return Action::Stay;
                    }
                };
                let index = self.nav.state.selected().unwrap_or_default();
                self.hunks[index].choice = choice;
            }
        }
        Action::Stay
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let index = self.nav.state.selected().unwrap_or_default();
        let hunk = &self.hunks[index];
        let resolved = self
            .hunks
            .iter()
            .filter(|hunk| hunk.choice.is_some())
            .count();
        let [title, body, guide] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(area);
        let [current, incoming] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)]).areas(body);
        let choice = match hunk.choice {
            None => "undecided",
            Some(Choice::Current) => "current",
            Some(Choice::Incoming) => "incoming",
            Some(Choice::Both) => "both",
        };
        frame.render_widget(
            Paragraph::new(format!(
                " Resolve {} · hunk {}/{} · {choice} · {resolved} chosen",
                git::label(&self.path.to_string_lossy()),
                index + 1,
                self.hunks.len(),
            )),
            title,
        );
        let max_lines = [&hunk.current, &hunk.incoming]
            .into_iter()
            .map(|range| {
                self.original[range.clone()]
                    .split_inclusive(|&byte| byte == b'\n')
                    .count()
            })
            .max()
            .unwrap_or_default();
        let max_offset = max_lines.saturating_sub(usize::from(body.height.saturating_sub(2)));
        self.offset = self
            .offset
            .min(u16::try_from(max_offset).unwrap_or(u16::MAX));
        for (area, title, range) in [
            (current, " Current (ours) ", &hunk.current),
            (incoming, " Incoming (theirs) ", &hunk.incoming),
        ] {
            let text = String::from_utf8_lossy(&self.original[range.clone()]);
            let text = text.lines().map(git::label).collect::<Vec<_>>().join("\n");
            frame.render_widget(
                Paragraph::new(text)
                    .scroll((self.offset, 0))
                    .block(Block::bordered().title(title)),
                area,
            );
        }
        frame.render_widget(
            Paragraph::new(" j/k hunk · o current · t incoming · b both · u clear choice · Enter save · Esc cancel"),
            guide,
        );
    }
}

/// Put a saved resolution back into conflict: restore the unmerged index
/// entries if the file was staged since, then the conflicted bytes. Refuses
/// when the file changed after it was resolved.
pub fn undo_resolution(
    root: &Path,
    path: &Path,
    original: &[u8],
    resolution: &[u8],
) -> io::Result<()> {
    let target = worktree_file(root, path)?;
    if fs::read(&target)? != resolution {
        return Err(io::Error::other(
            "The file changed after it was resolved; nothing undone",
        ));
    }
    if index_entries(root, path)?.is_empty() {
        git::checked(
            git::literal_command(root)
                .args(["update-index", "--unresolve", "--"])
                .arg(path)
                .output()?,
        )?;
        if index_entries(root, path)?.is_empty() {
            return Err(io::Error::other(
                "Git no longer records this conflict; nothing undone",
            ));
        }
    }
    let directory = target
        .parent()
        .ok_or_else(|| io::Error::other("No parent directory"))?;
    let mut temp = tempfile::NamedTempFile::new_in(directory)?;
    temp.write_all(original)?;
    temp.as_file()
        .set_permissions(fs::symlink_metadata(&target)?.permissions())?;
    temp.persist(target).map_err(|error| error.error)?;
    Ok(())
}

fn index_entries(root: &Path, path: &Path) -> io::Result<Vec<u8>> {
    git::checked(
        git::literal_command(root)
            .args(["ls-files", "--unmerged", "-z", "--"])
            .arg(path)
            .output()?,
    )
}

fn worktree_file(root: &Path, path: &Path) -> io::Result<PathBuf> {
    let path = root.join(path);
    if !fs::symlink_metadata(&path)?.is_file() {
        return Err(io::Error::other(
            "Inline conflict resolution requires a regular working-tree file",
        ));
    }
    let path = path.canonicalize()?;
    if !path.starts_with(root) {
        return Err(io::Error::other(
            "Conflict path is outside the working tree",
        ));
    }
    Ok(path)
}

fn parse_hunks(bytes: &[u8], width: usize) -> io::Result<Vec<Hunk>> {
    struct Open {
        start: usize,
        current_start: usize,
        current_end: Option<usize>,
        incoming_start: Option<usize>,
    }
    let invalid =
        || io::Error::other("Incomplete or nested conflict markers; use an external merge tool");
    let mut hunks = Vec::new();
    let mut open: Option<Open> = None;
    let mut end = 0;
    for line in bytes.split_inclusive(|&byte| byte == b'\n') {
        let start = end;
        end += line.len();
        let content = line.strip_suffix(b"\n").unwrap_or(line);
        let content = content.strip_suffix(b"\r").unwrap_or(content);
        let Some((&marker, _)) = content.split_first() else {
            continue;
        };
        if !matches!(marker, b'<' | b'|' | b'=' | b'>') {
            continue;
        }
        let repeat = content.iter().take_while(|&&byte| byte == marker).count();
        let rest = &content[repeat..];
        if repeat != width || (!rest.is_empty() && (marker == b'=' || !rest.starts_with(b" "))) {
            continue;
        }
        match (marker, &mut open) {
            (b'<', None) => {
                open = Some(Open {
                    start,
                    current_start: end,
                    current_end: None,
                    incoming_start: None,
                })
            }
            (b'|', Some(hunk)) if hunk.current_end.is_none() => hunk.current_end = Some(start),
            (b'=', Some(hunk)) if hunk.incoming_start.is_none() => {
                hunk.current_end.get_or_insert(start);
                hunk.incoming_start = Some(end);
            }
            (b'>', Some(hunk)) if hunk.incoming_start.is_some() => {
                hunks.push(Hunk {
                    marked: hunk.start..end,
                    current: hunk.current_start..hunk.current_end.ok_or_else(invalid)?,
                    incoming: hunk.incoming_start.ok_or_else(invalid)?..start,
                    choice: None,
                });
                open = None;
            }
            (_, Some(_)) => return Err(invalid()),
            (_, None) => {}
        }
    }
    if open.is_some() {
        return Err(invalid());
    }
    Ok(hunks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_diff3_without_rewriting_unrelated_bytes() {
        let original = b"start\r\n<<<<<<<<< HEAD\r\ncurrent\r\n||||||||| base\r\nancestor\r\n=========\r\nincoming\r\n>>>>>>>>> other\r\nend";
        let mut hunks = parse_hunks(original, 9).unwrap();
        assert_eq!(hunks.len(), 1);
        assert_eq!(&original[hunks[0].current.clone()], b"current\r\n");
        assert_eq!(&original[hunks[0].incoming.clone()], b"incoming\r\n");
        hunks[0].choice = Some(Choice::Both);
        let conflict = Conflict {
            path: PathBuf::from("file"),
            original: original.to_vec(),
            index_entries: Vec::new(),
            hunks,
            nav: Navigation::default(),
            offset: 0,
        };
        assert_eq!(
            conflict.resolved_contents().unwrap(),
            b"start\r\ncurrent\r\nincoming\r\nend",
        );
        assert!(parse_hunks(b"<<<<<<< HEAD\ncurrent\n=======\nincoming\n", 7).is_err());
    }
}
