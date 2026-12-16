use std::{
    fs, io,
    io::{Seek, Write},
    path::Path,
    process::Command,
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Block, BorderType, Clear, Paragraph, Wrap},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::{config::Config, control, git, typed_character};

const DRAFT: &str = "LAZYGIT_PENDING_COMMIT";

pub enum Action {
    Stay,
    Cancel,
    Commit,
    Editor,
    Menu,
}

pub struct Form {
    summary: String,
    description: String,
    in_description: bool,
    cursor: usize,
    pub skip_hooks: bool,
    saved: Option<String>,
    prefix: String,
    /// `git.skipHookPrefix`: a message starting with it skips the hooks.
    skip_hook_prefix: String,
    wrap_width: usize,
    /// The commit being reworded. Historical edits never read or write the
    /// pending new-commit draft.
    reword: Option<String>,
}

impl Form {
    pub fn load(root: &Path, config: &Config, skip_hooks: bool) -> io::Result<Self> {
        let saved = read_draft(&git::git_path(root, DRAFT)?)?;
        let prefix = if saved.as_deref().is_none_or(str::is_empty) {
            config.commit_subject_prefix(root)?
        } else {
            String::new()
        };
        let (summary, description) = split_message(
            saved
                .as_deref()
                .filter(|draft| !draft.is_empty())
                .unwrap_or(&prefix),
        );
        Ok(Self {
            summary: summary.into(),
            description: description.into(),
            in_description: false,
            cursor: summary.len(),
            skip_hooks,
            saved,
            prefix,
            skip_hook_prefix: config.skip_hook_prefix.clone(),
            wrap_width: wrap_width(config),
            reword: None,
        })
    }

    pub fn reword(root: &Path, config: &Config, target: &str) -> io::Result<Self> {
        let message = git::text(root, ["show", "-s", "--format=%B", target, "--"])?;
        let message = normalize(&message);
        let (summary, description) = split_message(message.trim_end_matches('\n'));
        let wrap_width = wrap_width(config);
        let description = remove_hard_line_breaks(description, wrap_width);
        Ok(Self {
            summary: summary.into(),
            cursor: summary.len(),
            description,
            in_description: false,
            skip_hooks: false,
            saved: None,
            prefix: String::new(),
            skip_hook_prefix: config.skip_hook_prefix.clone(),
            wrap_width,
            reword: Some(target.into()),
        })
    }

    pub fn reword_target(&self) -> Option<&str> {
        self.reword.as_deref()
    }

    /// The message Git receives, with the description hard-wrapped.
    pub fn final_message(&self) -> String {
        self.message(&wrap_description(&self.description, self.wrap_width))
    }

    fn active(&mut self) -> &mut String {
        if self.in_description {
            &mut self.description
        } else {
            &mut self.summary
        }
    }

    fn insert(&mut self, text: &str) {
        let cursor = self.cursor;
        self.active().insert_str(cursor, text);
        self.cursor += text.len();
    }

    pub fn paste(&mut self, text: &str) {
        let normalized = normalize(text);
        if !self.in_description && normalized.contains('\n') {
            let (summary, description) = split_message(&normalized);
            self.insert(summary);
            if !description.is_empty() {
                if !self.description.is_empty() {
                    self.description.push_str("\n\n");
                }
                self.description.push_str(description);
            }
        } else {
            self.insert(&normalized);
        }
    }

    pub fn has_text(&self) -> bool {
        !self.summary.is_empty() || !self.description.is_empty()
    }

    pub fn replace_message(&mut self, text: &str) {
        let normalized = normalize(text);
        let (subject, body) = split_message(normalized.trim_end_matches('\n'));
        self.summary = subject.into();
        self.description = body.into();
        self.cursor = self.active().len();
    }

