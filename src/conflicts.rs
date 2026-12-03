//! The merge conflict editor: Enter on a conflicted file shows the whole
//! file with each conflict inline, lets you keep the current side, the
//! incoming side, both, the base, or neither for every conflict, and saves
//! the choices made so far (conflicts left undecided keep their markers).

use std::{
    fs,
    io::{self, Write},
    ops::Range,
    path::{Path, PathBuf},
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::{Navigation, git, typed_character};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Choice {
    /// Our side (HEAD).
    Current,
    /// Their side (the branch or commit being merged, picked, or rebased).
    Incoming,
    /// Current, then incoming.
    Both,
    /// Incoming, then current.
    BothReversed,
    /// The common ancestor (only with diff3/zdiff3 markers).
    Base,
    /// Drop the whole conflict.
    Neither,
}

impl Choice {
    fn label(self) -> &'static str {
        match self {
            Self::Current => "kept current",
            Self::Incoming => "kept incoming",
            Self::Both => "kept both (current first)",
            Self::BothReversed => "kept both (incoming first)",
            Self::Base => "kept base",
            Self::Neither => "dropped both sides",
        }
    }

    /// The parts of the hunk the choice keeps, in order.
    fn sides(self) -> &'static [Side] {
        match self {
            Self::Current => &[Side::Current],
            Self::Incoming => &[Side::Incoming],
            Self::Both => &[Side::Current, Side::Incoming],
            Self::BothReversed => &[Side::Incoming, Side::Current],
            Self::Base => &[Side::Base],
            Self::Neither => &[],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Side {
    Current,
    Base,
    Incoming,
}

impl Side {
    /// Section colors stay clear of the red and green of the change marks.
    /// Incoming is a medium blue (256-color 69) so it differs from cyan.
    fn color(self) -> Color {
        match self {
            Self::Current => Color::Cyan,
            Self::Base => Color::Yellow,
            Self::Incoming => Color::Indexed(69),
        }
    }

    /// The letter in the gutter, so a side is known without its color.
    fn tag(self) -> &'static str {
        match self {
            Self::Current => "C",
            Self::Base => "B",
            Self::Incoming => "I",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Base => "base",
            Self::Incoming => "incoming",
        }
    }

    fn choice(self) -> Choice {
        match self {
            Self::Current => Choice::Current,
            Self::Base => Choice::Base,
            Self::Incoming => Choice::Incoming,
        }
    }
}

struct Hunk {
    /// From the `<<<<<<<` line through the `>>>>>>>` line.
    marked: Range<usize>,
    current: Range<usize>,
    /// The `|||||||` section of diff3/zdiff3 markers.
    base: Option<Range<usize>>,
    incoming: Range<usize>,
    /// What follows `<<<<<<<` and `>>>>>>>`, such as `HEAD` and a branch.
    current_label: String,
    incoming_label: String,
    choice: Option<Choice>,
}

impl Hunk {
    fn range(&self, side: Side) -> Option<Range<usize>> {
        match side {
            Side::Current => Some(self.current.clone()),
            Side::Base => self.base.clone(),
            Side::Incoming => Some(self.incoming.clone()),
        }
    }

    /// What the side is compared with: the base, or for incoming without
    /// a base, the current side.
    fn reference(&self, side: Side) -> Option<(Range<usize>, &'static str)> {
        match (side, &self.base) {
            (Side::Base, _) => None,
            (_, Some(base)) => Some((base.clone(), "base")),
            (Side::Incoming, None) => Some((self.current.clone(), "current")),
            (Side::Current, None) => None,
        }
    }

    /// The side's lines as a diff against its reference.
    fn diff(&self, bytes: &[u8], side: Side) -> Vec<(Sign, Range<usize>)> {
        let Some(range) = self.range(side) else {
            return Vec::new();
        };
        match self.reference(side) {
            Some((reference, _)) => diff_lines(bytes, reference, range),
            None => line_ranges(bytes, range)
                .into_iter()
                .map(|line| (Sign::Context, line))
                .collect(),
        }
    }

    fn header(&self, side: Side) -> String {
        let name = match side {
            Side::Current => format!("CURRENT · {} (yours)", self.current_label),
            Side::Base if self.base.as_ref().is_some_and(Range::is_empty) => {
                "BASE · common ancestor · empty: both sides added lines here".to_owned()
            }
            Side::Base => "BASE · common ancestor".to_owned(),
            Side::Incoming => format!("INCOMING · {} (theirs)", self.incoming_label),
        };
        match self.reference(side) {
            Some((_, reference)) => format!("{name} · changes vs {reference}"),
            None => name,
        }
    }

    fn sides(&self) -> Vec<Side> {
        let mut sides = vec![Side::Current];
        if self.base.is_some() {
            sides.push(Side::Base);
        }
        sides.push(Side::Incoming);
        sides
    }
}

/// How a line of a side differs from what the side is compared with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sign {
    Context,
    Added,
    Removed,
}

impl Sign {
    fn mark(self) -> Span<'static> {
        match self {
            Self::Context => Span::raw(" "),
            Self::Added => Span::styled("+", Style::new().fg(Color::Green)),
            Self::Removed => Span::styled("-", Style::new().fg(Color::Red)),
        }
    }

    fn style(self) -> Style {
        match self {
            Self::Context => Style::new(),
            Self::Added => Style::new().fg(Color::Green),
            Self::Removed => Style::new().fg(Color::Red),
        }
    }
}

