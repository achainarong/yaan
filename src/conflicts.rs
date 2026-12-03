//! The merge conflict editor: a small Vim-like editor built into yaan, in
//! the spirit of git-conflict.nvim. The file is shown as it is on disk,
//! markers included, with the current, base, and incoming sections tinted.
//! Move with Vim motions, search with `/`, jump between conflicts
//! with `]`/`[`, resolve the one under the cursor with `co`/`ct`/`cb`/
//! `c0`/`cB`, edit freely in insert mode, and write with `:w`.

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    rc::Rc,
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::UnicodeWidthChar;

use crate::{git, typed_character};

/// Columns a tab takes on screen.
const TAB_WIDTH: usize = 4;

const CURRENT_BG: Color = Color::Rgb(0x1d, 0x3b, 0x2a);
const CURRENT_MARKER_BG: Color = Color::Rgb(0x2b, 0x5a, 0x3e);
const BASE_BG: Color = Color::Rgb(0x3a, 0x33, 0x1c);
const BASE_MARKER_BG: Color = Color::Rgb(0x55, 0x4a, 0x25);
const INCOMING_BG: Color = Color::Rgb(0x1c, 0x2f, 0x4d);
const INCOMING_MARKER_BG: Color = Color::Rgb(0x2a, 0x45, 0x70);
const CURSOR_LINE_BG: Color = Color::Rgb(0x2c, 0x2c, 0x34);
const VISUAL_BG: Color = Color::Rgb(0x4a, 0x2d, 0x5c);

/// One conflict in the buffer, by line index.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Block {
    /// The `<<<<<<<` line.
    start: usize,
    /// The `|||||||` line of diff3/zdiff3 markers.
    base: Option<usize>,
    /// The `=======` line.
    divider: usize,
    /// The `>>>>>>>` line.
    end: usize,
    current_label: String,
    incoming_label: String,
}

impl Block {
    fn current(&self) -> std::ops::Range<usize> {
        self.start + 1..self.base.unwrap_or(self.divider)
    }

    fn base_lines(&self) -> Option<std::ops::Range<usize>> {
        self.base.map(|base| base + 1..self.divider)
    }

    fn incoming(&self) -> std::ops::Range<usize> {
        self.divider + 1..self.end
    }
}

/// What a line is, for its colors.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Text,
    StartMarker,
    BaseMarker,
    Divider,
    EndMarker,
    Current,
    Base,
    Incoming,
}

#[derive(Clone, PartialEq, Eq)]
enum Mode {
    Normal,
    Insert,
    /// `V`: whole lines from `anchor` to the cursor.
    Visual {
        anchor: usize,
    },
    /// `:` command line.
    Command(String),
    /// `/` (forward) or `?` (backward) search being typed.
    Search {
        query: String,
        forward: bool,
    },
}

/// The syntax colors of the buffer's first rows, kept between frames.
#[derive(Default)]
struct SyntaxCache {
    language: Option<&'static crate::syntax::Language>,
    rows: Vec<SyntaxRow>,
}

struct SyntaxRow {
    /// The line and role the colors were made for.
    hash: u64,
    role: Role,
    tokens: Vec<(std::ops::Range<usize>, crate::syntax::Token)>,
    /// The highlighter's state after the row.
    after: crate::syntax::State,
    /// The state before the current conflict side, after the row.
    side: crate::syntax::State,
}

fn line_hash(line: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    line.hash(&mut hasher);
    hasher.finish()
}

#[derive(Clone)]
struct Snapshot {
    /// Lines are shared with the buffer, so a step costs a pointer per line.
    lines: Vec<Rc<str>>,
    row: usize,
    col: usize,
}

pub enum Action {
    Stay,
    Close,
    /// `:w` (`close: false`) or `:wq`/`:x`/`ZZ` (`close: true`).
    Write {
        close: bool,
    },
    /// `:edit`: open the file in the configured editor.
    Edit,
    /// `:mergetool`: run `git mergetool` on the file.
    MergeTool,
    /// `}`/`{`: the next (`true`) or previous conflicted file.
    Step(bool),
    /// `:help`: the editor's keys.
    Help,
}

/// What a save wrote.
pub struct Saved {
    pub original: Vec<u8>,
    pub written: Vec<u8>,
    /// Conflicts still marked in the file.
    pub remaining: usize,
}

pub struct Conflict {
    pub path: PathBuf,
    lines: Vec<Rc<str>>,
    /// Every line ended with `\r\n`; kept on save. With mixed endings the
    /// `\r`s stay in the lines (shown as `^M`, as Vim does) instead.
    crlf: bool,
    /// The file ended with a newline.
    final_newline: bool,
    /// What the file holds on disk (as loaded or last written).
    saved: Vec<u8>,
    index_entries: Vec<u8>,
    width: usize,
    blocks: Vec<Block>,
    roles: Vec<Role>,
    row: usize,
    /// Character index in the row.
    col: usize,
    /// Column the cursor wants on vertical moves (Vim's curswant).
    want: usize,
    top: usize,
    left: usize,
    height: usize,
    text_width: usize,
    mode: Mode,
    count: Option<usize>,
    /// The first key of a two-key command (`g`, `d`, `y`, `c`, `]`, `[`,
    /// `Z`, `z`).
    pending: Option<char>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// Lines yanked or deleted by `yy`, `dd`, or `V`.
    register: Vec<Rc<str>>,
    syntax: SyntaxCache,
    search: Option<(String, bool)>,
    /// Show search matches (`:noh` hides them until the next search).
    highlight: bool,
    pub notice: Option<String>,
    /// What is being resolved and how far along, such as
    /// `Merge branch 'feature' · 3 conflicted files left`; set by the
    /// repository view.
    pub context: Option<String>,
}

impl Conflict {
    pub fn load(root: &Path, path: &Path) -> io::Result<Self> {
        let target = worktree_file(root, path)?;
        let index_entries = index_entries(root, path)?;
        if index_entries.is_empty() {
            return Err(io::Error::other("The file is no longer unmerged"));
        }
        let original = fs::read(target)?;
        let width = marker_width(root, path)?;
        let conflict = Self::new(path.to_owned(), original, index_entries, width)?;
        if conflict.blocks.is_empty() {
            return Err(io::Error::other(
                "No conflict markers remain; stage the file after reviewing it",
            ));
        }
        Ok(conflict)
    }

    fn new(
        path: PathBuf,
        original: Vec<u8>,
        index_entries: Vec<u8>,
        width: usize,
    ) -> io::Result<Self> {
        let text = String::from_utf8(original.clone())
            .map_err(|_| io::Error::other("Not UTF-8 text; resolve it with :edit or :mergetool"))?;
        let newlines = text.matches('\n').count();
        let crlf = newlines > 0 && text.matches("\r\n").count() == newlines;
        let final_newline = text.ends_with('\n');
        let body = text.strip_suffix('\n').unwrap_or(&text);
        let lines: Vec<Rc<str>> = body
            .split('\n')
            .map(|line| {
                if crlf {
                    Rc::from(line.strip_suffix('\r').unwrap_or(line))
                } else {
                    Rc::from(line)
                }
            })
            .collect();
        let mut conflict = Self {
            path,
            lines,
            crlf,
            final_newline,
            saved: original,
            index_entries,
            width,
            blocks: Vec::new(),
            roles: Vec::new(),
            row: 0,
            col: 0,
            want: 0,
            top: 0,
            left: 0,
            height: 20,
            text_width: 80,
            mode: Mode::Normal,
            count: None,
            pending: None,
            undo: Vec::new(),
            redo: Vec::new(),
            register: Vec::new(),
            syntax: SyntaxCache::default(),
            search: None,
            highlight: true,
            notice: None,
            context: None,
        };
        conflict.reindex();
        if let Some(first) = conflict.blocks.first() {
            conflict.row = first.start;
            conflict.center();
        }
        Ok(conflict)
    }

