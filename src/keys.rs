//! Every keyboard shortcut, by the place it works in. The `?` help screen
//! draws this list and KEYBINDINGS.md is generated from it, so the two
//! cannot drift apart: `cargo test` fails when the file is out of date, and
//! `UPDATE_KEYBINDINGS=1 cargo test` rewrites it.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::UnicodeWidthStr;

use crate::{control, typed_character};

pub struct Section {
    pub title: &'static str,
    /// Where these keys work, or how to get there.
    pub place: &'static str,
    pub keys: &'static [(&'static str, &'static str)],
}

pub const SECTIONS: &[Section] = &[
    Section {
        title: "Everywhere in a repository",
        place: "Any window, unless a popup or a text field has the keys",
        keys: &[
            ("?", "This list"),
            (
                "Alt+P, Option+P",
                "Identity profiles: switch any repository on this computer between Git identities",
            ),
            (
                "Alt+1 … Alt+5",
                "Jump to window 1 status, 2 files, 3 branches, 4 commits, 5 stash (Option+digit on macOS)",
            ),
            ("← / →", "Previous / next window"),
            (
                "Tab / Shift+Tab",
                "Next / previous list or right pane (full screen: list ⇄ right pane)",
            ),
            ("[ / ]", "Previous / next tab of the window"),
            (
                "Ctrl+W h/l/j/k",
                "Vim window moves: list, right pane, next or previous window",
            ),
            (
                "Ctrl+W w / W / p",
                "Cycle forward / backward, return to the last window",
            ),
            (
                "+ / _",
                "Bigger / smaller diff or preview: normal → half → full, shown in the title bar; Esc returns to normal first",
            ),
            (
                "j / k, ] / [ (full size)",
                "At full size (list hidden): scroll it / show the next or previous file (or commit, branch); gg/G top or bottom; in the branches window, ]/[ switch tabs instead",
            ),
            ("m", "Actions menu for the selection (type / to search it)"),
            ("p / P", "Pull / push the current branch"),
            (
                "f",
                "Fetch without merging, pushing, or pruning; branches gone on the remote are marked, not removed",
            ),
            (
                "X",
                "During a merge: abort it, or abort and reset to the remote branch (? explains)",
            ),
            (":", "Run a shell command (↑/↓ recall earlier ones)"),
            ("Ctrl+S", "Filter history by path, author, message, or date"),
            ("Alt+W", "Show or ignore whitespace changes in diffs"),
            (
                "F",
                "Show the whole file around the changes in diffs (Alt+F in the commits window)",
            ),
            ("W", "Wrap long diff lines (off at start)"),
            ("{ / }", "Less / more diff context"),
            ("Ctrl+R", "Refresh"),
            (
                "Alt+S, Option+S",
                "Settings: app and syntax themes, shown as you move over them",
            ),
            ("Esc", "Back, clear, or close"),
            ("q", "Quit or leave the repository"),
            ("Ctrl+C", "Cancel a running command, or quit"),
        ],
    },
    Section {
        title: "Lists",
        place: "Every list: files, branches, commits, menus",
        keys: &[
            ("j / k, ↓ / ↑", "Move"),
            ("12j / 12k", "Move 12 rows (digits are Vim counts)"),
            ("gg / G, < / >", "Top / bottom (also Home / End)"),
            ("12G, 12gg", "Go to row 12"),
            (", / .", "Page up / down"),
            ("J / K", "Scroll the right pane"),
            ("Ctrl+D / Ctrl+U", "Scroll the right pane further"),
            ("PgDn / PgUp", "Scroll the right pane a page"),
            (
                "Mouse",
                "Click focuses and selects, click again opens, right-click shows every action for it, wheel scrolls; click a tab name to show it; drag the list/right-pane border to resize; drag over a diff or details to copy those lines",
            ),
        ],
    },
    Section {
        title: "Status window",
        place: "Window 1 (Alt+1)",
        keys: &[
            ("Enter", "Recent repositories"),
            ("a", "Next all-branches log graph"),
            ("e / o", "Edit / open the config file"),
        ],
    },
    Section {
        title: "Files window",
        place: "Window 2 (Alt+2)",
        keys: &[
            ("Space", "Stage or unstage the file, directory, or range"),
            ("s / u", "Stage / unstage"),
            ("a", "Stage everything (unstage when all is staged)"),
            (
                "Enter",
                "Stage lines of the file (a conflict opens the resolver); folds a directory",
            ),
            (
                "c",
                "Commit the staged changes (offers to stage all when nothing is)",
            ),
            (
                "d",
                "Discard menu (also undoes the last saved conflict resolution)",
            ),
            (
                "D",
                "Reset menu: nuke, discard unstaged or untracked, mixed or hard reset",
            ),
            (
                "Ctrl+B",
                "Show only staged, unstaged, tracked, untracked, or conflicted files",
            ),
            ("v", "Select a range"),
            ("`", "Tree or flat list"),
            ("- / =", "Collapse / expand the whole tree"),
            ("/", "Search the diff; n / N next / previous match"),
            (
                "] / [",
                "On a folder or /: scroll its diff to the next / previous file; on a file with F (whole file) on: next / previous changed block",
            ),
            (
                "Tab",
                "Move into the diff: j/k scroll, ]/[ next / previous file or (F on) changed block, Esc back; Tab again goes to window 3",
            ),
            ("e", "Open the file in the editor"),
            ("B", "Blame the file"),
            (
                "O / |",
                "Open the diff in the pager / switch to the next pager",
            ),
        ],
    },
    Section {
        title: "Line staging",
        place: "Enter on a changed file",
        keys: &[
            ("j / k", "Move by line"),
            (
                "← / →, h / l",
                "Previous / next hunk (also [ / ] and { / })",
            ),
            ("v", "Select a range of lines"),
            ("Space", "Stage or unstage the selected lines"),
            ("a", "Stage or unstage the whole hunk"),
            ("Tab", "Switch between unstaged and staged changes"),
            ("/", "Search; n / N next / previous match"),
            ("Esc", "Back to the files"),
        ],
    },
    Section {
        title: "Merge conflicts",
        place: "Enter on a conflicted file: a small Vim-like editor (? or :help shows this)",
        keys: &[
            ("] / [", "Next / previous conflict"),
            (
                "co / ct",
                "Keep ours (current) / theirs (incoming) for the conflict under the cursor",
            ),
            (
                "cb / c0 / cB",
                "Keep both / neither / the base (zdiff3 markers)",
            ),
            ("h j k l, w b, 0 ^ $", "Move (counts work: 12j)"),
            ("gg / G / 42G, :42", "Top / bottom / line 42"),
            ("Ctrl+D/U, Ctrl+F/B", "Half / full page down and up"),
            (
                "H M L, zz zt zb",
                "Top / middle / bottom of the screen; scroll the cursor line",
            ),
            (
                "/ n N *",
                "Search, next / previous match, the word under the cursor",
            ),
            ("i a I A o O", "Insert mode (Esc back to normal mode)"),
            (
                "x, D, dd, cc",
                "Delete a character / to the end of the line / the line; change the line",
            ),
            ("V then d / y", "Select lines, then delete or yank them"),
            ("yy / p / P", "Yank lines / put them below / above"),
            ("u / Ctrl+R", "Undo / redo"),
            (
                ":w, Ctrl+S",
                "Write; with no conflict left it is staged and the next conflicted file opens",
            ),
            (":wq, :x, ZZ", "Write and close"),
            (":q, :q!, Esc", "Close (:q! discards unwritten changes)"),
            (
                "} / {",
                "Next / previous conflicted file (after :w; also :next / :prev)",
            ),
            (":noh", "Hide search highlights"),
            (
                ":edit / :mergetool",
                "Open the file in your editor / git mergetool",
            ),
        ],
    },
    Section {
        title: "Branches window",
        place: "Window 3 (Alt+3): Local, one tab per remote, Remotes, Tags",
        keys: &[
            (
                "[ / ]",
                "Switch tab: Local, each remote's branches (origin …), Remotes, Tags",
            ),
            ("Alt+3", "Again: next tab"),
            (
                "/",
                "Filter the tab's list as you type; Enter keeps it, Esc clears it",
            ),
            (
                "Space",
                "Check out the branch (a remote branch you have locally switches to yours; a tag as detached HEAD); on a remote in Remotes, show or hide its branches under it",
            ),
            ("n", "New branch from the selected one, and switch to it"),
            (
                "d",
                "Delete the local branch: merged only or forced (never on a remote)",
            ),
            (
                "D",
                "Delete the branch on its remote (or local and remote); never main, master, or the remote's default; confirmed in red after 2 s",
            ),
            ("Enter", "The branch's commits, or a remote's branches"),
            ("o", "The branch's commits"),
            (
                "M",
                "Merge into the current branch: merge, --no-ff, fast-forward only, squash, or rebase onto it; ? in that menu explains each",
            ),
            ("R", "Rebase onto the base marked with B in the commits"),
        ],
    },
    Section {
        title: "Commits window",
        place: "Window 4 (Alt+4): Commits and Reflog tabs",
        keys: &[
            (
                "[ / ]",
                "Switch tab: Commits or Reflog (Alt+4 again does too)",
            ),
            ("Enter", "The commit's files"),
            ("v", "Select a range of commits"),
            ("s / u", "Squash / fix up into the commit below"),
            ("Ctrl+J / Ctrl+K", "Move the commits down / up"),
            (
                "s u d e p, Ctrl+J/K",
                "On a pending rebase step: squash, fixup, drop, edit, pick, or move it",
            ),
            ("S", "Apply the fixup commits above (autosquash)"),
            ("r / R", "Reword / reword in the editor"),
            ("d", "Drop"),
            ("e", "Edit (stop a rebase at this commit)"),
            ("F", "Create a fixup commit from the staged changes"),
            ("A", "Amend this commit with the staged changes"),
            ("a", "Change the author"),
            ("t / T", "Revert / tag"),
            ("Space", "Check out the commit (detached HEAD)"),
            ("n", "New branch at the commit, and switch to it"),
            ("D", "Mark for comparison"),
            ("/", "Search; n / N next / previous match"),
            ("C / V", "Queue for cherry-pick / cherry-pick the queue"),
            ("B", "Mark as the rebase base for R in branches"),
        ],
    },
    Section {
        title: "Commit files",
        place: "Enter on a commit or a stash",
        keys: &[
            (
                "p",
                "Patch actions: apply, reverse, remove, split out, move to the index or another commit",
            ),
            ("B", "Blame the file at this commit"),
        ],
    },
    Section {
        title: "Stash window",
        place: "Window 5 (Alt+5)",
        keys: &[
            ("Space", "Apply (keep the stash)"),
            ("g", "Pop"),
            ("d", "Drop"),
            ("s", "Stash the changes, including untracked files"),
            ("Enter", "The stash's files"),
        ],
    },
    Section {
        title: "Full-screen panels",
        place: "Enter on a window's selection, or w worktrees, r remotes, S submodules (b, t, z, L focus their window)",
        keys: &[
            ("/", "Filter (search in commit lists)"),
            ("Enter", "Keep the filter, or open the selection"),
            (
                "Tab",
                "Move into the right pane: j/k J/K scroll, ]/[ next / previous file (then item), / search, Esc back",
            ),
            ("+ / _", "Bigger / smaller detail pane"),
            ("Esc", "Clear, or back to the overview"),
        ],
    },
    Section {
        title: "Commit message",
        place: "c in the files window",
        keys: &[
            ("Tab", "Switch between subject and description"),
            ("Enter / Ctrl+S", "Commit"),
            ("Ctrl+E", "Continue in Git's editor"),
            ("Ctrl+G", "Co-author and clipboard menu"),
            ("Esc", "Close and keep the draft"),
        ],
    },
    Section {
        title: "Interactive rebase plan",
        place: "Rebase actions from the m menu",
        keys: &[
            ("j / k", "Move"),
            ("J / K", "Reorder"),
            ("p r e s f d", "Pick, reword, edit, squash, fixup, drop"),
        ],
    },
    Section {
        title: "Blame",
        place: "B on a file",
        keys: &[
            ("Enter", "Blame the version before that line's commit"),
            ("Esc", "Step forward again, then close"),
            ("/", "Search"),
        ],
    },
    Section {
        title: "Popups and menus",
        place: "Actions menu, prompts, confirmations",
        keys: &[
            ("y / Enter", "Confirm or choose"),
            ("/", "Search the actions menu"),
            ("Esc", "Close"),
            (
                "Mouse",
                "Wheel moves, click selects, click again chooses, click outside closes",
            ),
        ],
    },
    Section {
        title: "Workspace",
        place: "The overview of several repositories",
        keys: &[
            ("?", "These keys (a shows all)"),
            ("Enter", "Open the repository"),
            ("/ or i", "Search; Ctrl+N/P or Ctrl+J/K move, Ctrl+W clears"),
            ("Esc", "Clear the filter"),
            (
                "l, →, Tab",
                "Its changed files: j/k pick, J/K scroll, +/_ bigger or smaller; Tab again moves into the diff (j/k scroll it)",
            ),
            (
                "h, ←",
                "Back to the list (Ctrl+W c closes the changes)",
            ),
            (
                "Shift+Tab",
                "Step back: diff → files → the list",
            ),
            ("Ctrl+D", "Only dirty repositories"),
            (
                "a",
                "Put every listed repository in a group (new or existing), for identity profiles",
            ),
            (
                "c",
                "Only repositories with conflicts or a stopped merge or rebase (they sort first, marked red)",
            ),
            ("W", "Wrap long diff lines in the changes view"),
            (
                "Alt+P, Option+P",
                "Identity profiles: switch the name, email and SSH key of repositories",
            ),
            ("Ctrl+R", "Rescan"),
            ("Ctrl+E", "Open in the editor"),
            ("Ctrl+G", "Open the remote in the browser"),
            ("Ctrl+O", "Open a shell there"),
            ("Ctrl+T", "Open in tea or tmux"),
            ("f", "Fetch and prune the selected repository"),
            ("Ctrl+U", "Fetch and prune every repository"),
            ("Ctrl+S", "Sync every repository"),
            (
                "Ctrl+B",
                "Fast-forward main/master from origin in every repository, stashing local changes",
            ),
            (
                "Alt+S, Option+S",
                "Settings: app and syntax themes, shown as you move over them",
            ),
            ("q", "Quit"),
        ],
    },
    Section {
        title: "Profiles",
        place: "Alt+P (Option+P) anywhere, or yaan profiles: every repository in your home folder",
        keys: &[
            ("?", "These keys (a shows all)"),
            ("Tab, h / l, ←/→", "Switch between the profiles and the repositories"),
            ("Ctrl+W h / l / w", "Switch panes as in Vim"),
            ("n", "New profile: name, email, SSH key, signing key"),
            ("e or Enter", "Edit the selected profile (in the profiles list)"),
            ("d", "Delete the selected profile; repositories keep their settings"),
            (
                "Enter",
                "Pick a profile for the selected repository, the marked ones, or a group (None removes it)",
            ),
            ("Space", "Mark a repository (on a group: all its repositories)"),
            ("Esc", "Unmark all, then clear the search, then back"),
            ("g", "Put the marked repositories (or the selected one) in a group, or a new group"),
            ("x", "Take the marked repositories (or the selected one) out of their group"),
            (
                "N",
                "Show or hide repositories inside another repository, such as plugins (grouped ones always show)",
            ),
            (
                "Ctrl+J / Ctrl+K",
                "Move the selected group (or the selected repository's group) down / up; the order is saved",
            ),
            ("+ / _", "Give the repositories more room (profiles pane narrower, then hidden) / less"),
            (
                "o",
                "Open the selected group (or the selected repository's group) as a workspace",
            ),
            (
                "z",
                "Fold or unfold the selected group, \"No group\" too (or the selected repository's group)",
            ),
            ("- / =", "Fold every group / unfold every group"),
            ("r / d", "On a group: rename it / delete it (its repositories keep their settings)"),
            ("a, then y", "In the picker: apply to every repository the list shows"),
            ("/ or i", "Search repositories by path, profile, email or name"),
            (
                "f",
                "Show each repository's path instead of its folder name, and back",
            ),
            ("Ctrl+O", "In the form's SSH key: choose a key file from ~/.ssh"),
            ("Ctrl+R", "Reload profiles.yml and search the home folder again"),
            ("q", "Quit"),
        ],
    },
];