/// One row of the whole-file view.
enum Row {
    /// A line outside every conflict.
    Text(Range<usize>),
    /// A section header, the end of a conflict, or the note shown above a
    /// decided conflict.
    Marker {
        hunk: usize,
        side: Option<Side>,
        text: String,
    },
    /// A line of one side of an undecided conflict, as a diff line.
    Side {
        hunk: usize,
        side: Side,
        sign: Sign,
        line: Range<usize>,
    },
    /// A line a decision keeps.
    Kept {
        hunk: usize,
        side: Side,
        line: Range<usize>,
    },
}

impl Row {
    fn hunk(&self) -> Option<usize> {
        match self {
            Self::Text(_) => None,
            Self::Marker { hunk, .. } | Self::Side { hunk, .. } | Self::Kept { hunk, .. } => {
                Some(*hunk)
            }
        }
    }
}

pub struct Conflict {
    pub path: PathBuf,
    original: Vec<u8>,
    index_entries: Vec<u8>,
    hunks: Vec<Hunk>,
    nav: Navigation,
    /// The side of the selected conflict that Space keeps.
    side: Side,
    /// Earlier choices, newest last, for `z`; one entry per key press.
    history: Vec<Vec<(usize, Option<Choice>)>>,
    /// Side by side (Tab) instead of the whole file.
    split: bool,
    rows: Vec<Row>,
    /// First row of each conflict in `rows`.
    starts: Vec<usize>,
    offset: usize,
    /// Scroll the selected conflict into view at the next draw.
    follow: bool,
    /// Esc was pressed once with unsaved choices.
    confirm_close: bool,
    /// `F`: move freely through the whole file line by line; the conflict
    /// under the cursor is the one the keys decide.
    free: bool,
    /// The row under the cursor in free mode.
    cursor: usize,
    /// Rows of the file view at the last draw, for paging.
    height: usize,
    /// `/`: the query, and whether it is still being typed.
    search: Option<(String, bool)>,
    /// Byte offset of each line start in `original`, for line numbers.
    line_starts: Vec<usize>,
    pub notice: Option<String>,
    /// What is being resolved and how far along, such as
    /// `Merge branch 'feature' · file 2/7`; set by the repository view.
    pub context: Option<String>,
}

pub enum Action {
    Stay,
    Close,
    Save,
    /// Save any choices, then open the file in the editor.
    Edit,
    /// Run `git mergetool` on the file.
    MergeTool,
    /// Save any choices, then open the next (`true`) or previous
    /// conflicted file.
    Step(bool),
}

/// What a save wrote.
pub struct Saved {
    pub original: Vec<u8>,
    pub written: Vec<u8>,
    /// Conflicts still marked in the file.
    pub remaining: usize,
}

impl Conflict {
    pub fn load(root: &Path, path: &Path) -> io::Result<Self> {
        let target = worktree_file(root, path)?;
        let index_entries = index_entries(root, path)?;
        if index_entries.is_empty() {
            return Err(io::Error::other("The file is no longer unmerged"));
        }
        let original = fs::read(target)?;
        let hunks = parse_hunks(&original, marker_width(root, path)?)?;
        if hunks.is_empty() {
            return Err(io::Error::other(
                "No conflict markers remain; stage the file after reviewing it",
            ));
        }
        Ok(Self::new(path.to_owned(), original, index_entries, hunks))
    }

    fn new(path: PathBuf, original: Vec<u8>, index_entries: Vec<u8>, hunks: Vec<Hunk>) -> Self {
        let mut nav = Navigation::default();
        nav.select(0, hunks.len());
        let mut conflict = Self {
            path,
            original,
            index_entries,
            hunks,
            nav,
            side: Side::Current,
            history: Vec::new(),
            split: false,
            rows: Vec::new(),
            starts: Vec::new(),
            offset: 0,
            follow: true,
            confirm_close: false,
            free: false,
            cursor: 0,
            height: 20,
            search: None,
            line_starts: Vec::new(),
            notice: None,
            context: None,
        };
        conflict.line_starts = std::iter::once(0)
            .chain(
                conflict
                    .original
                    .iter()
                    .enumerate()
                    .filter(|(_, byte)| **byte == b'\n')
                    .map(|(index, _)| index + 1),
            )
            .collect();
        conflict.layout();
        conflict
    }

    fn selected(&self) -> usize {
        self.nav.state.selected().unwrap_or_default()
    }

    fn decided(&self) -> usize {
        self.hunks
            .iter()
            .filter(|hunk| hunk.choice.is_some())
            .count()
    }

    /// Whether any conflict has a choice that is not saved yet.
    pub fn dirty(&self) -> bool {
        self.decided() > 0
    }

    /// The file with every decided conflict replaced by its choice and the
    /// undecided ones left as they are, markers included.
    fn resolved_contents(&self) -> Vec<u8> {
        let mut output = Vec::with_capacity(self.original.len());
        let mut previous = 0;
        for hunk in &self.hunks {
            output.extend_from_slice(&self.original[previous..hunk.marked.start]);
            match hunk.choice {
                None => output.extend_from_slice(&self.original[hunk.marked.clone()]),
                Some(choice) => {
                    for &side in choice.sides() {
                        if let Some(range) = hunk.range(side) {
                            output.extend_from_slice(&self.original[range]);
                        }
                    }
                }
            }
            previous = hunk.marked.end;
        }
        output.extend_from_slice(&self.original[previous..]);
        output
    }