    fn contents(&self) -> Vec<u8> {
        let eol = if self.crlf { "\r\n" } else { "\n" };
        let mut text = self.lines.join(eol);
        if self.final_newline {
            text.push_str(eol);
        }
        text.into_bytes()
    }

    /// Whether the buffer differs from the file on disk.
    pub fn dirty(&self) -> bool {
        // Compare in place: this runs on every frame for the `[+]` mark.
        let eol: &[u8] = if self.crlf { b"\r\n" } else { b"\n" };
        let mut rest = self.saved.as_slice();
        for (index, line) in self.lines.iter().enumerate() {
            if index > 0 {
                let Some(after) = rest.strip_prefix(eol) else {
                    return true;
                };
                rest = after;
            }
            let Some(after) = rest.strip_prefix(line.as_bytes()) else {
                return true;
            };
            rest = after;
        }
        if self.final_newline {
            let Some(after) = rest.strip_prefix(eol) else {
                return true;
            };
            rest = after;
        }
        !rest.is_empty()
    }

    /// Write the buffer, returning what the file held before so the save
    /// can be undone.
    pub fn save(&mut self, root: &Path) -> io::Result<Saved> {
        let written = self.contents();
        let target = worktree_file(root, &self.path)?;
        let directory = target
            .parent()
            .ok_or_else(|| io::Error::other("No parent directory"))?;
        let metadata = fs::symlink_metadata(&target)?;
        if !metadata.is_file()
            || fs::read(&target)? != self.saved
            || index_entries(root, &self.path)? != self.index_entries
        {
            return Err(io::Error::other(
                "The file or its Git conflict changed on disk; reopen it",
            ));
        }
        let mut temp = tempfile::NamedTempFile::new_in(directory)?;
        temp.write_all(&written)?;
        temp.as_file().set_permissions(metadata.permissions())?;
        temp.persist(target).map_err(|error| error.error)?;
        let original = std::mem::replace(&mut self.saved, written.clone());
        Ok(Saved {
            original,
            written,
            remaining: self.blocks.len(),
        })
    }

    /// The wheel scrolls the view, keeping the cursor on screen.
    pub fn scroll(&mut self, lines: i16) {
        let last = self.lines.len().saturating_sub(1);
        self.top = self.top.saturating_add_signed(isize::from(lines)).min(last);
        if self.row < self.top {
            self.row = self.top;
        } else if self.row >= self.top + self.height {
            self.row = self.top + self.height - 1;
        }
        self.clamp_col();
    }

    // ---- Conflicts --------------------------------------------------