    pub fn add_coauthor(&mut self, root: &Path, author: &str) -> io::Result<()> {
        let author = identity(author)?;
        // A placeholder keeps Git's trailer parser working even when the
        // subject hasn't been typed yet; only take the resulting body.
        let mut input = tempfile::tempfile()?;
        write!(input, "Commit subject\n\n{}\n", self.description)?;
        input.rewind()?;
        let output = git::checked(
            git::command(root)
                .args([
                    "interpret-trailers",
                    "--no-divider",
                    "--if-exists=addIfDifferent",
                    "--trailer",
                    &format!("Co-authored-by: {author}"),
                ])
                .stdin(input)
                .output()?,
        )?;
        let message = String::from_utf8_lossy(&output);
        self.description = split_message(message.trim_end_matches('\n')).1.into();
        self.in_description = true;
        self.cursor = self.description.len();
        Ok(())
    }

    pub fn handle(&mut self, key: KeyEvent) -> Action {
        let cursor = self.cursor;
        match key.code {
            KeyCode::Esc => return Action::Cancel,
            _ if control(key, 'g') => return Action::Menu,
            _ if control(key, 'e') => return Action::Editor,
            _ if control(key, 's') && !self.summary.trim().is_empty() => return Action::Commit,
            _ if control(key, 'u') => {
                self.active().clear();
                self.cursor = 0;
            }
            KeyCode::Backspace if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.active().clear();
                self.cursor = 0;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.in_description = !self.in_description;
                self.cursor = self.active().len();
            }
            KeyCode::Enter if self.in_description => self.insert("\n"),
            KeyCode::Enter if !self.summary.trim().is_empty() => return Action::Commit,
            KeyCode::Left | KeyCode::Backspace => {
                if let Some((previous, _)) = self.active()[..cursor].char_indices().next_back() {
                    if key.code == KeyCode::Backspace {
                        self.active().replace_range(previous..cursor, "");
                    }
                    self.cursor = previous;
                }
            }
            KeyCode::Right | KeyCode::Delete => {
                if let Some(ch) = self.active()[cursor..].chars().next() {
                    let next = cursor + ch.len_utf8();
                    if key.code == KeyCode::Delete {
                        self.active().replace_range(cursor..next, "");
                    } else {
                        self.cursor = next;
                    }
                }
            }
            KeyCode::Home => {
                self.cursor = self.active()[..cursor]
                    .rfind('\n')
                    .map_or(0, |index| index + 1);
            }
            KeyCode::End => {
                let active = self.active();
                self.cursor = active[cursor..]
                    .find('\n')
                    .map_or(active.len(), |index| cursor + index);
            }
            _ => {
                if let Some(ch) = typed_character(key) {
                    self.insert(ch.encode_utf8(&mut [0; 4]));
                }
            }
        }
        Action::Stay
    }

    fn message(&self, description: &str) -> String {
        let summary = self.summary.trim();
        let body = description.trim_matches('\n');
        if body.is_empty() {
            summary.to_owned()
        } else {
            format!("{summary}\n\n{body}")
        }
    }

    /// Draw the form as a centered popup over `area`, LazyGit style: a
    /// subject box with a character count above a scrolling description.
    pub fn draw(&self, frame: &mut Frame, area: Rect, notice: Option<(&str, Color)>) {
        let width = area.width.saturating_sub(4).clamp(area.width.min(40), 80);
        let height = area.height.saturating_sub(2).clamp(area.height.min(12), 18);
        let popup = Rect {
            x: area.x + (area.width - width) / 2,
            y: area.y + (area.height - height) / 2,
            width,
            height,
        };
        let (title, action) = if self.reword.is_some() {
            (" Reword commit ", "reword")
        } else {
            (" Commit ", "commit")
        };
        let keys = format!(
            " Tab switch · Enter/^S {action} · ^E editor · ^G menu · Esc {} ",
            if self.reword.is_some() {
                "cancel"
            } else {
                "save draft"
            }
        );
        let outer = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(Color::Cyan))
            .title(Line::styled(title, Modifier::BOLD))
            .title_bottom(Line::styled(keys, Color::DarkGray));
        let inner = outer.inner(popup);
        frame.render_widget(Clear, popup);
        frame.render_widget(outer, popup);
        let [subject_area, description_area, error_area] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(3),
            Constraint::Length(u16::from(notice.is_some())),
        ])
        .areas(inner);

        let field = |active: bool, title: String| {
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(if active {
                    Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
                } else {
                    Style::new().fg(Color::DarkGray)
                })
                .title(title)
        };
        let mut summary = git::label(&self.summary);
        if !self.in_description {
            summary.insert(git::label(&self.summary[..self.cursor]).len(), '▏');
        }
        frame.render_widget(
            Paragraph::new(summary).block(field(
                !self.in_description,
                format!("Commit subject · {}", self.summary.chars().count()),
            )),
            subject_area,
        );

        let mut description = wrap_description(&self.description, self.wrap_width);
        let cursor_line = if self.in_description {
            description.insert(self.cursor, '▏');
            description[..self.cursor].matches('\n').count()
        } else {
            0
        };
        let visible = usize::from(description_area.height.saturating_sub(2)).max(1);
        let offset = cursor_line.saturating_sub(visible - 1);
        let lines: Vec<_> = description
            .split('\n')
            .skip(offset)
            .map(|line| Line::from(git::label(line)))
            .collect();
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(field(
                    self.in_description,
                    format!(
                        "Description{}",
                        if self.skip_hooks {
                            " · hooks disabled"
                        } else {
                            ""
                        }
                    ),
                )),
            description_area,
        );
        if let Some((notice, color)) = notice {
            frame.render_widget(
                Line::styled(git::label(notice.lines().next().unwrap_or_default()), color),
                error_area,
            );
        }
    }

    pub fn save(&mut self, root: &Path, cancel: bool) -> io::Result<()> {
        if self.reword.is_some() {
            return Ok(());
        }
        if cancel
            && self.saved.is_none()
            && (self.summary.as_str(), self.description.as_str()) == split_message(&self.prefix)
        {
            return Ok(());
        }
        let message = self.message(&self.description);
        self.store(root, (!message.trim().is_empty()).then_some(message))
    }

    pub fn command(&self, root: &Path, editor: bool) -> Command {
        let mut command = git::command(root);
        let message = self.final_message();
        command.arg("commit");
        if !message.is_empty() {
            command.arg("--message").arg(&message);
        }
        if editor {
            command.arg("--edit");
        }
        if self.skip_hooks
            || !self.skip_hook_prefix.is_empty() && message.starts_with(&self.skip_hook_prefix)
        {
            command.arg("--no-verify");
        }
        command
    }

    pub fn clear(&mut self, root: &Path) -> io::Result<()> {
        if self.reword.is_some() {
            return Ok(());
        }
        self.store(root, None)
    }

    fn store(&mut self, root: &Path, message: Option<String>) -> io::Result<()> {
        if self.saved == message {
            return Ok(());
        }
        let path = git::git_path(root, DRAFT)?;
        if read_draft(&path)? != self.saved {
            return Err(io::Error::other("Commit draft changed outside yaan"));
        }
        if let Some(draft) = &message {
            let directory = path
                .parent()
                .ok_or_else(|| io::Error::other("Missing Git directory"))?;
            let mut file = tempfile::NamedTempFile::new_in(directory)?;
            file.write_all(draft.as_bytes())?;
            file.persist(path).map_err(|error| error.error)?;
        } else {
            fs::remove_file(path)?;
        }
        self.saved = message;
        Ok(())
    }
}