    /// Write the choices made so far, returning what the file held before
    /// so the save can be undone.
    pub fn save(&self, root: &Path) -> io::Result<Saved> {
        if !self.dirty() {
            return Err(io::Error::other("Choose a side for a conflict first"));
        }
        let resolution = self.resolved_contents();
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
        Ok(Saved {
            original: self.original.clone(),
            written: resolution,
            remaining: self.hunks.len() - self.decided(),
        })
    }

    /// The wheel scrolls the view.
    pub fn scroll(&mut self, lines: i16) {
        self.follow = false;
        self.offset = self.offset.saturating_add_signed(isize::from(lines));
    }

    /// Record and apply choices for several conflicts as one undo step.
    fn choose(&mut self, changes: Vec<(usize, Option<Choice>)>) {
        let previous: Vec<_> = changes
            .iter()
            .map(|&(index, _)| (index, self.hunks[index].choice))
            .collect();
        if changes
            .iter()
            .zip(&previous)
            .all(|(change, before)| change.1 == before.1)
        {
            return;
        }
        for (index, choice) in changes {
            self.hunks[index].choice = choice;
        }
        self.history.push(previous);
        self.layout();
    }

    /// After deciding the selected conflict, move to the next undecided one.
    fn advance(&mut self) {
        let len = self.hunks.len();
        let current = self.selected();
        if let Some(next) = (1..len)
            .map(|step| (current + step) % len)
            .find(|&index| self.hunks[index].choice.is_none())
        {
            self.select(next);
        }
    }

    fn select(&mut self, index: usize) {
        self.select_hunk(index);
        self.follow = true;
        if self.free {
            self.cursor = self.starts.get(index).copied().unwrap_or(self.cursor);
        }
    }

    /// Make `index` the conflict the keys decide, without moving the view.
    fn select_hunk(&mut self, index: usize) {
        self.nav.select(index, self.hunks.len());
        let sides = self.hunks[self.selected()].sides();
        if !sides.contains(&self.side) {
            self.side = Side::Current;
        }
    }

    /// The 1-based line of the file on disk (markers included, as your
    /// editor shows it) where `line` starts.
    fn line_number(&self, line: &Range<usize>) -> usize {
        self.line_starts
            .partition_point(|&start| start <= line.start)
            .max(1)
    }

    /// Move the free-mode cursor by `rows`, selecting the conflict it lands
    /// in.
    fn move_cursor(&mut self, rows: isize) {
        let last = self.rows.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(rows).min(last);
        if let Some(hunk) = self.rows.get(self.cursor).and_then(Row::hunk)
            && hunk != self.selected()
        {
            self.select_hunk(hunk);
        }
    }

    /// `F`: toggle between jumping conflict to conflict and moving freely
    /// through the whole file.
    fn toggle_free(&mut self) {
        self.free = !self.free;
        self.split = false;
        if self.free {
            self.cursor = self
                .starts
                .get(self.selected())
                .copied()
                .unwrap_or_default();
        } else if let Some(hunk) = self.rows.get(self.cursor).and_then(Row::hunk) {
            self.select(hunk);
        }
        self.follow = true;
    }

    /// The text of a row, for searching.
    fn row_text(&self, row: &Row) -> String {
        match row {
            Row::Text(line) | Row::Side { line, .. } | Row::Kept { line, .. } => self.text(line),
            Row::Marker { text, .. } => text.clone(),
        }
    }

    /// Move the cursor to the next (or previous) row matching the search,
    /// wrapping around; matches can be anywhere, so this moves freely.
    fn jump_to_match(&mut self, forward: bool, include_current: bool) {
        let Some(query) = self
            .search
            .as_ref()
            .map(|(query, _)| query.to_lowercase())
            .filter(|query| !query.is_empty())
        else {
            return;
        };
        if !self.free {
            self.toggle_free();
        }
        let len = self.rows.len();
        let start = usize::from(!include_current);
        let found = (start..len + start)
            .map(|step| {
                if forward {
                    (self.cursor + step) % len
                } else {
                    (self.cursor + len - step % len) % len
                }
            })
            .find(|&index| {
                self.row_text(&self.rows[index])
                    .to_lowercase()
                    .contains(&query)
            });
        let matches = self
            .rows
            .iter()
            .filter(|row| self.row_text(row).to_lowercase().contains(&query))
            .count();
        match found {
            Some(index) => {
                let delta = isize::try_from(index).unwrap_or(isize::MAX)
                    - isize::try_from(self.cursor).unwrap_or(isize::MAX);
                self.move_cursor(delta);
                // Put the match a third down the view.
                self.offset = self.cursor.saturating_sub(self.height / 3);
                self.notice = Some(format!(
                    "/{query} · {matches} matching lines · n/N next/previous · Esc clear"
                ));
            }
            None => self.notice = Some(format!("/{query} · no matches")),
        }
    }