    /// Find the conflict blocks and each line's role again after a change.
    fn reindex(&mut self) {
        let mut blocks = Vec::new();
        let mut roles = vec![Role::Text; self.lines.len()];
        let mut open: Option<(usize, String, Option<usize>, Option<usize>)> = None;
        for (index, line) in self.lines.iter().enumerate() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let Some(marker) = line.chars().next() else {
                continue;
            };
            if !matches!(marker, '<' | '|' | '=' | '>') {
                continue;
            }
            let repeat = line.chars().take_while(|&ch| ch == marker).count();
            let rest = &line[repeat..];
            if repeat != self.width
                || (!rest.is_empty() && (marker == '=' || !rest.starts_with(' ')))
            {
                continue;
            }
            let label = rest.trim().to_owned();
            match (marker, &mut open) {
                ('<', None) => open = Some((index, label, None, None)),
                ('<', Some(_)) => open = Some((index, label, None, None)),
                ('|', Some((_, _, base @ None, None))) => *base = Some(index),
                ('=', Some((_, _, _, divider @ None))) => *divider = Some(index),
                ('>', Some((start, current_label, base, Some(divider)))) => {
                    blocks.push(Block {
                        start: *start,
                        base: *base,
                        divider: *divider,
                        end: index,
                        current_label: std::mem::take(current_label),
                        incoming_label: label,
                    });
                    open = None;
                }
                _ => {}
            }
        }
        for block in &blocks {
            roles[block.start] = Role::StartMarker;
            for row in block.current() {
                roles[row] = Role::Current;
            }
            if let (Some(base), Some(lines)) = (block.base, block.base_lines()) {
                roles[base] = Role::BaseMarker;
                for row in lines {
                    roles[row] = Role::Base;
                }
            }
            roles[block.divider] = Role::Divider;
            for row in block.incoming() {
                roles[row] = Role::Incoming;
            }
            roles[block.end] = Role::EndMarker;
        }
        self.blocks = blocks;
        self.roles = roles;
    }

    /// The conflict around `row`.
    fn block_at(&self, row: usize) -> Option<usize> {
        self.blocks
            .iter()
            .position(|block| (block.start..=block.end).contains(&row))
    }

    /// `]`/`[`: the next or previous conflict, wrapping around.
    fn jump_conflict(&mut self, forward: bool) {
        if self.blocks.is_empty() {
            self.notice = Some("No conflicts left · :w to write".into());
            return;
        }
        let row = self.row;
        let next = if forward {
            self.blocks
                .iter()
                .find(|block| block.start > row)
                .or(self.blocks.first())
        } else {
            self.blocks
                .iter()
                .rev()
                .find(|block| block.start < row)
                .or(self.blocks.last())
        };
        if let Some(block) = next {
            let wrapped = if forward {
                block.start <= row
            } else {
                block.start >= row
            };
            self.row = block.start;
            self.col = 0;
            self.want = 0;
            self.center();
            if wrapped {
                self.notice = Some(if forward {
                    "Last conflict passed, continuing at the top".into()
                } else {
                    "First conflict passed, continuing at the bottom".into()
                });
            }
        }
    }

    /// `co`, `ct`, `cb`, `c0`, `cB`: replace the conflict under the cursor
    /// with the chosen sections.
    fn resolve(&mut self, choice: char) {
        let Some(index) = self.block_at(self.row) else {
            self.notice = Some("No conflict under the cursor · ] jumps to the next one".into());
            return;
        };
        let block = self.blocks[index].clone();
        let take = |range: std::ops::Range<usize>| self.lines[range].to_vec();
        let replacement = match choice {
            'o' => take(block.current()),
            't' => take(block.incoming()),
            'b' => [take(block.current()), take(block.incoming())].concat(),
            '0' => Vec::new(),
            'B' => match block.base_lines() {
                Some(range) => take(range),
                None => {
                    self.notice = Some(
                        "No base in these markers; set merge.conflictStyle to zdiff3 to see it"
                            .into(),
                    );
                    return;
                }
            },
            _ => return,
        };
        self.checkpoint();
        self.lines.splice(block.start..=block.end, replacement);
        if self.lines.is_empty() {
            self.lines.push(Rc::from(""));
        }
        self.reindex();
        self.row = block.start.min(self.lines.len() - 1);
        self.col = 0;
        self.want = 0;
        let left = self.blocks.len();
        self.notice = Some(match left {
            0 => "No conflicts left · :w writes and stages the file".into(),
            1 => "1 conflict left · ] next".into(),
            _ => format!("{left} conflicts left · ] next"),
        });
    }

    // ---- Editing ----------------------------------------------------

    fn checkpoint(&mut self) {
        self.undo.push(Snapshot {
            lines: self.lines.clone(),
            row: self.row,
            col: self.col,
        });
        if self.undo.len() > 500 {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    fn restore(&mut self, from_undo: bool) {
        let (from, to) = if from_undo {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        let Some(snapshot) = from.pop() else {
            self.notice = Some(if from_undo {
                "Already at oldest change".into()
            } else {
                "Already at newest change".into()
            });
            return;
        };
        to.push(Snapshot {
            lines: std::mem::replace(&mut self.lines, snapshot.lines),
            row: self.row,
            col: self.col,
        });
        self.row = snapshot.row.min(self.lines.len() - 1);
        self.col = snapshot.col;
        self.reindex();
        self.clamp_col();
    }

    fn chars(&self, row: usize) -> Vec<char> {
        self.lines[row].chars().collect()
    }

    fn line_len(&self, row: usize) -> usize {
        self.lines[row].chars().count()
    }

    fn clamp_col(&mut self) {
        let len = self.line_len(self.row);
        let max = if self.mode == Mode::Insert {
            len
        } else {
            len.saturating_sub(1)
        };
        self.col = self.col.min(max);
    }

    fn insert_char(&mut self, ch: char) {
        let mut chars = self.chars(self.row);
        chars.insert(self.col.min(chars.len()), ch);
        self.lines[self.row] = chars.into_iter().collect::<String>().into();
        self.col += 1;
    }

    fn delete_lines(&mut self, from: usize, to: usize) {
        let to = to.min(self.lines.len() - 1);
        self.register = self.lines.drain(from..=to).collect();
        if self.lines.is_empty() {
            self.lines.push(Rc::from(""));
        }
        self.row = from.min(self.lines.len() - 1);
        self.reindex();
        self.first_non_blank();
    }

    fn first_non_blank(&mut self) {
        self.col = self.lines[self.row]
            .chars()
            .position(|ch| !ch.is_whitespace())
            .unwrap_or(0);
        self.want = self.col;
    }

    // ---- Motions ----------------------------------------------------

    fn move_rows(&mut self, rows: isize) {
        let last = self.lines.len() - 1;
        self.row = self.row.saturating_add_signed(rows).min(last);
        self.col = self.want;
        self.clamp_col();
    }

    fn goto_row(&mut self, row: usize) {
        self.row = row.min(self.lines.len() - 1);
        self.first_non_blank();
    }

    fn center(&mut self) {
        self.top = self.row.saturating_sub(self.height / 2);
    }

    fn class(ch: char) -> u8 {
        if ch.is_whitespace() {
            0
        } else if ch.is_alphanumeric() || ch == '_' {
            1
        } else {
            2
        }
    }

    /// `w`: the start of the next word, across lines.
    fn word_forward(&mut self) {
        let chars = self.chars(self.row);
        let mut col = self.col;
        if col < chars.len() {
            let class = Self::class(chars[col]);
            while col < chars.len() && Self::class(chars[col]) == class {
                col += 1;
            }
        }
        while col < chars.len() && chars[col].is_whitespace() {
            col += 1;
        }
        if col >= chars.len() && self.row + 1 < self.lines.len() {
            self.row += 1;
            self.first_non_blank();
            return;
        }
        self.col = col;
        self.clamp_col();
        self.want = self.col;
    }

    /// `b`: the start of the previous word, across lines.
    fn word_backward(&mut self) {
        if self.col == 0 {
            if self.row > 0 {
                self.row -= 1;
                self.col = self.line_len(self.row).saturating_sub(1);
                self.want = self.col;
            }
            return;
        }
        let chars = self.chars(self.row);
        let mut col = self.col.min(chars.len());
        while col > 0 && chars[col - 1].is_whitespace() {
            col -= 1;
        }
        if col > 0 {
            let class = Self::class(chars[col - 1]);
            while col > 0 && Self::class(chars[col - 1]) == class {
                col -= 1;
            }
        }
        self.col = col;
        self.want = col;
    }

    // ---- Search -----------------------------------------------------

    /// Jump to the next match of the last search in `forward` (relative
    /// to the search's own direction for `N`), wrapping around.
    fn search_next(&mut self, same_direction: bool) {
        let Some((query, forward)) = self.search.clone() else {
            self.notice = Some("No previous search".into());
            return;
        };
        self.highlight = true;
        let forward = forward == same_direction;
        let needle = query.to_lowercase();
        let smart = query.chars().any(char::is_uppercase);
        let matches = |line: &str| -> Vec<usize> {
            let hay = if smart {
                line.to_owned()
            } else {
                line.to_lowercase()
            };
            let needle = if smart { query.clone() } else { needle.clone() };
            hay.match_indices(&needle)
                .map(|(byte, _)| hay[..byte].chars().count())
                .collect()
        };
        let total = self.lines.len();
        let mut found = None;
        let mut wrapped = false;
        for step in 0..=total {
            let row = if forward {
                (self.row + step) % total
            } else {
                (self.row + total - step % total) % total
            };
            let columns = matches(&self.lines[row]);
            let column = if step == 0 {
                if forward {
                    columns.into_iter().find(|&col| col > self.col)
                } else {
                    columns.into_iter().rev().find(|&col| col < self.col)
                }
            } else if forward {
                columns.into_iter().next()
            } else {
                columns.into_iter().next_back()
            };
            if let Some(column) = column {
                wrapped = if forward {
                    row < self.row
                } else {
                    row > self.row
                };
                found = Some((row, column));
                break;
            }
        }
        match found {
            Some((row, col)) => {
                self.row = row;
                self.col = col;
                self.want = col;
                if row < self.top || row >= self.top + self.height {
                    self.center();
                }
                let count = self
                    .lines
                    .iter()
                    .map(|line| matches(line).len())
                    .sum::<usize>();
                let prefix = if forward { '/' } else { '?' };
                self.notice = Some(if wrapped {
                    format!("{prefix}{query} · search wrapped · {count} matches")
                } else {
                    format!("{prefix}{query} · {count} matches")
                });
            }
            None => self.notice = Some(format!("Pattern not found: {query}")),
        }
    }

    /// `*`: search the word under the cursor.
    fn search_word(&mut self) {
        let chars = self.chars(self.row);
        if chars.is_empty() {
            return;
        }
        let col = self.col.min(chars.len() - 1);
        if Self::class(chars[col]) != 1 {
            return;
        }
        let start = (0..=col)
            .rev()
            .take_while(|&i| Self::class(chars[i]) == 1)
            .last()
            .unwrap_or(col);
        let end = (col..chars.len())
            .take_while(|&i| Self::class(chars[i]) == 1)
            .last()
            .unwrap_or(col);
        self.search = Some((chars[start..=end].iter().collect(), true));
        self.col = start;
        self.search_next(true);
    }

    // ---- Keys -------------------------------------------------------

    pub fn handle(&mut self, key: KeyEvent) -> Action {
        match self.mode.clone() {
            Mode::Insert => {
                self.handle_insert(key);
                Action::Stay
            }
            Mode::Command(input) => self.handle_command_line(key, input),
            Mode::Search { query, forward } => {
                self.handle_search_line(key, query, forward);
                Action::Stay
            }
            Mode::Normal | Mode::Visual { .. } => {
                self.notice = None;
                self.handle_normal(key)
            }
        }
    }

    fn handle_insert(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.col = self.col.saturating_sub(1);
                self.reindex();
                self.clamp_col();
                self.want = self.col;
            }
            KeyCode::Enter => {
                let chars = self.chars(self.row);
                let at = self.col.min(chars.len());
                let rest: String = chars[at..].iter().collect();
                self.lines[self.row] = chars[..at].iter().collect::<String>().into();
                self.lines.insert(self.row + 1, rest.into());
                self.row += 1;
                self.col = 0;
                self.reindex();
            }
            KeyCode::Backspace => {
                if self.col > 0 {
                    let mut chars = self.chars(self.row);
                    chars.remove(self.col - 1);
                    self.lines[self.row] = chars.into_iter().collect::<String>().into();
                    self.col -= 1;
                } else if self.row > 0 {
                    let line = self.lines.remove(self.row);
                    self.row -= 1;
                    self.col = self.line_len(self.row);
                    self.lines[self.row] = format!("{}{line}", self.lines[self.row]).into();
                    self.reindex();
                }
            }
            KeyCode::Delete => {
                let mut chars = self.chars(self.row);
                if self.col < chars.len() {
                    chars.remove(self.col);
                    self.lines[self.row] = chars.into_iter().collect::<String>().into();
                } else if self.row + 1 < self.lines.len() {
                    let next = self.lines.remove(self.row + 1);
                    self.lines[self.row] = format!("{}{next}", self.lines[self.row]).into();
                    self.reindex();
                }
            }
            KeyCode::Left => self.col = self.col.saturating_sub(1),
            KeyCode::Right => self.col = (self.col + 1).min(self.line_len(self.row)),
            KeyCode::Up => self.move_rows(-1),
            KeyCode::Down => self.move_rows(1),
            KeyCode::Home => self.col = 0,
            KeyCode::End => self.col = self.line_len(self.row),
            KeyCode::Tab => self.insert_char('\t'),
            _ => {
                if let Some(ch) = typed_character(key) {
                    self.insert_char(ch);
                }
            }
        }
        self.want = self.col;
    }

    fn handle_search_line(&mut self, key: KeyEvent, mut query: String, forward: bool) {
        match key.code {
            KeyCode::Esc => self.mode = Mode::Normal,
            KeyCode::Enter => {
                self.mode = Mode::Normal;
                if !query.is_empty() {
                    self.search = Some((query, forward));
                }
                self.search_next(true);
            }
            KeyCode::Backspace => {
                if query.pop().is_none() {
                    self.mode = Mode::Normal;
                } else {
                    self.mode = Mode::Search { query, forward };
                }
            }
            _ => {
                if let Some(ch) = typed_character(key) {
                    query.push(ch);
                }
                self.mode = Mode::Search { query, forward };
            }
        }
    }

    fn handle_command_line(&mut self, key: KeyEvent, mut input: String) -> Action {
        match key.code {
            KeyCode::Esc => self.mode = Mode::Normal,
            KeyCode::Enter => {
                self.mode = Mode::Normal;
                return self.run_command(input.trim());
            }
            KeyCode::Backspace => {
                if input.pop().is_none() {
                    self.mode = Mode::Normal;
                } else {
                    self.mode = Mode::Command(input);
                }
            }
            _ => {
                if let Some(ch) = typed_character(key) {
                    input.push(ch);
                }
                self.mode = Mode::Command(input);
            }
        }
        Action::Stay
    }

    fn run_command(&mut self, command: &str) -> Action {
        let unsaved = || "E37: No write since last change (:w writes, :q! discards)".to_owned();
        match command {
            "" => {}
            "w" | "write" => return Action::Write { close: false },
            "wq" | "x" | "xit" | "exit" => return Action::Write { close: true },
            "q" | "quit" | "close" if self.dirty() => self.notice = Some(unsaved()),
            "q" | "quit" | "close" | "q!" | "quit!" => return Action::Close,
            "noh" | "nohlsearch" => self.highlight = false,
            "e" | "edit" => return Action::Edit,
            "mergetool" => return Action::MergeTool,
            "h" | "help" => return Action::Help,
            "next" | "cnext" | "prev" | "previous" | "cprev" | "N" if self.dirty() => {
                self.notice = Some(unsaved());
            }
            "next" | "cnext" => return Action::Step(true),
            "prev" | "previous" | "cprev" | "N" => return Action::Step(false),
            _ => match command.parse::<usize>() {
                Ok(line) => self.goto_row(line.saturating_sub(1)),
                Err(_) => self.notice = Some(format!("E492: Not an editor command: {command}")),
            },
        }
        Action::Stay
    }

    fn handle_normal(&mut self, key: KeyEvent) -> Action {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let typed = typed_character(key);
        let visual = match self.mode {
            Mode::Visual { anchor } => Some(anchor),
            _ => None,
        };
        // Counts: `12j`, `3dd`, `40G`.
        if let Some(digit) = typed.and_then(|ch| ch.to_digit(10))
            && self.pending.is_none()
            && (digit > 0 || self.count.is_some())
        {
            self.count = Some(
                self.count
                    .unwrap_or(0)
                    .saturating_mul(10)
                    .saturating_add(digit as usize),
            );
            return Action::Stay;
        }
        let counted = self.count.take();
        let count = counted.unwrap_or(1).max(1);
        let count_isize = isize::try_from(count).unwrap_or(isize::MAX);
        let page = isize::try_from(self.height.max(1)).unwrap_or(20);
        if let Some(first) = self.pending.take() {
            return self.handle_pending(first, typed, count, counted, visual);
        }
        match (key.code, typed) {
            (KeyCode::Esc, _) if visual.is_some() => self.mode = Mode::Normal,
            (KeyCode::Esc, _) | (_, Some('q')) => {
                if self.dirty() {
                    self.notice = Some(
                        "Unsaved changes · :w write · :wq write and close · :q! discard".into(),
                    );
                } else {
                    return Action::Close;
                }
            }
            (KeyCode::Char('d'), _) if control => self.move_rows(page / 2 * count_isize),
            (KeyCode::Char('u'), _) if control => self.move_rows(-(page / 2) * count_isize),
            (KeyCode::Char('f'), _) if control => self.move_rows(page * count_isize),
            (KeyCode::Char('b'), _) if control => self.move_rows(-page * count_isize),
            (KeyCode::Char('e'), _) if control => {
                self.top = (self.top + count).min(self.lines.len() - 1)
            }
            (KeyCode::Char('y'), _) if control => self.top = self.top.saturating_sub(count),
            (KeyCode::Char('r'), _) if control => {
                for _ in 0..count {
                    self.restore(false);
                }
            }
            (KeyCode::Char('s'), _) if control => return Action::Write { close: false },
            (KeyCode::PageDown, _) => self.move_rows(page * count_isize),
            (KeyCode::PageUp, _) => self.move_rows(-page * count_isize),
            (KeyCode::Down, _) | (_, Some('j')) => self.move_rows(count_isize),
            (KeyCode::Up, _) | (_, Some('k')) => self.move_rows(-count_isize),
            (KeyCode::Left, _) | (_, Some('h')) | (KeyCode::Backspace, _) => {
                self.col = self.col.saturating_sub(count);
                self.want = self.col;
            }
            (KeyCode::Right, _) | (_, Some('l' | ' ')) => {
                self.col = self.col.saturating_add(count);
                self.clamp_col();
                self.want = self.col;
            }
            (KeyCode::Enter, _) | (_, Some('+')) => {
                self.move_rows(count_isize);
                self.first_non_blank();
            }
            (_, Some('-')) => {
                self.move_rows(-count_isize);
                self.first_non_blank();
            }
            (_, Some('w')) => (0..count).for_each(|_| self.word_forward()),
            (_, Some('b')) => (0..count).for_each(|_| self.word_backward()),
            (KeyCode::Home, _) | (_, Some('0')) => {
                self.col = 0;
                self.want = 0;
            }
            (_, Some('^')) => self.first_non_blank(),
            (KeyCode::End, _) | (_, Some('$')) => {
                self.col = self.line_len(self.row).saturating_sub(1);
                self.want = usize::MAX;
            }
            (_, Some('G')) => match counted {
                Some(line) => self.goto_row(line - 1),
                None => self.goto_row(self.lines.len() - 1),
            },
            (_, Some('H')) => self.goto_row(self.top),
            (_, Some('M')) => {
                self.goto_row(self.top + self.height.min(self.lines.len() - self.top) / 2)
            }
            (_, Some('L')) => self.goto_row((self.top + self.height).saturating_sub(1)),
            (_, Some('/')) => {
                self.mode = Mode::Search {
                    query: String::new(),
                    forward: true,
                }
            }
            // `?` shows the keys, as everywhere in yaan; `/` then `N`
            // searches backward.
            (_, Some('?')) => return Action::Help,
            (_, Some('n')) => (0..count).for_each(|_| self.search_next(true)),
            (_, Some('N')) => (0..count).for_each(|_| self.search_next(false)),
            (_, Some('*')) => self.search_word(),
            (_, Some(':')) => self.mode = Mode::Command(String::new()),
            (_, Some('V')) => {
                self.mode = match visual {
                    Some(_) => Mode::Normal,
                    None => Mode::Visual { anchor: self.row },
                }
            }
            (_, Some('d' | 'x')) if visual.is_some() => {
                let anchor = visual.unwrap_or(self.row);
                self.checkpoint();
                self.delete_lines(anchor.min(self.row), anchor.max(self.row));
                self.mode = Mode::Normal;
            }
            (_, Some('y')) if visual.is_some() => {
                let anchor = visual.unwrap_or(self.row);
                let (from, to) = (anchor.min(self.row), anchor.max(self.row));
                self.register = self.lines[from..=to].to_vec();
                self.row = from;
                self.mode = Mode::Normal;
                self.notice = Some(format!("{} lines yanked", to - from + 1));
            }
            (_, Some('i')) => self.start_insert(),
            (_, Some('a')) => {
                self.start_insert();
                self.col = (self.col + 1).min(self.line_len(self.row));
            }
            (_, Some('I')) => {
                self.start_insert();
                self.first_non_blank();
            }
            (_, Some('A')) => {
                self.start_insert();
                self.col = self.line_len(self.row);
            }
            (_, Some('o')) => {
                self.start_insert();
                self.lines.insert(self.row + 1, Rc::from(""));
                self.row += 1;
                self.col = 0;
                self.reindex();
            }
            (_, Some('O')) => {
                self.start_insert();
                self.lines.insert(self.row, Rc::from(""));
                self.col = 0;
                self.reindex();
            }
            (_, Some('x')) => {
                let mut chars = self.chars(self.row);
                if !chars.is_empty() {
                    self.checkpoint();
                    let end = (self.col + count).min(chars.len());
                    chars.drain(self.col.min(chars.len())..end);
                    self.lines[self.row] = chars.into_iter().collect::<String>().into();
                    self.reindex();
                    self.clamp_col();
                }
            }
            (_, Some('D')) => {
                self.checkpoint();
                let chars = self.chars(self.row);
                self.lines[self.row] = chars[..self.col.min(chars.len())]
                    .iter()
                    .collect::<String>()
                    .into();
                self.reindex();
                self.clamp_col();
            }
            (_, Some('p')) if !self.register.is_empty() => {
                self.checkpoint();
                let at = self.row + 1;
                for _ in 0..count {
                    self.lines.splice(at..at, self.register.clone());
                }
                self.row = at;
                self.reindex();
                self.first_non_blank();
            }
            (_, Some('P')) if !self.register.is_empty() => {
                self.checkpoint();
                let at = self.row;
                for _ in 0..count {
                    self.lines.splice(at..at, self.register.clone());
                }
                self.reindex();
                self.first_non_blank();
            }
            (_, Some('u')) => {
                for _ in 0..count {
                    self.restore(true);
                }
            }
            // `]`/`[`: the next / previous conflict; `}`/`{`: the next /
            // previous conflicted file.
            (_, Some(']')) => (0..count).for_each(|_| self.jump_conflict(true)),
            (_, Some('[')) => (0..count).for_each(|_| self.jump_conflict(false)),
            (_, Some('}' | '{')) if self.dirty() => {
                self.notice = Some("E37: No write since last change (:w first)".into());
            }
            (_, Some('}')) => return Action::Step(true),
            (_, Some('{')) => return Action::Step(false),
            (_, Some(first @ ('g' | 'd' | 'y' | 'c' | 'Z' | 'z'))) => {
                self.pending = Some(first);
                self.count = counted;
            }
            _ => {}
        }
        Action::Stay
    }

    fn handle_pending(
        &mut self,
        first: char,
        second: Option<char>,
        count: usize,
        counted: Option<usize>,
        visual: Option<usize>,
    ) -> Action {
        let _ = visual;
        match (first, second) {
            ('g', Some('g')) => self.goto_row(counted.unwrap_or(1) - 1),
            ('d', Some('d')) => {
                self.checkpoint();
                self.delete_lines(self.row, self.row + count - 1);
            }
            ('y', Some('y')) => {
                let to = (self.row + count).min(self.lines.len());
                self.register = self.lines[self.row..to].to_vec();
                self.notice = Some(format!(
                    "{} line{} yanked",
                    to - self.row,
                    if to - self.row == 1 { "" } else { "s" }
                ));
            }
            ('c', Some('c')) => {
                self.checkpoint();
                let indent: String = self.lines[self.row]
                    .chars()
                    .take_while(|ch| ch.is_whitespace())
                    .collect();
                self.col = indent.chars().count();
                self.lines[self.row] = indent.into();
                self.mode = Mode::Insert;
                self.reindex();
            }
            ('c', Some(choice @ ('o' | 't' | 'b' | '0' | 'B'))) => self.resolve(choice),
            ('Z', Some('Z')) => return Action::Write { close: true },
            ('Z', Some('Q')) => return Action::Close,
            ('z', Some('z')) => self.center(),
            ('z', Some('t')) => self.top = self.row,
            ('z', Some('b')) => self.top = (self.row + 1).saturating_sub(self.height),
            _ => {}
        }
        Action::Stay
    }

    fn start_insert(&mut self) {
        self.checkpoint();
        self.mode = Mode::Insert;
    }

    // ---- Drawing ----------------------------------------------------

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let [body, status, command] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(area);
        self.height = usize::from(body.height).max(1);
        let number_width = self.lines.len().to_string().len().max(3);
        let gutter = number_width + 2;
        self.text_width = usize::from(body.width).saturating_sub(gutter).max(1);
        // Keep the cursor on screen, with a little room like `scrolloff`.
        let margin = 3.min(self.height / 4);
        if self.row < self.top + margin {
            self.top = self.row.saturating_sub(margin);
        } else if self.row + margin >= self.top + self.height {
            self.top = (self.row + margin + 1).saturating_sub(self.height);
        }
        self.top = self.top.min(self.lines.len().saturating_sub(1));
        let cursor_x = display_width(&self.lines[self.row], self.col);
        if cursor_x < self.left {
            self.left = cursor_x;
        } else if cursor_x >= self.left + self.text_width {
            self.left = cursor_x + 1 - self.text_width;
        }
        let selection = match self.mode {
            Mode::Visual { anchor } => Some((anchor.min(self.row), anchor.max(self.row))),
            _ => None,
        };
        let query = self
            .search
            .as_ref()
            .filter(|_| self.highlight)
            .map(|(query, _)| query.to_lowercase())
            .filter(|query| !query.is_empty());
        self.update_syntax(self.top + self.height);
        let syntax = &self.syntax.rows;
        let lines: Vec<Line> = (self.top..self.lines.len())
            .take(self.height)
            .map(|row| {
                let role = self.roles.get(row).copied().unwrap_or(Role::Text);
                let mut style = role_style(role);
                if row == self.row && role == Role::Text {
                    style = style.bg(CURSOR_LINE_BG);
                }
                if selection.is_some_and(|(from, to)| (from..=to).contains(&row)) {
                    style = style.bg(VISUAL_BG);
                }
                let number_style = if row == self.row {
                    Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)
                } else {
                    Style::new().fg(Color::DarkGray)
                };
                let mut spans = vec![Span::styled(
                    format!("{:>number_width$}  ", row + 1),
                    number_style,
                )];
                let kinds = syntax
                    .get(row)
                    .map(|cached| crate::syntax::char_tokens(&self.lines[row], &cached.tokens))
                    .unwrap_or_default();
                let text = visible(&self.lines[row], &kinds, self.left, self.text_width);
                let cursor = (row == self.row).then(|| cursor_x.saturating_sub(self.left));
                spans.extend(cursor_spans(
                    &text,
                    cursor,
                    style,
                    self.mode == Mode::Insert,
                ));
                if let Some(label) = self.virtual_text(row, role) {
                    spans.push(Span::styled(
                        label,
                        Style::new().fg(Color::Gray).add_modifier(Modifier::ITALIC),
                    ));
                }
                // Fill the rest of a tinted line, as Neovim's line highlights do.
                let used: usize = spans.iter().map(Span::width).sum();
                let fill = usize::from(body.width).saturating_sub(used);
                if style.bg.is_some() && fill > 0 {
                    spans.push(Span::styled(" ".repeat(fill), style));
                }
                let mut line = Line::from(spans);
                if let Some(query) = &query {
                    line = git::highlight(line, query);
                }
                line
            })
            .collect();
        let mut lines = lines;
        while lines.len() < self.height {
            lines.push(Line::styled("~", Style::new().fg(Color::Blue)));
        }
        frame.render_widget(Paragraph::new(lines), body);
        self.draw_status(frame, status);
        self.draw_command(frame, command);
    }

    /// Bring the syntax colors of the first `until` rows up to date,
    /// scanning from the top so comments and strings opened earlier carry
    /// over. Each side of a conflict starts from the state before it, so an
    /// unclosed string on one side does not color the other. Rows are
    /// reused while they and every row above them are unchanged, so a frame
    /// re-colors only from the first edited row down to the screen's end.
    fn update_syntax(&mut self, until: usize) {
        let Some(language) = crate::syntax::detect(
            &self.path.to_string_lossy(),
            self.lines.first().map(|line| &**line),
        ) else {
            self.syntax = SyntaxCache::default();
            return;
        };
        let cache = &mut self.syntax;
        if !cache
            .language
            .is_some_and(|known| std::ptr::eq(known, language))
        {
            *cache = SyntaxCache {
                language: Some(language),
                rows: Vec::new(),
            };
        }
        let mut highlighter: Option<crate::syntax::Highlighter> = None;
        let mut before = crate::syntax::State::default();
        for (row, line) in self.lines.iter().enumerate().take(until) {
            let role = self.roles.get(row).copied().unwrap_or(Role::Text);
            let hash = line_hash(line);
            let highlighter = match &mut highlighter {
                Some(highlighter) => highlighter,
                None => {
                    if cache
                        .rows
                        .get(row)
                        .is_some_and(|cached| cached.hash == hash && cached.role == role)
                    {
                        continue;
                    }
                    // The first changed row: re-color from here on.
                    cache.rows.truncate(row);
                    let mut fresh = crate::syntax::Highlighter::new(language);
                    if let Some(previous) = cache.rows.last() {
                        fresh.set_state(previous.after.clone());
                        before.clone_from(&previous.side);
                    }
                    highlighter.insert(fresh)
                }
            };
            let tokens = match role {
                Role::StartMarker => {
                    before = highlighter.state().clone();
                    Vec::new()
                }
                Role::BaseMarker | Role::Divider => {
                    highlighter.set_state(before.clone());
                    Vec::new()
                }
                Role::EndMarker => Vec::new(),
                Role::Text | Role::Current | Role::Base | Role::Incoming => {
                    highlighter.tokens(line)
                }
            };
            cache.rows.push(SyntaxRow {
                hash,
                role,
                tokens,
                after: highlighter.state().clone(),
                side: before.clone(),
            });
        }
    }

    /// Neovim-style virtual text after a marker line.
    fn virtual_text(&self, row: usize, role: Role) -> Option<String> {
        let block = self
            .block_at(row)
            .map(|index| (index, &self.blocks[index]))?;
        let (index, block) = block;
        let of = format!("{}/{}", index + 1, self.blocks.len());
        match role {
            Role::StartMarker => Some(format!(
                "  (Current change · {} · {of})",
                block.current_label
            )),
            Role::BaseMarker => Some("  (Base · common ancestor)".into()),
            Role::EndMarker => Some(format!("  (Incoming change · {})", block.incoming_label)),
            _ => None,
        }
    }

    fn draw_status(&self, frame: &mut Frame, area: Rect) {
        let (mode, color) = match self.mode {
            Mode::Normal | Mode::Command(_) | Mode::Search { .. } => (" NORMAL ", Color::Blue),
            Mode::Insert => (" INSERT ", Color::Green),
            Mode::Visual { .. } => (" V-LINE ", Color::Magenta),
        };
        let name = git::label(&self.path.to_string_lossy());
        let modified = if self.dirty() { " [+]" } else { "" };
        let conflict = match self.block_at(self.row) {
            Some(index) => format!("conflict {}/{}", index + 1, self.blocks.len()),
            None if self.blocks.is_empty() => "no conflicts left".to_owned(),
            None => format!("{} conflicts", self.blocks.len()),
        };
        let percent = (self.row + 1) * 100 / self.lines.len().max(1);
        let right = format!(
            " {conflict} │ {}:{} │ {percent}% ",
            self.row + 1,
            self.col + 1
        );
        let context = self
            .context
            .as_ref()
            .map_or_else(String::new, |context| format!(" · {context}"));
        let left = format!(" {name}{modified}{context}");
        let room = usize::from(area.width).saturating_sub(mode.len() + right.chars().count());
        let left: String = left.chars().take(room).collect();
        let fill = room.saturating_sub(left.chars().count());
        let bar = Style::new()
            .bg(Color::Rgb(0x30, 0x30, 0x3a))
            .fg(Color::White);
        frame.render_widget(
            Line::from(vec![
                Span::styled(
                    mode,
                    Style::new()
                        .bg(color)
                        .fg(Color::Black)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(left, bar.add_modifier(Modifier::BOLD)),
                Span::styled(" ".repeat(fill), bar),
                Span::styled(right, bar),
            ]),
            area,
        );
    }

    fn draw_command(&self, frame: &mut Frame, area: Rect) {
        let line = match &self.mode {
            Mode::Command(input) => Line::raw(format!(":{input}▏")),
            Mode::Search { query, forward } => {
                Line::raw(format!("{}{query}▏", if *forward { '/' } else { '?' }))
            }
            Mode::Insert => Line::styled(
                "-- INSERT -- · Esc normal mode",
                Style::new().fg(Color::Green),
            ),
            Mode::Visual { .. } => Line::styled(
                "-- VISUAL LINE -- · d delete · y yank · Esc cancel",
                Style::new().fg(Color::Magenta),
            ),
            Mode::Normal => match (&self.notice, self.pending, self.count) {
                (Some(notice), _, _) => {
                    Line::styled(notice.clone(), Style::new().fg(Color::Yellow))
                }
                (None, Some(first), _) => Line::raw(first.to_string()),
                (None, None, Some(count)) => Line::raw(count.to_string()),
                (None, None, None) => Line::styled(
                    crate::fit_keys(
                        &[
                            "]/[ conflict",
                            "co/ct/cb/c0 ours/theirs/both/none",
                            ":w write",
                            "/ search",
                            "i insert",
                            "u undo",
                            "}/{ next/prev file",
                            "Esc close",
                        ],
                        area.width,
                    ),
                    crate::theme::get().options_text,
                ),
            },
        };
        frame.render_widget(line, area);
    }
}