fn wrap_width(config: &Config) -> usize {
    if config.wrap_commit_message {
        config.commit_wrap_width
    } else {
        0
    }
}

/// Validate a `Name <email>` identity for authors and co-authors.
pub fn identity(author: &str) -> io::Result<&str> {
    let author = author.trim();
    let valid = author
        .strip_suffix('>')
        .and_then(|author| author.split_once(" <"))
        .is_some_and(|(name, email)| {
            !name.trim().is_empty()
                && !name.contains(['<', '>'])
                && email.split_once('@').is_some_and(|(local, domain)| {
                    !local.is_empty() && !domain.is_empty() && !domain.contains('@')
                })
                && !email.contains(|ch: char| ch.is_whitespace() || matches!(ch, '<' | '>'))
        });
    if !valid || author.chars().any(char::is_control) {
        return Err(io::Error::other("Enter the author as Name <email>"));
    }
    Ok(author)
}

// Turn the hard line breaks that auto-wrapping would have produced back into
// spaces, so an existing description reflows while it is edited. A break that
// wrapping would not have inserted (a short line, a list item, a trailer) is
// kept. This mirrors LazyGit's `TryRemoveHardLineBreaks`.
fn remove_hard_line_breaks(text: &str, width: usize) -> String {
    let mut result = text.to_owned();
    if width == 0 {
        return result;
    }
    let mut line_start = 0;
    for (index, _) in text.match_indices('\n') {
        let joined = format!("{} {}", &text[line_start..index], &text[index + 1..]);
        let wrapped = wrap_description(&joined, width);
        if wrapped.as_bytes().get(index - line_start) == Some(&b'\n')
            && wrapped[..index - line_start].find('\n').is_none()
        {
            result.replace_range(index..=index, " ");
        }
        line_start = index + 1;
    }
    result
}