/// The section for the window the help was opened from, shown first.
pub fn section_for(name: &str) -> Option<&'static Section> {
    SECTIONS.iter().find(|section| section.title == name)
}

/// KEYBINDINGS.md.
#[cfg(test)]
pub fn markdown() -> String {
    let mut text = String::from(
        "# Keyboard shortcuts\n\n\
         Press `?` in yaan for the keys of the view you are in; there `a` shows them all and `/` searches.\n\
         Digits before a key are Vim counts (`12j`), so windows use Alt+1–5.\n\n\
         <!-- Generated from src/keys.rs: run `UPDATE_KEYBINDINGS=1 cargo test` after changing it. -->\n",
    );
    for section in SECTIONS {
        text.push_str(&format!(
            "\n## {}\n\n{}.\n\n| Key | Action |\n|---|---|\n",
            section.title, section.place
        ));
        for (key, action) in section.keys {
            text.push_str(&format!(
                "| {} | {} |\n",
                code(key),
                action.replace('|', "\\|")
            ));
        }
    }
    text
}

/// A key as Markdown code that survives backticks and table pipes.
#[cfg(test)]
fn code(key: &str) -> String {
    let key = key.replace('|', "\\|");
    if key.contains('`') {
        format!("`` {key} ``")
    } else {
        format!("`{key}`")
    }
}