    /// Keys while a search is typed; returns whether the key was used.
    fn handle_search(&mut self, key: KeyEvent) -> bool {
        let Some((query, typing)) = &mut self.search else {
            return false;
        };
        if *typing {
            match key.code {
                KeyCode::Esc => self.search = None,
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
            return true;
        }
        match (key.code, typed_character(key)) {
            (KeyCode::Esc, _) => self.search = None,
            (_, Some(ch @ ('n' | 'N'))) => self.jump_to_match(ch == 'n', false),
            _ => return false,
        }
        true
    }

    /// Keys of free mode; `None` lets the usual conflict keys handle it.
    fn handle_free(&mut self, key: KeyEvent) -> Option<Action> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let page = isize::try_from(self.height.max(1)).unwrap_or(20);
        let typed = typed_character(key);
        match (key.code, typed) {
            (KeyCode::Down, _) | (_, Some('j')) => self.move_cursor(1),
            (KeyCode::Up, _) | (_, Some('k')) => self.move_cursor(-1),
            (_, Some('J')) => self.move_cursor(5),
            (_, Some('K')) => self.move_cursor(-5),
            (KeyCode::PageDown, _) => self.move_cursor(page),
            (KeyCode::PageUp, _) => self.move_cursor(-page),
            (KeyCode::Char('d'), _) if control => self.move_cursor(page / 2),
            (KeyCode::Char('u'), _) if control => self.move_cursor(-page / 2),
            (KeyCode::Home, _) | (_, Some('g')) => self.move_cursor(-isize::MAX),
            (KeyCode::End, _) | (_, Some('G')) => self.move_cursor(isize::MAX),
            // Deciding needs the cursor on a conflict.
            (_, Some(' ' | 'o' | 't' | 'b' | 'r' | 'a' | 'x' | 'u' | 'h' | 'l'))
            | (KeyCode::Left | KeyCode::Right, _)
                if self.rows.get(self.cursor).and_then(Row::hunk).is_none() =>
            {
                self.notice =
                    Some("Move onto a conflict first (n/N jump to the next/previous one)".into());
            }
            _ => return None,
        }
        Some(Action::Stay)
    }

    fn move_side(&mut self, forward: bool) {
        let sides = self.hunks[self.selected()].sides();
        let position = sides
            .iter()
            .position(|&side| side == self.side)
            .unwrap_or_default();
        let next = if forward {
            (position + 1).min(sides.len() - 1)
        } else {
            position.saturating_sub(1)
        };
        self.side = sides[next];
    }

