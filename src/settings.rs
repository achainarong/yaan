//! The settings modal (Alt+S, anywhere): the app theme and the syntax
//! theme. Moving onto a theme shows it at once, over the whole screen, as
//! Telescope's colorscheme picker does; Enter keeps it, Esc puts back the
//! kept themes. Kept choices are saved in the state file.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, List, ListItem, Paragraph},
};

use crate::{Navigation, syntax, theme, typed_character};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Row {
    Header(&'static str),
    App(usize),
    Syntax(usize),
}

#[derive(PartialEq, Eq, Debug)]
pub enum Outcome {
    Stay,
    Close,
}

pub struct Settings {
    rows: Vec<Row>,
    nav: Navigation,
    /// The kept choices, put back by Esc.
    kept_app: usize,
    kept_syntax: usize,
    area: Rect,
}

/// Apply the themes saved in the state file, at startup.
pub fn apply_saved() {
    let state = crate::state::State::load();
    if let Some(index) = state.app_theme.as_deref().and_then(theme::preset_named) {
        theme::use_preset(index);
    }
    if let Some(index) = state
        .syntax_theme
        .as_deref()
        .and_then(syntax::palette_named)
    {
        syntax::use_palette(index);
    }
}

/// The settings key: Alt+S.
pub fn is_open_key(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('s') && key.modifiers == KeyModifiers::ALT
}

/// Option+S on macOS, when the terminal does not send Option as Meta: it
/// types `ß` (US layout) or `‚` (German layout) instead of Alt+S. Those are
/// ordinary characters, so this counts only where no text is being typed.
pub fn is_option_key(key: KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char('ß' | '‚'))
        && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

impl Settings {
    pub fn open() -> Self {
        let mut rows = vec![Row::Header("App theme")];
        rows.extend((0..theme::PRESETS.len()).map(Row::App));
        rows.push(Row::Header("Syntax theme"));
        rows.extend((0..syntax::PALETTES.len()).map(Row::Syntax));
        let kept_app = theme::preset_index();
        let kept_syntax = syntax::palette_index();
        let mut settings = Self {
            rows,
            nav: Navigation::default(),
            kept_app,
            kept_syntax,
            area: Rect::default(),
        };
        let start = settings.position(Row::App(kept_app)).unwrap_or(1);
        settings.nav.select(start, settings.rows.len());
        settings
    }

    fn position(&self, row: Row) -> Option<usize> {
        self.rows.iter().position(|candidate| *candidate == row)
    }

    fn selected(&self) -> Row {
        self.nav
            .state
            .selected()
            .and_then(|index| self.rows.get(index).copied())
            .unwrap_or(Row::Header(""))
    }

    /// Show the theme under the cursor, and the kept one of the other kind.
    fn preview(&self) {
        let (app, palette) = match self.selected() {
            Row::App(index) => (index, self.kept_syntax),
            Row::Syntax(index) => (self.kept_app, index),
            Row::Header(_) => (self.kept_app, self.kept_syntax),
        };
        theme::use_preset(app);
        syntax::use_palette(palette);
    }

    /// Keep the theme under the cursor and save it.
    fn keep(&mut self) {
        match self.selected() {
            Row::App(index) => {
                self.kept_app = index;
                let name = theme::PRESETS[index].name.to_owned();
                crate::state::update(|state| state.app_theme = Some(name));
            }
            Row::Syntax(index) => {
                self.kept_syntax = index;
                let name = syntax::PALETTES[index].name.to_owned();
                crate::state::update(|state| state.syntax_theme = Some(name));
            }
            Row::Header(_) => {}
        }
        self.preview();
    }

    /// Put back the kept themes.
    fn revert(&self) {
        theme::use_preset(self.kept_app);
        syntax::use_palette(self.kept_syntax);
    }

    /// Move the cursor, stepping over headers in the direction it went.
    fn settle(&mut self, previous: usize) {
        let len = self.rows.len();
        let mut index = self.nav.state.selected().unwrap_or(0);
        let down = index >= previous;
        while matches!(self.rows.get(index), Some(Row::Header(_))) {
            index = match (down, index) {
                (true, i) if i + 1 < len => i + 1,
                (true, i) => i.saturating_sub(1),
                (false, 0) => 1,
                (false, i) => i - 1,
            };
        }
        self.nav.select(index, len);
        self.preview();
    }

    /// The first row of the next (or previous) section.
    fn jump_section(&mut self, forward: bool) {
        let current = self.nav.state.selected().unwrap_or(0);
        let headers: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| matches!(row, Row::Header(_)))
            .map(|(index, _)| index)
            .collect();
        let section = headers
            .iter()
            .rposition(|&header| header < current)
            .unwrap_or(0);
        let next = if forward {
            (section + 1) % headers.len()
        } else {
            (section + headers.len() - 1) % headers.len()
        };
        self.nav.select(headers[next] + 1, self.rows.len());
        self.preview();
    }

    pub fn handle(&mut self, key: KeyEvent) -> Outcome {
        match (key.code, typed_character(key)) {
            (KeyCode::Esc, _) | (_, Some('q')) => {
                self.revert();
                return Outcome::Close;
            }
            _ if is_open_key(key) => {
                self.revert();
                return Outcome::Close;
            }
            (KeyCode::Enter, _) | (_, Some(' ')) => {
                self.keep();
                return Outcome::Stay;
            }
            (KeyCode::Tab, _) | (_, Some(']')) => {
                self.jump_section(true);
                return Outcome::Stay;
            }
            (KeyCode::BackTab, _) | (_, Some('[')) => {
                self.jump_section(false);
                return Outcome::Stay;
            }
            _ => {}
        }
        let previous = self.nav.state.selected().unwrap_or(0);
        if self.nav.handle(key, self.rows.len()) {
            self.settle(previous);
        }
        Outcome::Stay
    }

    pub fn mouse(&mut self, event: MouseEvent) -> Outcome {
        let previous = self.nav.state.selected().unwrap_or(0);
        match crate::list_mouse(&mut self.nav, self.area, self.rows.len(), event) {
            crate::ListMouse::Moved => self.settle(previous),
            crate::ListMouse::Chosen => self.keep(),
            crate::ListMouse::Outside => {
                self.revert();
                return Outcome::Close;
            }
            crate::ListMouse::Ignored => {}
        }
        Outcome::Stay
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        let screen = frame.area();
        let width = screen.width.saturating_sub(4).min(96);
        let height = screen
            .height
            .saturating_sub(4)
            .min(u16::try_from(self.rows.len() + 4).unwrap_or(u16::MAX));
        let area = Rect {
            x: screen.x + (screen.width - width) / 2,
            y: screen.y + (screen.height - height) / 2,
            width,
            height,
        };
        frame.render_widget(Clear, area);
        let theme = theme::get();
        let [body, footer] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
        let [list_area, sample_area] = if width >= 70 {
            Layout::horizontal([Constraint::Length(30), Constraint::Fill(1)]).areas(body)
        } else {
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(0)]).areas(body)
        };
        let items: Vec<ListItem> = self
            .rows
            .iter()
            .map(|row| match *row {
                Row::Header(title) => ListItem::new(Line::styled(
                    title,
                    theme.active_border.add_modifier(Modifier::BOLD),
                )),
                Row::App(index) => choice(theme::PRESETS[index].name, index == self.kept_app),
                Row::Syntax(index) => {
                    choice(syntax::PALETTES[index].name, index == self.kept_syntax)
                }
            })
            .collect();
        let list = List::new(items)
            .block(
                theme
                    .block(true)
                    .title(" Settings ")
                    .border_style(theme.active_border),
            )
            .highlight_style(theme.selected_line);
        self.area = list_area;
        self.nav.set_page(list_area.height);
        frame.render_stateful_widget(list, list_area, &mut self.nav.state);
        if sample_area.width > 0 {
            draw_sample(frame, sample_area);
        }
        frame.render_widget(Clear, footer);
        frame.render_widget(
            Line::styled(
                " j/k preview · Enter keep · Tab next section · Esc close",
                theme.options_text,
            ),
            footer,
        );
    }
}