// Replace a soft-wrap space in place so offsets still refer to the unwrapped
// draft. Explicit newlines and commit trailers remain intact.
fn wrap_description(text: &str, width: usize) -> String {
    let mut wrapped = text.to_owned();
    if width == 0 {
        return wrapped;
    }
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let line = line.strip_suffix('\n').unwrap_or(line);
        let footnote = line
            .strip_prefix('[')
            .and_then(|line| line.split_once("]:"))
            .is_some_and(|(number, _)| {
                !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
            });
        if footnote || line.starts_with("Co-authored-by:") || line.starts_with("Signed-off-by:") {
            continue;
        }
        let mut columns = 0;
        let mut space = None;
        for (index, ch) in line.char_indices() {
            columns += ch.width().unwrap_or(0);
            if ch == ' ' {
                space = Some(index);
            } else if columns > width
                && let Some(split) = space.take()
            {
                wrapped.replace_range(start + split..start + split + 1, "\n");
                columns = line[split + 1..index + ch.len_utf8()].width();
            }
        }
    }
    wrapped
}

fn split_message(message: &str) -> (&str, &str) {
    message
        .split_once('\n')
        .map_or((message, ""), |(summary, description)| {
            (
                summary,
                description.strip_prefix('\n').unwrap_or(description),
            )
        })
}

fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|&ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect()
}

fn read_draft(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(message) => Ok(Some(message)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::{remove_hard_line_breaks, wrap_description};

    // Mirrors LazyGit 0.61.1 `commit/auto_wrap_message.go` at width 20.
    #[test]
    fn rewording_reflows_an_auto_wrapped_description() {
        let typed = "Lorem ipsum dolor sit amet, consectetur adipiscing elit.";
        let stored = wrap_description(typed, 20);
        assert_eq!(
            stored,
            "Lorem ipsum dolor\nsit amet,\nconsectetur\nadipiscing elit."
        );
        let editable = remove_hard_line_breaks(&stored, 20);
        assert_eq!(editable, typed);
        assert_eq!(
            wrap_description(&format!("More text. {editable}"), 20),
            "More text. Lorem\nipsum dolor sit\namet, consectetur\nadipiscing elit."
        );
    }

    #[test]
    fn rewording_keeps_deliberate_line_breaks() {
        let stored = "Short line\n- list item\n\nCo-authored-by: A <a@example.invalid>";
        assert_eq!(remove_hard_line_breaks(stored, 20), stored);
        assert_eq!(remove_hard_line_breaks("a\nb", 0), "a\nb");
    }
}