fn role_style(role: Role) -> Style {
    match role {
        Role::Text => Style::new(),
        Role::Current => Style::new().bg(CURRENT_BG),
        Role::Base => Style::new().bg(BASE_BG),
        Role::Incoming => Style::new().bg(INCOMING_BG),
        Role::StartMarker => Style::new()
            .bg(CURRENT_MARKER_BG)
            .fg(Color::White)
            .add_modifier(Modifier::BOLD),
        Role::BaseMarker => Style::new()
            .bg(BASE_MARKER_BG)
            .fg(Color::White)
            .add_modifier(Modifier::BOLD),
        Role::Divider => Style::new().fg(Color::Gray).add_modifier(Modifier::BOLD),
        Role::EndMarker => Style::new()
            .bg(INCOMING_MARKER_BG)
            .fg(Color::White)
            .add_modifier(Modifier::BOLD),
    }
}

fn char_width(ch: char) -> usize {
    if ch == '\t' {
        TAB_WIDTH
    } else if ch.is_control() {
        // Shown in caret notation (`^M`), as Vim does.
        caret(ch).map_or(0, |_| 2)
    } else {
        ch.width().unwrap_or(0)
    }
}

/// The letter after `^` for an ASCII control character: `\r` is `M`.
fn caret(ch: char) -> Option<char> {
    match ch {
        '\x7f' => Some('?'),
        '\0'..='\x1f' => char::from_u32(ch as u32 + 0x40),
        _ => None,
    }
}