/// A theme's row: a dot marks the kept one.
fn choice(name: &str, kept: bool) -> ListItem<'static> {
    let mark = if kept { " ● " } else { "   " };
    ListItem::new(Line::from(vec![
        Span::styled(mark, Style::new().fg(Color::Green)),
        Span::raw(name.to_owned()),
    ]))
}

const SAMPLE_CODE: &[&str] = &[
    "/// Greet everyone on the list.",
    "#[derive(Debug)]",
    "pub struct Greeter<'a> {",
    "    names: Vec<&'a str>,",
    "}",
    "",
    "impl Greeter<'_> {",
    "    pub fn greet(&self) -> usize {",
    "        for name in &self.names {",
    "            println!(\"Hello, {name}!\"); // say hi",
    "        }",
    "        self.names.len() + 0x2A",
    "    }",
    "}",
];

const SAMPLE_DIFF: &[&str] = &[
    "diff --git a/config.py b/config.py",
    "@@ -1,3 +1,3 @@",
    " import os",
    "-TIMEOUT = 30  # seconds",
    "+TIMEOUT = float(os.environ.get(\"TIMEOUT\", \"60\"))",
];

/// What the hovered themes look like: code, a diff, and list selections.
fn draw_sample(frame: &mut Frame, area: Rect) {
    let theme = theme::get();
    let block = theme
        .block(false)
        .title(" Preview ")
        .border_style(theme.inactive_border);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let mut lines: Vec<Line> = Vec::new();
    let mut highlighter = syntax::detect("sample.rs", None).map(syntax::Highlighter::new);
    for code in SAMPLE_CODE {
        lines.push(match &mut highlighter {
            Some(highlighter) => Line::from(highlighter.spans(code, Style::new())),
            None => Line::raw(*code),
        });
    }
    lines.push(Line::default());
    // Skip the file header; the hunk is what shows the colors.
    lines.extend(
        crate::git::diff_lines(SAMPLE_DIFF.iter().copied(), inner.width)
            .into_iter()
            .skip(1),
    );
    lines.push(Line::default());
    let pad = |text: &str| format!("{text:<width$}", width = usize::from(inner.width));
    lines.push(Line::styled(
        pad(" ▸ main  selected row"),
        theme.selected_line,
    ));
    lines.push(Line::styled(
        pad("   dev   selected in another window"),
        theme.inactive_selected_line,
    ));
    lines.push(Line::styled(
        " M src/lib.rs  unstaged change",
        theme.unstaged,
    ));
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn option_s_opens_settings_on_us_and_german_macs() {
        let key = |code, modifiers| KeyEvent::new(code, modifiers);
        assert!(is_open_key(key(KeyCode::Char('s'), KeyModifiers::ALT)));
        assert!(is_option_key(key(KeyCode::Char('ß'), KeyModifiers::NONE)));
        assert!(is_option_key(key(KeyCode::Char('‚'), KeyModifiers::NONE)));
        assert!(!is_option_key(key(KeyCode::Char('s'), KeyModifiers::NONE)));
        assert!(!is_option_key(key(KeyCode::Char('ß'), KeyModifiers::CONTROL)));
    }

    #[test]
    fn rows_skip_headers_and_sections_jump() {
        let mut settings = Settings::open();
        assert!(matches!(settings.selected(), Row::App(_)));
        // Up from the first theme steps over the header to stay on a theme.
        settings.nav.select(1, settings.rows.len());
        settings.handle(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        assert_eq!(settings.selected(), Row::App(0));
        settings.handle(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(settings.selected(), Row::Syntax(0));
        settings.handle(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(settings.selected(), Row::App(0));
        // Down from the last app theme lands on the first syntax theme.
        let last = settings
            .position(Row::App(theme::PRESETS.len() - 1))
            .unwrap();
        settings.nav.select(last, settings.rows.len());
        settings.handle(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(settings.selected(), Row::Syntax(0));
        settings.revert();
    }

    #[test]
    fn draws_on_large_and_tiny_screens() {
        for (width, height) in [(120, 40), (20, 6)] {
            let backend = ratatui::backend::TestBackend::new(width, height);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            let mut settings = Settings::open();
            terminal.draw(|frame| settings.draw(frame)).unwrap();
            if width == 120 {
                let text: String = terminal
                    .backend()
                    .buffer()
                    .content()
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect();
                assert!(text.contains("Settings"));
                assert!(text.contains("Syntax theme"));
                assert!(text.contains("Preview"));
            }
        }
    }
}