    pub fn handle(&mut self, key: KeyEvent) -> Action {
        let confirm_close = std::mem::take(&mut self.confirm_close);
        self.notice = None;
        if self.handle_search(key) {
            return Action::Stay;
        }
        if typed_character(key) == Some('/') {
            self.search = Some((String::new(), true));
            return Action::Stay;
        }
        if typed_character(key) == Some('F') {
            self.toggle_free();
            return Action::Stay;
        }
        if self.free
            && let Some(action) = self.handle_free(key)
        {
            return action;
        }
        let index = self.selected();
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc if self.dirty() && !confirm_close => {
                self.confirm_close = true;
                self.notice = Some(format!(
                    "{} unsaved choice(s): Esc again to discard them, Enter to save",
                    self.decided()
                ));
            }
            KeyCode::Esc => return Action::Close,
            KeyCode::Enter => return Action::Save,
            KeyCode::Tab => {
                self.split = !self.split;
                self.free = false;
                self.follow = true;
            }
            KeyCode::Left => self.move_side(false),
            KeyCode::Right => self.move_side(true),
            KeyCode::PageUp => self.scroll(-12),
            KeyCode::PageDown => self.scroll(12),
            KeyCode::Char('u') if control => self.scroll(-12),
            KeyCode::Char('d') if control => self.scroll(12),
            _ => match typed_character(key) {
                Some('h') => self.move_side(false),
                Some('l') => self.move_side(true),
                Some('J') => self.scroll(1),
                Some('K') => self.scroll(-1),
                Some('n') => self.select((index + 1) % self.hunks.len()),
                Some('N' | 'p') => {
                    self.select((index + self.hunks.len() - 1) % self.hunks.len());
                }
                Some(character @ (' ' | 'o' | 't' | 'b' | 'r' | 'a' | 'x')) => {
                    let choice = match character {
                        ' ' => self.side.choice(),
                        'o' => Choice::Current,
                        't' => Choice::Incoming,
                        'b' => Choice::Both,
                        'r' => Choice::BothReversed,
                        'a' => Choice::Base,
                        _ => Choice::Neither,
                    };
                    if choice == Choice::Base && self.hunks[index].base.is_none() {
                        self.notice = Some(
                            "No base in these markers; set merge.conflictStyle to zdiff3 to see it"
                                .into(),
                        );
                    } else {
                        self.choose(vec![(index, Some(choice))]);
                        self.advance();
                    }
                }
                Some(character @ ('O' | 'T')) => {
                    let choice = if character == 'O' {
                        Choice::Current
                    } else {
                        Choice::Incoming
                    };
                    self.choose((0..self.hunks.len()).map(|i| (i, Some(choice))).collect());
                }
                Some('u') => self.choose(vec![(index, None)]),
                Some('U') => self.choose((0..self.hunks.len()).map(|i| (i, None)).collect()),
                Some('z') => match self.history.pop() {
                    Some(previous) => {
                        let first = previous.first().map(|&(i, _)| i);
                        for (i, choice) in previous {
                            self.hunks[i].choice = choice;
                        }
                        self.layout();
                        if let Some(first) = first.filter(|_| self.hunks.len() > 1) {
                            self.select(first);
                        }
                    }
                    None => self.notice = Some("Nothing to undo".into()),
                },
                Some('e') => return Action::Edit,
                Some(']') => return Action::Step(true),
                Some('[') => return Action::Step(false),
                Some('M') if self.dirty() => {
                    self.notice = Some(
                        "Save (Enter) or clear (U) your choices before opening the merge tool"
                            .into(),
                    );
                }
                Some('M') => return Action::MergeTool,
                _ => {
                    if self.nav.handle(key, self.hunks.len()) {
                        self.select(self.selected());
                    }
                }
            },
        }
        Action::Stay
    }

    /// Rebuild the rows of the whole-file view after a choice changed.
    fn layout(&mut self) {
        let mut rows = Vec::new();
        let mut starts = Vec::with_capacity(self.hunks.len());
        let mut previous = 0;
        let lines = |range: Range<usize>| line_ranges(&self.original, range).into_iter();
        for (number, hunk) in self.hunks.iter().enumerate() {
            rows.extend(lines(previous..hunk.marked.start).map(Row::Text));
            starts.push(rows.len());
            match hunk.choice {
                Some(choice) => {
                    rows.push(Row::Marker {
                        hunk: number,
                        side: None,
                        text: format!("✓ {} · u to undecide", choice.label()),
                    });
                    for &side in choice.sides() {
                        if let Some(range) = hunk.range(side) {
                            rows.extend(lines(range).map(|line| Row::Kept {
                                hunk: number,
                                side,
                                line,
                            }));
                        }
                    }
                }
                None => {
                    for side in hunk.sides() {
                        rows.push(Row::Marker {
                            hunk: number,
                            side: Some(side),
                            text: hunk.header(side),
                        });
                        rows.extend(hunk.diff(&self.original, side).into_iter().map(
                            |(sign, line)| Row::Side {
                                hunk: number,
                                side,
                                sign,
                                line,
                            },
                        ));
                    }
                    rows.push(Row::Marker {
                        hunk: number,
                        side: None,
                        text: format!("end of conflict {}", number + 1),
                    });
                }
            }
            previous = hunk.marked.end;
        }
        rows.extend(lines(previous..self.original.len()).map(Row::Text));
        self.rows = rows;
        self.starts = starts;
        if self.free {
            self.cursor = self
                .starts
                .get(self.selected())
                .copied()
                .unwrap_or(self.cursor)
                .min(self.rows.len().saturating_sub(1));
        }
    }

    fn text(&self, line: &Range<usize>) -> String {
        let text = String::from_utf8_lossy(&self.original[line.clone()]);
        let text = text.trim_end_matches(['\n', '\r']).replace('\t', "    ");
        git::label(&text)
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let theme = crate::theme::get();
        let index = self.selected();
        let [title, body, notice, guide] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(area);
        let hunk = &self.hunks[index];
        let state = match hunk.choice {
            None => "undecided".to_owned(),
            Some(choice) => choice.label().to_owned(),
        };
        let left = self.hunks.len() - self.decided();
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    format!(" Resolve {} ", git::label(&self.path.to_string_lossy())),
                    Style::new().add_modifier(Modifier::BOLD),
                ),
                Span::raw(if self.hunks.len() == 1 {
                    format!("· {state}")
                } else {
                    format!(
                        "· conflict {}/{} {state} · {left} open",
                        index + 1,
                        self.hunks.len(),
                    )
                }),
                Span::styled(
                    self.context
                        .as_ref()
                        .map_or_else(String::new, |context| format!(" · {context}")),
                    Style::new().fg(Color::Cyan),
                ),
                Span::styled(
                    if self.dirty() { " · unsaved" } else { "" },
                    Style::new().fg(Color::Yellow),
                ),
            ])),
            title,
        );
        if self.split {
            self.draw_split(frame, body);
        } else {
            self.draw_file(frame, body);
        }
        let typing = self
            .search
            .as_ref()
            .filter(|(_, typing)| *typing)
            .map(|(query, _)| format!("/{}▏ Enter find · Esc cancel", git::label(query)));
        let notice_text = typing.clone().or_else(|| self.notice.clone()).unwrap_or_else(|| {
            format!(
                " Space keeps the highlighted side ({}) · + added, - removed vs the side it is compared with",
                self.side.name()
            )
        });
        let notice_style = if typing.is_some() {
            Style::new().fg(Color::Cyan)
        } else if self.notice.is_some() {
            Style::new().fg(Color::Yellow)
        } else {
            theme.options_text
        };
        frame.render_widget(
            Paragraph::new(format!(" {}", notice_text.trim_start())).style(notice_style),
            notice,
        );
        frame.render_widget(
            Paragraph::new(crate::fit_keys(
                if self.free {
                    &[
                        "j/k line",
                        "n/N conflict",
                        "/ search",
                        "Space/o/t/b pick here",
                        "F back to jumping",
                        "Ctrl+D/U page",
                        "g/G top/bottom",
                        "Enter save",
                        "]/[ next/prev file",
                    ]
                } else {
                    &[
                        "j/k conflict",
                        "h/l side",
                        "Space pick",
                        "o/t/b current/incoming/both",
                        "F move freely",
                        "/ search",
                        "]/[ next/prev file",
                        "Enter save",
                        "z undo",
                        "O/T all",
                        "Tab split",
                        "e edit",
                    ]
                },
                guide.width,
            ))
            .style(theme.options_text),
            guide,
        );
    }

    fn draw_file(&mut self, frame: &mut Frame, area: Rect) {
        let theme = crate::theme::get();
        let block = theme
            .block()
            .border_style(theme.border_style(true, false))
            .title(if self.free {
                " Merged file · moving freely (F to jump between conflicts) "
            } else {
                " Merged file "
            });
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let height = usize::from(inner.height);
        self.height = height.max(1);
        let index = self.selected();
        if self.follow {
            self.follow = false;
            let start = if self.free {
                self.cursor
            } else {
                self.starts.get(index).copied().unwrap_or_default()
            };
            self.offset = start.saturating_sub(height / 3);
        }
        if self.free {
            // Keep the cursor on screen.
            if self.cursor < self.offset {
                self.offset = self.cursor;
            } else if self.cursor >= self.offset + height {
                self.offset = self.cursor + 1 - height;
            }
        }
        self.offset = self.offset.min(self.rows.len().saturating_sub(height));
        let number_width = self.line_starts.len().to_string().len();
        let query = self
            .search
            .as_ref()
            .map(|(query, _)| query.to_lowercase())
            .filter(|query| !query.is_empty());
        let lines: Vec<Line> = self
            .rows
            .iter()
            .enumerate()
            .skip(self.offset)
            .take(height)
            .map(|(row_index, row)| {
                let number = match row {
                    Row::Text(line) | Row::Side { line, .. } | Row::Kept { line, .. } => {
                        format!("{:>number_width$} ", self.line_number(line))
                    }
                    Row::Marker { .. } => " ".repeat(number_width + 1),
                };
                (row_index, number, row)
            })
            .map(|(row_index, number, row)| {
                let line = self.file_row(row, index);
                let mut spans = vec![Span::styled(number, Style::new().fg(Color::DarkGray))];
                spans.extend(line.spans);
                let mut line = Line::from(spans);
                if let Some(query) = &query {
                    line = git::highlight(line, query);
                }
                if self.free && row_index == self.cursor {
                    line = line.style(theme.selected_line);
                }
                line
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), inner);
    }

    /// One row of the whole-file view, without its line number.
    fn file_row(&self, row: &Row, index: usize) -> Line<'static> {
        let selected = row.hunk() == Some(index);
        // Tag letter, bar (▶ on the side Space keeps), change mark.
        let gutter = |side: Option<Side>, sign: Span<'static>| {
            let color = side.map_or(Color::DarkGray, Side::color);
            let bar = match (selected, side) {
                (true, Some(side)) if side == self.side => "▶",
                (true, _) => "┃",
                _ => "│",
            };
            vec![
                Span::styled(
                    side.map_or(" ", Side::tag),
                    Style::new().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::styled(bar, Style::new().fg(color)),
                sign,
                Span::raw(" "),
            ]
        };
        match row {
            Row::Text(line) => Line::from(vec![Span::raw("    "), Span::raw(self.text(line))]),
            Row::Marker { text, side, hunk } => {
                let decided = self.hunks[*hunk].choice.is_some();
                let mut style = Style::new().fg(side.map_or(Color::DarkGray, Side::color));
                if side.is_some() || selected {
                    style = style.add_modifier(Modifier::BOLD);
                }
                if selected && *side == Some(self.side) {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                if decided {
                    style = style.fg(Color::Green).add_modifier(Modifier::ITALIC);
                }
                let mut spans = gutter(*side, Span::raw(" "));
                spans.push(Span::styled(format!(" {} ", git::label(text)), style));
                Line::from(spans)
            }
            Row::Side {
                side, sign, line, ..
            } => {
                let mut style = sign.style();
                if selected && *side == self.side {
                    style = style.add_modifier(Modifier::BOLD);
                }
                let mut spans = gutter(Some(*side), sign.mark());
                spans.push(Span::styled(self.text(line), style));
                Line::from(spans)
            }
            Row::Kept { side, line, .. } => Line::from(vec![
                Span::styled(
                    side.tag(),
                    Style::new().fg(side.color()).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    if selected { "┃✓ " } else { "│✓ " },
                    Style::new().fg(side.color()),
                ),
                Span::raw(self.text(line)),
            ]),
        }
    }

    fn draw_split(&mut self, frame: &mut Frame, area: Rect) {
        let theme = crate::theme::get();
        let hunk = &self.hunks[self.selected()];
        let sides = if area.width >= 120 {
            hunk.sides()
        } else {
            vec![Side::Current, Side::Incoming]
        };
        let areas = Layout::horizontal(vec![Constraint::Fill(1); sides.len()]).split(area);
        let height = usize::from(area.height.saturating_sub(2));
        let max_lines = sides
            .iter()
            .map(|&side| hunk.diff(&self.original, side).len())
            .max()
            .unwrap_or_default();
        if self.follow {
            self.follow = false;
            self.offset = 0;
        }
        self.offset = self.offset.min(max_lines.saturating_sub(height));
        for (&side, &area) in sides.iter().zip(areas.iter()) {
            let name = format!(" {} ", hunk.header(side));
            let highlighted = side == self.side;
            let mut border = Style::new().fg(side.color());
            if highlighted {
                border = border.add_modifier(Modifier::BOLD);
            }
            let title = if highlighted {
                border.add_modifier(Modifier::REVERSED)
            } else {
                border
            };
            let text: Vec<Line> = hunk
                .diff(&self.original, side)
                .iter()
                .skip(self.offset)
                .map(|(sign, line)| {
                    Line::from(vec![
                        sign.mark(),
                        Span::raw(" "),
                        Span::styled(self.text(line), sign.style()),
                    ])
                })
                .collect();
            frame.render_widget(
                Paragraph::new(text).block(
                    theme
                        .block()
                        .border_style(border)
                        .title(Span::styled(name, title)),
                ),
                area,
            );
        }
    }
}