/// Screen columns of the first `col` characters of `line`.
fn display_width(line: &str, col: usize) -> usize {
    line.chars().take(col).map(char_width).sum()
}

/// The part of `line` on screen, tabs expanded, as cells with each
/// character's syntax color (`kinds`, one per character, may be empty).
fn visible(
    line: &str,
    kinds: &[Option<crate::syntax::Token>],
    left: usize,
    width: usize,
) -> Vec<(String, Option<crate::syntax::Token>)> {
    let mut cells = Vec::new();
    let mut x = 0;
    for (index, ch) in line.chars().enumerate() {
        let w = char_width(ch);
        let kind = kinds.get(index).copied().flatten();
        if x + w > left && x < left + width {
            if ch == '\t' {
                cells.extend(std::iter::repeat_n((" ".to_owned(), kind), w));
            } else if let Some(letter) = caret(ch) {
                cells.push(("^".to_owned(), kind));
                cells.push((letter.to_string(), kind));
            } else if ch.is_control() {
                // No width and no caret form: never send it to the terminal.
            } else {
                cells.push((ch.to_string(), kind));
            }
        }
        x += w;
        if x >= left + width {
            break;
        }
    }
    cells
}

/// The line's cells as spans, each run of one color together, with the
/// cursor cell reversed (or a bar in insert mode past the end).
fn cursor_spans(
    cells: &[(String, Option<crate::syntax::Token>)],
    cursor: Option<usize>,
    style: Style,
    insert: bool,
) -> Vec<Span<'static>> {
    let cursor_style = if insert {
        Modifier::UNDERLINED | Modifier::REVERSED
    } else {
        Modifier::REVERSED
    };
    let cell_style = |index: usize, kind: Option<crate::syntax::Token>| {
        let style = kind.map_or(style, |kind| style.patch(kind.style()));
        if cursor == Some(index) {
            style.add_modifier(cursor_style)
        } else {
            style
        }
    };
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (index, (cell, kind)) in cells.iter().enumerate() {
        let style = cell_style(index, *kind);
        match spans.last_mut() {
            Some(last) if last.style == style => last.content.to_mut().push_str(cell),
            _ => spans.push(Span::styled(cell.clone(), style)),
        }
    }
    if cursor.is_some_and(|cursor| cursor >= cells.len()) {
        spans.push(Span::styled(" ", style.add_modifier(cursor_style)));
    }
    if spans.is_empty() {
        spans.push(Span::styled(String::new(), style));
    }
    spans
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