/// What the help screen keeps between frames.
#[derive(Default)]
pub struct Help {
    /// The section to show first.
    pub first: Option<&'static str>,
    offset: usize,
    page: usize,
    /// A filter and whether it is still being typed. It searches every
    /// section.
    filter: Option<(String, bool)>,
    /// Every section instead of only the one for where `?` was pressed.
    all: bool,
}

pub enum Outcome {
    Stay,
    Close,
}

impl Help {
    pub fn new(first: Option<&'static str>) -> Self {
        Self {
            first,
            ..Self::default()
        }
    }

    /// Whether typed keys go into the filter.
    pub fn typing(&self) -> bool {
        self.filter.as_ref().is_some_and(|(_, typing)| *typing)
    }

    pub fn handle(&mut self, key: KeyEvent) -> Outcome {
        if let Some((query, typing @ true)) = &mut self.filter {
            match key.code {
                KeyCode::Esc => self.filter = None,
                KeyCode::Enter if query.is_empty() => self.filter = None,
                KeyCode::Enter => *typing = false,
                KeyCode::Backspace => {
                    query.pop();
                }
                _ => {
                    if let Some(ch) = typed_character(key) {
                        query.push(ch);
                    }
                }
            }
            self.offset = 0;
            return Outcome::Stay;
        }
        let page = self.page.max(1);
        match (key.code, typed_character(key)) {
            (KeyCode::Esc, _) if self.filter.is_some() => {
                self.filter = None;
                self.offset = 0;
            }
            (KeyCode::Esc, _) | (_, Some('q' | '?')) => return Outcome::Close,
            (_, Some('/')) => self.filter = Some((String::new(), true)),
            (KeyCode::Tab, _) | (_, Some('a')) => {
                self.all = !self.all;
                self.offset = 0;
            }
            (KeyCode::Down, _) | (_, Some('j')) => self.offset += 1,
            (KeyCode::Up, _) | (_, Some('k')) => self.offset = self.offset.saturating_sub(1),
            (KeyCode::PageDown, _) | (_, Some('J' | '.')) => self.offset += page,
            (KeyCode::PageUp, _) | (_, Some('K' | ',')) => {
                self.offset = self.offset.saturating_sub(page);
            }
            _ if control(key, 'd') => self.offset += page / 2,
            _ if control(key, 'u') => self.offset = self.offset.saturating_sub(page / 2),
            (KeyCode::Home, _) | (_, Some('g' | '<')) => self.offset = 0,
            (KeyCode::End, _) | (_, Some('G' | '>')) => self.offset = usize::MAX,
            _ => {}
        }
        Outcome::Stay
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let theme = crate::theme::get();
        let query = self
            .filter
            .as_ref()
            .map(|(query, _)| query.to_lowercase())
            .unwrap_or_default();
        let title = match (&self.filter, self.showing_all()) {
            (Some((query, true)), _) => format!("Keys · /{query}▏ Enter keep · Esc clear"),
            (Some((query, false)), _) => format!("Keys · /{query} · Esc clear"),
            (None, true) => {
                "Keys · all · a only this view · / search · j/k scroll · Esc close".to_owned()
            }
            (None, false) => "Keys · a all keys · / search all · Esc close".to_owned(),
        };
        let block = theme
            .block(true)
            .title(title)
            .border_style(theme.border_style(true, self.typing()));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let sections = self.ordered(&query);
        // Two columns once each fits a key and a readable description.
        let columns: u16 = if inner.width >= 150 && sections.len() > 1 {
            2
        } else {
            1
        };
        let gap = 4;
        let width = usize::from((inner.width - gap * (columns - 1)) / columns);
        let blocks: Vec<Vec<Line<'static>>> = sections
            .iter()
            .map(|(section, keys)| section_lines(section, keys, width, self.first))
            .collect();
        let columns = usize::from(columns);
        let mut parts: Vec<Vec<Line<'static>>> = vec![Vec::new(); columns];
        if columns == 2 {
            // Keep sections whole and the columns about equally long.
            let total: usize = blocks.iter().map(Vec::len).sum();
            let mut left = 0;
            for lines in blocks {
                let column = usize::from(left >= total.div_ceil(2));
                if column == 0 {
                    left += lines.len();
                }
                parts[column].extend(lines);
            }
        } else {
            parts[0] = blocks.into_iter().flatten().collect();
        }
        if parts.iter().all(Vec::is_empty) {
            parts[0].push(Line::styled(
                "  No keys match",
                Style::new().fg(Color::DarkGray),
            ));
        }
        self.page = usize::from(inner.height).max(1);
        let longest = parts.iter().map(Vec::len).max().unwrap_or(0);
        self.offset = self.offset.min(longest.saturating_sub(self.page));
        let areas = Layout::horizontal(vec![Constraint::Fill(1); columns])
            .spacing(gap)
            .split(inner);
        for (lines, area) in parts.into_iter().zip(areas.iter()) {
            let lines: Vec<_> = lines.into_iter().skip(self.offset).collect();
            frame.render_widget(Paragraph::new(lines), *area);
        }
    }