/// Lines of `new` as a diff against `old`: kept lines, lines of `old` that
/// `new` removed (byte ranges into `old`), and lines it added. A longest
/// common subsequence of whole lines, as conflict sections are short; huge
/// ones fall back to removing every old line and adding every new one.
fn diff_lines(bytes: &[u8], old: Range<usize>, new: Range<usize>) -> Vec<(Sign, Range<usize>)> {
    let old = line_ranges(bytes, old);
    let new = line_ranges(bytes, new);
    let text = |line: &Range<usize>| {
        let line = &bytes[line.clone()];
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        line.strip_suffix(b"\r").unwrap_or(line)
    };
    let (n, m) = (old.len(), new.len());
    if n.saturating_mul(m) > 4_000_000 {
        return old
            .into_iter()
            .map(|line| (Sign::Removed, line))
            .chain(new.into_iter().map(|line| (Sign::Added, line)))
            .collect();
    }
    // lengths[i][j]: common lines of old[i..] and new[j..].
    let mut lengths = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lengths[i][j] = if text(&old[i]) == text(&new[j]) {
                lengths[i + 1][j + 1] + 1
            } else {
                lengths[i + 1][j].max(lengths[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut rows = Vec::with_capacity(n + m);
    while i < n || j < m {
        if i < n && j < m && text(&old[i]) == text(&new[j]) {
            rows.push((Sign::Context, new[j].clone()));
            i += 1;
            j += 1;
        } else if i < n && (j == m || lengths[i + 1][j] >= lengths[i][j + 1]) {
            rows.push((Sign::Removed, old[i].clone()));
            i += 1;
        } else {
            rows.push((Sign::Added, new[j].clone()));
            j += 1;
        }
    }
    rows
}

/// The byte ranges of the lines in `range`, newlines included.
fn line_ranges(bytes: &[u8], range: Range<usize>) -> Vec<Range<usize>> {
    let mut end = range.start;
    bytes[range]
        .split_inclusive(|&byte| byte == b'\n')
        .map(|line| {
            let start = end;
            end += line.len();
            start..end
        })
        .collect()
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
    parse_hunks(&bytes, width).is_ok_and(|hunks| hunks.is_empty())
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
        current_label: String,
        current_start: usize,
        current_end: Option<usize>,
        base_start: Option<usize>,
        divider: Option<usize>,
        incoming_start: Option<usize>,
    }
    let invalid =
        || io::Error::other("Incomplete or nested conflict markers; use an external merge tool");
    let label = |rest: &[u8]| String::from_utf8_lossy(rest).trim().to_owned();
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
                    current_label: label(rest),
                    current_start: end,
                    current_end: None,
                    base_start: None,
                    divider: None,
                    incoming_start: None,
                })
            }
            (b'|', Some(hunk)) if hunk.current_end.is_none() => {
                hunk.current_end = Some(start);
                hunk.base_start = Some(end);
            }
            (b'=', Some(hunk)) if hunk.incoming_start.is_none() => {
                hunk.current_end.get_or_insert(start);
                hunk.divider = Some(start);
                hunk.incoming_start = Some(end);
            }
            (b'>', Some(hunk)) if hunk.incoming_start.is_some() => {
                let current_end = hunk.current_end.ok_or_else(invalid)?;
                let incoming_start = hunk.incoming_start.ok_or_else(invalid)?;
                // diff3/zdiff3: the base runs from after `|||||||` to `=======`.
                let base = hunk
                    .base_start
                    .zip(hunk.divider)
                    .map(|(base_start, divider)| base_start..divider);
                hunks.push(Hunk {
                    marked: hunk.start..end,
                    current: hunk.current_start..current_end,
                    base,
                    incoming: incoming_start..start,
                    current_label: std::mem::take(&mut hunk.current_label),
                    incoming_label: label(rest),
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

    fn conflict(original: &[u8], width: usize) -> Conflict {
        let hunks = parse_hunks(original, width).unwrap();
        Conflict::new(PathBuf::from("file"), original.to_vec(), Vec::new(), hunks)
    }

    #[test]
    fn resolves_diff3_without_rewriting_unrelated_bytes() {
        let original = b"start\r\n<<<<<<<<< HEAD\r\ncurrent\r\n||||||||| base\r\nancestor\r\n=========\r\nincoming\r\n>>>>>>>>> other\r\nend";
        let mut conflict = conflict(original, 9);
        assert_eq!(conflict.hunks.len(), 1);
        let hunk = &conflict.hunks[0];
        assert_eq!(&original[hunk.current.clone()], b"current\r\n");
        assert_eq!(&original[hunk.base.clone().unwrap()], b"ancestor\r\n");
        assert_eq!(&original[hunk.incoming.clone()], b"incoming\r\n");
        assert_eq!(hunk.current_label, "HEAD");
        assert_eq!(hunk.incoming_label, "other");
        for (choice, expected) in [
            (Choice::Both, &b"start\r\ncurrent\r\nincoming\r\nend"[..]),
            (Choice::BothReversed, b"start\r\nincoming\r\ncurrent\r\nend"),
            (Choice::Base, b"start\r\nancestor\r\nend"),
            (Choice::Neither, b"start\r\nend"),
        ] {
            conflict.hunks[0].choice = Some(choice);
            assert_eq!(conflict.resolved_contents(), expected);
        }
        assert!(parse_hunks(b"<<<<<<< HEAD\ncurrent\n=======\nincoming\n", 7).is_err());
    }

    #[test]
    fn saves_partial_choices_and_keeps_undecided_markers() {
        let original = b"a\n<<<<<<< HEAD\none\n=======\nuno\n>>>>>>> es\nb\n<<<<<<< HEAD\ntwo\n=======\ndos\n>>>>>>> es\nc\n";
        let mut conflict = conflict(original, 7);
        assert_eq!(conflict.hunks.len(), 2);
        assert!(conflict.hunks[0].base.is_none());
        assert!(!conflict.dirty());
        // Space keeps the highlighted side and moves to the next conflict.
        conflict.handle(KeyEvent::from(KeyCode::Char('l')));
        conflict.handle(KeyEvent::from(KeyCode::Char(' ')));
        assert_eq!(conflict.hunks[0].choice, Some(Choice::Incoming));
        assert_eq!(conflict.selected(), 1);
        assert_eq!(
            conflict.resolved_contents(),
            b"a\nuno\nb\n<<<<<<< HEAD\ntwo\n=======\ndos\n>>>>>>> es\nc\n"
        );
        // All current, then undo back to the single choice.
        conflict.handle(KeyEvent::from(KeyCode::Char('O')));
        assert_eq!(conflict.resolved_contents(), b"a\none\nb\ntwo\nc\n");
        conflict.handle(KeyEvent::from(KeyCode::Char('z')));
        assert_eq!(conflict.hunks[0].choice, Some(Choice::Incoming));
        assert_eq!(conflict.hunks[1].choice, None);
        // The base is refused without diff3 markers.
        conflict.handle(KeyEvent::from(KeyCode::Char('a')));
        assert_eq!(conflict.hunks[1].choice, None);
        // Esc with unsaved choices asks first.
        assert!(matches!(
            conflict.handle(KeyEvent::from(KeyCode::Esc)),
            Action::Stay
        ));
        assert!(matches!(
            conflict.handle(KeyEvent::from(KeyCode::Esc)),
            Action::Close
        ));
    }

    #[test]
    fn diffs_lines_against_the_reference() {
        let bytes = b"a\nb\nc\na\nB\nc\nd\n";
        let diff = diff_lines(bytes, 0..6, 6..bytes.len());
        let signs: Vec<_> = diff
            .iter()
            .map(|(sign, line)| (*sign, &bytes[line.clone()]))
            .collect();
        assert_eq!(
            signs,
            [
                (Sign::Context, &b"a\n"[..]),
                (Sign::Removed, b"b\n"),
                (Sign::Added, b"B\n"),
                (Sign::Context, b"c\n"),
                (Sign::Added, b"d\n"),
            ]
        );
    }

    #[test]
    fn free_mode_moves_by_line_and_picks_the_conflict_under_the_cursor() {
        let original =
            b"a\n<<<<<<< HEAD\none\n=======\nuno\n>>>>>>> es\nb\n<<<<<<< HEAD\ntwo\n=======\ndos\n>>>>>>> es\nc\n";
        let mut conflict = conflict(original, 7);
        let key = |ch| KeyEvent::from(KeyCode::Char(ch));
        conflict.handle(key('F'));
        assert!(conflict.free);
        // Top of the file is plain text: picking is refused.
        conflict.handle(key('g'));
        conflict.handle(key('t'));
        assert!(conflict.hunks.iter().all(|hunk| hunk.choice.is_none()));
        // `/dos` lands in the second conflict, so `t` decides that one.
        conflict.handle(key('/'));
        for ch in "dos".chars() {
            conflict.handle(key(ch));
        }
        conflict.handle(KeyEvent::from(KeyCode::Enter));
        assert_eq!(conflict.selected(), 1);
        conflict.handle(KeyEvent::from(KeyCode::Esc));
        conflict.handle(key('t'));
        assert_eq!(conflict.hunks[1].choice, Some(Choice::Incoming));
        assert_eq!(conflict.hunks[0].choice, None);
        // Line numbers follow the file on disk, markers included.
        assert_eq!(
            conflict.line_number(&(original.len() - 2..original.len())),
            13
        );
    }

    #[test]
    fn whole_file_rows_show_decisions_inline() {
        let original = b"a\n<<<<<<< HEAD\none\n||||||| base\nzero\n=======\nuno\n>>>>>>> es\nb\n";
        let mut conflict = conflict(original, 7);
        // a, CURRENT, -zero, +one, BASE, zero, INCOMING, -zero, +uno, end, b
        assert_eq!(conflict.rows.len(), 11);
        assert!(matches!(
            conflict.rows[2],
            Row::Side {
                side: Side::Current,
                sign: Sign::Removed,
                ..
            }
        ));
        conflict.handle(KeyEvent::from(KeyCode::Char('b')));
        // a, note, one, uno, b
        assert_eq!(conflict.rows.len(), 5);
        assert!(matches!(
            conflict.rows[2],
            Row::Kept {
                side: Side::Current,
                ..
            }
        ));
        assert!(matches!(
            conflict.rows[3],
            Row::Kept {
                side: Side::Incoming,
                ..
            }
        ));
    }
}