/// The conflict marker length for `path` (`conflict-marker-size`, 7 by
/// default).
fn marker_width(root: &Path, path: &Path) -> io::Result<usize> {
    let attributes = git::checked(
        git::literal_command(root)
            .args(["check-attr", "-z", "conflict-marker-size", "--"])
            .arg(path)
            .output()?,
    )?;
    Ok(attributes
        .split(|&byte| byte == 0)
        .nth(2)
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&width| width > 0)
        .unwrap_or(7))
}

/// Whether a content-conflicted file was fixed outside yaan: a regular
/// file without conflict markers. Broken markers count as unresolved.
pub fn resolved_outside(root: &Path, path: &Path) -> bool {
    let Ok(target) = worktree_file(root, path) else {
        return false;
    };
    let (Ok(bytes), Ok(width)) = (fs::read(target), marker_width(root, path)) else {
        return false;
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return false;
    };
    // Any marker line left, complete or not, means it is not resolved.
    !text.lines().any(|line| is_marker(line, width))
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

/// Whether `line` is a conflict marker of `width` characters.
fn is_marker(line: &str, width: usize) -> bool {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let Some(marker) = line
        .chars()
        .next()
        .filter(|ch| matches!(ch, '<' | '|' | '=' | '>'))
    else {
        return false;
    };
    let repeat = line.chars().take_while(|&ch| ch == marker).count();
    let rest = &line[repeat..];
    repeat == width && (rest.is_empty() || (marker != '=' && rest.starts_with(' ')))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conflict(text: &str) -> Conflict {
        Conflict::new(
            PathBuf::from("file"),
            text.as_bytes().to_vec(),
            Vec::new(),
            7,
        )
        .unwrap()
    }

    fn keys(conflict: &mut Conflict, keys: &str) {
        for ch in keys.chars() {
            let key = match ch {
                '\u{1b}' => KeyEvent::from(KeyCode::Esc),
                '\n' => KeyEvent::from(KeyCode::Enter),
                '\u{12}' => KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
                ch => KeyEvent::from(KeyCode::Char(ch)),
            };
            conflict.handle(key);
        }
    }

    const TWO: &str = "a\n<<<<<<< HEAD\none\n||||||| base\nzero\n=======\nuno\n>>>>>>> es\nb\n<<<<<<< HEAD\ntwo\n=======\ndos\n>>>>>>> es\nc\n";

    #[test]
    fn finds_blocks_with_and_without_base() {
        let conflict = conflict(TWO);
        assert_eq!(conflict.blocks.len(), 2);
        assert_eq!(conflict.blocks[0].base, Some(3));
        assert_eq!(conflict.blocks[1].base, None);
        assert_eq!(conflict.blocks[0].current_label, "HEAD");
        assert_eq!(conflict.blocks[1].incoming_label, "es");
        // The cursor starts on the first conflict.
        assert_eq!(conflict.row, 1);
    }

    #[test]
    fn resolves_the_conflict_under_the_cursor_and_undoes() {
        let mut conflict = conflict(TWO);
        keys(&mut conflict, "]ct");
        assert_eq!(
            conflict.contents(),
            b"a\n<<<<<<< HEAD\none\n||||||| base\nzero\n=======\nuno\n>>>>>>> es\nb\ndos\nc\n"
        );
        keys(&mut conflict, "ggjcb");
        assert_eq!(conflict.contents(), b"a\none\nuno\nb\ndos\nc\n");
        assert!(conflict.blocks.is_empty());
        keys(&mut conflict, "u");
        assert_eq!(conflict.blocks.len(), 1);
        keys(&mut conflict, "\u{12}");
        assert!(conflict.dirty());
    }

    #[test]
    fn base_and_none_choices() {
        let mut conflict = conflict(TWO);
        keys(&mut conflict, "cB");
        assert!(conflict.contents().starts_with(b"a\nzero\nb\n"));
        keys(&mut conflict, "]c0");
        assert_eq!(conflict.contents(), b"a\nzero\nb\nc\n");
        // Outside a conflict nothing changes.
        keys(&mut conflict, "ggco");
        assert_eq!(conflict.contents(), b"a\nzero\nb\nc\n");
    }

    #[test]
    fn vim_editing_and_search() {
        let mut conflict = conflict("alpha\nbeta\ngamma\n");
        keys(&mut conflict, "ggdd");
        assert_eq!(conflict.contents(), b"beta\ngamma\n");
        keys(&mut conflict, "p");
        assert_eq!(conflict.contents(), b"beta\nalpha\ngamma\n");
        keys(&mut conflict, "ggA!\u{1b}");
        assert_eq!(conflict.contents(), b"beta!\nalpha\ngamma\n");
        keys(&mut conflict, "/gam\n");
        assert_eq!((conflict.row, conflict.col), (2, 0));
        keys(&mut conflict, "otail\u{1b}");
        assert_eq!(conflict.contents(), b"beta!\nalpha\ngamma\ntail\n");
        keys(&mut conflict, "ggVjd");
        assert_eq!(conflict.contents(), b"gamma\ntail\n");
        keys(&mut conflict, "3G");
        assert_eq!(conflict.row, 1);
    }

    #[test]
    fn mixed_line_endings_are_kept_as_they_are() {
        let text = "a\r\nb\n<<<<<<< HEAD\r\nx\n=======\r\ny\n>>>>>>> b\r\nz\n";
        let mut conflict = conflict(text);
        assert!(!conflict.dirty(), "opening must not change the file");
        assert_eq!(conflict.contents(), text.as_bytes());
        assert_eq!(conflict.blocks.len(), 1, "markers ending in \\r are found");
        keys(&mut conflict, "ct");
        assert_eq!(conflict.contents(), b"a\r\nb\ny\nz\n");
        assert_eq!(display_width("a\r", 2), 3, "\\r takes two columns as ^M");
    }

    #[test]
    fn dirty_matches_the_written_contents() {
        for text in ["", "a", "a\n", "a\r\nb\r\n", "a\nb", "<<<<<<< HEAD\nx\n=======\ny\n>>>>>>> b\n"] {
            let mut conflict = conflict(text);
            assert!(!conflict.dirty(), "{text:?}");
            for edit in ["x", "u", "ox\u{1b}", "u", "dd", "u\u{12}", "u"] {
                keys(&mut conflict, edit);
                assert_eq!(
                    conflict.dirty(),
                    conflict.contents() != conflict.saved,
                    "{text:?} after {edit:?}"
                );
            }
        }
    }

    #[test]
    fn cached_syntax_matches_a_fresh_scan_after_edits() {
        let text = "fn a() {}\n/* open\n<<<<<<< HEAD\nlet s = \"x\n=======\nlet t = 1;\n>>>>>>> b\nclose */ let u = 2;\n// end\n";
        let mut conflict = Conflict::new(
            PathBuf::from("file.rs"),
            text.as_bytes().to_vec(),
            Vec::new(),
            7,
        )
        .unwrap();
        let tokens = |conflict: &Conflict| -> Vec<_> {
            conflict.syntax.rows.iter().map(|row| row.tokens.clone()).collect()
        };
        for edit in ["", "ggx", "jjjA\"\u{1b}", "u", "ggjdd", "G", "ggct", "u"] {
            keys(&mut conflict, edit);
            conflict.update_syntax(conflict.lines.len());
            let cached = tokens(&conflict);
            conflict.syntax = SyntaxCache::default();
            conflict.update_syntax(conflict.lines.len());
            assert_eq!(cached, tokens(&conflict), "after {edit:?}");
        }
    }

    #[test]
    fn keeps_line_endings_and_missing_final_newline() {
        let mut conflict = conflict("a\r\n<<<<<<< HEAD\r\nx\r\n=======\r\ny\r\n>>>>>>> b\r\nz");
        keys(&mut conflict, "ct");
        assert_eq!(conflict.contents(), b"a\r\ny\r\nz");
    }

    #[test]
    fn quitting_with_changes_needs_a_bang() {
        let mut conflict = conflict(TWO);
        keys(&mut conflict, "co");
        assert!(matches!(
            conflict.handle(KeyEvent::from(KeyCode::Esc)),
            Action::Stay
        ));
        keys(&mut conflict, ":q");
        assert!(matches!(
            conflict.handle(KeyEvent::from(KeyCode::Enter)),
            Action::Stay
        ));
        keys(&mut conflict, ":q!");
        assert!(matches!(
            conflict.handle(KeyEvent::from(KeyCode::Enter)),
            Action::Close
        ));
        keys(&mut conflict, ":w");
        assert!(matches!(
            conflict.handle(KeyEvent::from(KeyCode::Enter)),
            Action::Write { close: false }
        ));
    }

    #[test]
    fn marker_lines_need_the_exact_width() {
        assert!(is_marker("<<<<<<< HEAD", 7));
        assert!(is_marker("=======", 7));
        assert!(!is_marker("======= x", 7));
        assert!(!is_marker("<<<<<<<< HEAD", 7));
        assert!(!is_marker("<<<<<<<HEAD", 7));
    }
}