    /// Whether every section shows: after `a`, or with nothing to narrow
    /// to.
    fn showing_all(&self) -> bool {
        self.all || self.first.and_then(section_for).is_none()
    }

    /// Sections with the keys matching `query`, the opening window's first.
    /// Without a query or `a`, only the opening window's section.
    fn ordered(&self, query: &str) -> Vec<(&'static Section, Vec<(&'static str, &'static str)>)> {
        let first = self.first.and_then(section_for);
        let rest = (!query.is_empty() || self.showing_all()).then_some(
            SECTIONS
                .iter()
                .filter(|section| Some(section.title) != self.first),
        );
        first
            .into_iter()
            .chain(rest.into_iter().flatten())
            .filter_map(|section| {
                let whole = section.title.to_lowercase().contains(query)
                    || section.place.to_lowercase().contains(query);
                let keys: Vec<_> = section
                    .keys
                    .iter()
                    .copied()
                    .filter(|(key, action)| {
                        whole
                            || key.to_lowercase().contains(query)
                            || action.to_lowercase().contains(query)
                    })
                    .collect();
                (!keys.is_empty()).then_some((section, keys))
            })
            .collect()
    }
}

fn section_lines(
    section: &Section,
    keys: &[(&'static str, &'static str)],
    width: usize,
    first: Option<&str>,
) -> Vec<Line<'static>> {
    let dim = Style::new().fg(Color::DarkGray);
    let mut heading = vec![
        Span::styled(
            section.title.to_owned(),
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("  {}", section.place), dim),
    ];
    if first == Some(section.title) {
        heading.push(Span::styled(
            "  ◂ you are here",
            Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
        ));
    }
    let mut lines = vec![Line::from(heading), Line::styled("─".repeat(width), dim)];
    // Keys line up within the section; long actions wrap under themselves.
    let key_width = keys
        .iter()
        .map(|(key, _)| key.width())
        .max()
        .unwrap_or(0)
        .min(width / 3);
    let indent = 2 + key_width + 3;
    let text_width = width.saturating_sub(indent).max(20);
    for (key, action) in keys {
        let rows = wrap(action, text_width);
        for (index, row) in rows.into_iter().enumerate() {
            let key_cell = if index == 0 {
                format!("{key}{}", " ".repeat(key_width.saturating_sub(key.width())))
            } else {
                " ".repeat(key_width)
            };
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    key_cell,
                    Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                ),
                Span::raw("   "),
                Span::raw(row),
            ]));
        }
    }
    lines.push(Line::default());
    lines
}

