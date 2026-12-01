use std::{
    fs, io,
    io::{Seek, Write},
    path::Path,
    process::Command,
};

use crossterm::event::{KeyCode, KeyEvent};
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
    wrap_width: usize,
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
            wrap_width: if config.wrap_commit_message {
                config.commit_wrap_width
            } else {
                0
            },
        })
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
            return Err(io::Error::other("Enter a co-author as Name <email>"));
        }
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

    pub fn render(&self) -> String {
        let mut summary = self.summary.clone();
        let mut description = wrap_description(&self.description, self.wrap_width);
        let cursor_line = if self.in_description {
            description[..self.cursor]
                .bytes()
                .filter(|&byte| byte == b'\n')
                .count()
        } else {
            0
        };
        if self.in_description {
            description.insert(self.cursor, '▏');
        } else {
            summary.insert(self.cursor, '▏');
        }
        let rows: Vec<_> = description.split('\n').collect();
        let preview = rows[cursor_line.saturating_sub(2)..]
            .iter()
            .take(3)
            .map(|line| git::label(line))
            .collect::<Vec<_>>()
            .join("\n ");
        format!(
            " Commit subject: {}\n Description{}\n {}\n\n Tab change field · Enter/Ctrl+S commit · Ctrl+E editor · Ctrl+G menu · Esc save draft",
            git::label(&summary),
            if self.skip_hooks {
                " · hooks disabled"
            } else {
                ""
            },
            preview
        )
    }

    pub fn save(&mut self, root: &Path, cancel: bool) -> io::Result<()> {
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
        let message = self.message(&wrap_description(&self.description, self.wrap_width));
        command.arg("commit");
        if !message.is_empty() {
            command.arg("--message").arg(message);
        }
        if editor {
            command.arg("--edit");
        }
        if self.skip_hooks {
            command.arg("--no-verify");
        }
        command
    }

    pub fn clear(&mut self, root: &Path) -> io::Result<()> {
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