/// Break `text` into rows of at most `width` columns at spaces.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    let mut row = String::new();
    for word in text.split(' ') {
        if !row.is_empty() && row.width() + 1 + word.width() > width {
            rows.push(std::mem::take(&mut row));
        }
        if !row.is_empty() {
            row.push(' ');
        }
        row.push_str(word);
    }
    rows.push(row);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keybindings_md_matches_the_key_list() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/KEYBINDINGS.md");
        let expected = markdown();
        if std::env::var_os("UPDATE_KEYBINDINGS").is_some() {
            std::fs::write(path, &expected).unwrap();
        }
        let current = std::fs::read_to_string(path).unwrap_or_default();
        assert!(
            current == expected,
            "KEYBINDINGS.md is out of date: run `UPDATE_KEYBINDINGS=1 cargo test`"
        );
    }

    #[test]
    fn filtering_keeps_matching_keys_and_whole_matching_sections() {
        let mut help = Help::new(Some("Stash window"));
        let here = help.ordered("");
        assert_eq!(here.len(), 1, "only the opening window's keys");
        assert_eq!(here[0].0.title, "Stash window");
        help.all = true;
        let all = help.ordered("");
        assert_eq!(all.len(), SECTIONS.len());
        assert_eq!(
            all[0].0.title, "Stash window",
            "the opening window comes first"
        );
        help.all = false;
        let pop = help.ordered("pop");
        assert!(
            pop.iter()
                .any(|(section, keys)| section.title == "Stash window" && keys == &[("g", "Pop")])
        );
        let blame = help.ordered("blame");
        assert!(
            blame
                .iter()
                .any(|(section, keys)| section.title == "Blame" && keys.len() == 3)
        );
    }
}
