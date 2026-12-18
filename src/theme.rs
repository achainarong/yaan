//! Colors and borders from LazyGit's `gui.theme` and `gui.border`, and the
//! list filter modes of `gui.filterMode`. Without configuration the theme
//! keeps yaan's own look.

use std::sync::RwLock;

use ratatui::{
    style::{Color, Modifier, Style},
    widgets::BorderType,
};
use serde_yaml_ng::Value;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Theme {
    /// Border of the focused window (`activeBorderColor`).
    pub active_border: Style,
    /// Border of the other windows (`inactiveBorderColor`).
    pub inactive_border: Style,
    /// Border of a window while a search or filter is typed
    /// (`searchingActiveBorderColor`).
    pub searching_border: Style,
    /// Key hints in footers (`optionsTextColor`).
    pub options_text: Style,
    /// The selected row of the focused list (`selectedLineBgColor`).
    pub selected_line: Style,
    /// The selected row of an unfocused list
    /// (`inactiveViewSelectedLineBgColor`).
    pub inactive_selected_line: Style,
    /// Commits queued for cherry-picking (`cherryPickedCommitFgColor` and
    /// `cherryPickedCommitBgColor`).
    pub cherry_picked: Style,
    /// The marked rebase base (`markedBaseCommitFgColor`/`BgColor`).
    pub marked_base: Style,
    /// Unstaged changes in the files window (`unstagedChangesColor`).
    pub unstaged: Color,
    /// Text without its own color (`defaultFgColor`).
    pub default_fg: Color,
    /// `gui.border`: rounded, single, double, bold, or hidden (`None`).
    pub border: Option<BorderType>,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            active_border: Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            inactive_border: Style::new().fg(Color::DarkGray),
            searching_border: Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            options_text: Style::new().fg(Color::DarkGray),
            selected_line: Style::new().add_modifier(Modifier::REVERSED),
            inactive_selected_line: Style::new().add_modifier(Modifier::BOLD),
            cherry_picked: Style::new().fg(Color::Blue).bg(Color::Cyan),
            marked_base: Style::new().fg(Color::Blue).bg(Color::Yellow),
            unstaged: Color::Red,
            default_fg: Color::Reset,
            border: Some(BorderType::Rounded),
        }
    }
}

/// Conflicted files and the directories holding them: orange (256-color
/// 208), a warning color apart from the yellow of mixed directories.
pub const CONFLICT: Color = Color::Indexed(208);

/// The theme from the configuration.
static THEME: RwLock<Option<Theme>> = RwLock::new(None);
/// A preset picked in the settings, over the configured theme.
static CHOSEN: RwLock<Option<(usize, Theme)>> = RwLock::new(None);

/// The active theme: a preset picked in the settings, or else the
/// configured one.
pub fn get() -> Theme {
    if let Some((_, theme)) = CHOSEN.read().ok().and_then(|chosen| *chosen) {
        return theme;
    }
    THEME
        .read()
        .ok()
        .and_then(|theme| *theme)
        .unwrap_or_default()
}

/// Make `theme` the configured theme, as a configuration is applied.
pub fn set(theme: Theme) {
    if let Ok(mut current) = THEME.write() {
        *current = Some(theme);
    }
}

/// A named look for borders, selections and highlights.
pub struct Preset {
    pub name: &'static str,
    /// `None` keeps the configured theme.
    build: fn() -> Option<Theme>,
}

/// A preset from a few colors: accent (focused borders), muted (other
/// borders and hints), search, selection background, unfocused selection
/// background, and the warning red.
fn preset(
    accent: u32,
    muted: u32,
    search: u32,
    selection: u32,
    inactive_selection: u32,
    red: u32,
) -> Theme {
    let rgb = |value: u32| Color::Rgb((value >> 16) as u8, (value >> 8) as u8, value as u8);
    Theme {
        active_border: Style::new().fg(rgb(accent)).add_modifier(Modifier::BOLD),
        inactive_border: Style::new().fg(rgb(muted)),
        searching_border: Style::new().fg(rgb(search)).add_modifier(Modifier::BOLD),
        options_text: Style::new().fg(rgb(muted)),
        selected_line: Style::new().bg(rgb(selection)).add_modifier(Modifier::BOLD),
        inactive_selected_line: Style::new().bg(rgb(inactive_selection)),
        cherry_picked: Style::new().fg(rgb(selection)).bg(rgb(accent)),
        marked_base: Style::new().fg(rgb(selection)).bg(rgb(search)),
        unstaged: rgb(red),
        default_fg: Color::Reset,
        border: Some(BorderType::Rounded),
    }
}

pub const PRESETS: &[Preset] = &[
    Preset {
        name: "Default",
        build: || None,
    },
    Preset {
        name: "Tokyo Night",
        build: || {
            Some(preset(
                0x7aa2f7, 0x565f89, 0xe0af68, 0x2e3c64, 0x222436, 0xf7768e,
            ))
        },
    },
    Preset {
        name: "Catppuccin Mocha",
        build: || {
            Some(preset(
                0xcba6f7, 0x6c7086, 0xf9e2af, 0x45475a, 0x313244, 0xf38ba8,
            ))
        },
    },
    Preset {
        name: "Gruvbox Dark",
        build: || {
            Some(preset(
                0xfabd2f, 0x7c6f64, 0xfe8019, 0x504945, 0x3c3836, 0xfb4934,
            ))
        },
    },
    Preset {
        name: "Nord",
        build: || {
            Some(preset(
                0x88c0d0, 0x4c566a, 0xebcb8b, 0x434c5e, 0x3b4252, 0xbf616a,
            ))
        },
    },
    Preset {
        name: "Dracula",
        build: || {
            Some(preset(
                0xbd93f9, 0x6272a4, 0xf1fa8c, 0x44475a, 0x343746, 0xff5555,
            ))
        },
    },
    Preset {
        name: "One Dark",
        build: || {
            Some(preset(
                0x61afef, 0x5c6370, 0xe5c07b, 0x3e4451, 0x2c313a, 0xe06c75,
            ))
        },
    },
    Preset {
        name: "Kanagawa",
        build: || {
            Some(preset(
                0x7e9cd8, 0x727169, 0xe6c384, 0x2d4f67, 0x2a2a37, 0xe46876,
            ))
        },
    },
    Preset {
        name: "Rosé Pine",
        build: || {
            Some(preset(
                0xc4a7e7, 0x6e6a86, 0xf6c177, 0x403d52, 0x26233a, 0xeb6f92,
            ))
        },
    },
    Preset {
        name: "Everforest",
        build: || {
            Some(preset(
                0xa7c080, 0x859289, 0xdbbc7f, 0x475258, 0x374145, 0xe67e80,
            ))
        },
    },
    Preset {
        name: "Solarized Dark",
        build: || {
            Some(preset(
                0x268bd2, 0x586e75, 0xb58900, 0x073642, 0x02303a, 0xdc322f,
            ))
        },
    },
    Preset {
        name: "Monochrome",
        build: || {
            Some(Theme {
                active_border: Style::new().fg(Color::White).add_modifier(Modifier::BOLD),
                inactive_border: Style::new().fg(Color::DarkGray),
                searching_border: Style::new().fg(Color::White).add_modifier(Modifier::BOLD),
                options_text: Style::new().fg(Color::DarkGray),
                selected_line: Style::new().add_modifier(Modifier::REVERSED),
                inactive_selected_line: Style::new().add_modifier(Modifier::BOLD),
                cherry_picked: Style::new().add_modifier(Modifier::REVERSED),
                marked_base: Style::new().add_modifier(Modifier::UNDERLINED),
                unstaged: Color::Red,
                default_fg: Color::Reset,
                border: Some(BorderType::Plain),
            })
        },
    },
];

/// The preset in use, by index into [`PRESETS`]; 0 is the configured
/// theme.
pub fn preset_index() -> usize {
    CHOSEN
        .read()
        .ok()
        .and_then(|chosen| *chosen)
        .map_or(0, |(index, _)| index)
}

/// Use preset `index` (0, or an unknown index, for the configured theme).
pub fn use_preset(index: usize) {
    let chosen = PRESETS
        .get(index)
        .and_then(|preset| (preset.build)())
        .map(|theme| (index, theme));
    if let Ok(mut current) = CHOSEN.write() {
        *current = chosen;
    }
}

/// The index of the preset named `name`.
pub fn preset_named(name: &str) -> Option<usize> {
    PRESETS.iter().position(|preset| preset.name == name)
}

impl Theme {
    /// Read `gui.theme` and `gui.border` over the current values.
    pub fn apply_lazygit(&mut self, gui: &Value) {
        let theme = &gui["theme"];
        let style = |key: &str| parse_style(&theme[key]);
        if let Some(style) = style("activeBorderColor") {
            self.active_border = style;
        }
        if let Some(style) = style("inactiveBorderColor") {
            self.inactive_border = style;
        }
        if let Some(style) = style("searchingActiveBorderColor") {
            self.searching_border = style;
        }
        if let Some(style) = style("optionsTextColor") {
            self.options_text = style;
        }
        if let Some(style) = style("selectedLineBgColor") {
            self.selected_line = as_background(style);
        }
        if let Some(style) = style("inactiveViewSelectedLineBgColor") {
            self.inactive_selected_line = as_background(style);
        }
        let color = |key: &str| style(key).and_then(|style| style.fg);
        if let Some(color) = color("cherryPickedCommitFgColor") {
            self.cherry_picked = self.cherry_picked.fg(color);
        }
        if let Some(color) = color("cherryPickedCommitBgColor") {
            self.cherry_picked = self.cherry_picked.bg(color);
        }
        if let Some(color) = color("markedBaseCommitFgColor") {
            self.marked_base = self.marked_base.fg(color);
        }
        if let Some(color) = color("markedBaseCommitBgColor") {
            self.marked_base = self.marked_base.bg(color);
        }
        if let Some(color) = style("unstagedChangesColor").and_then(|style| style.fg) {
            self.unstaged = color;
        }
        if let Some(color) = style("defaultFgColor").and_then(|style| style.fg) {
            self.default_fg = color;
        }
        if let Some(border) = gui["border"].as_str() {
            self.border = match border {
                "single" => Some(BorderType::Plain),
                "double" => Some(BorderType::Double),
                "bold" => Some(BorderType::Thick),
                "hidden" => None,
                _ => Some(BorderType::Rounded),
            };
        }
    }

    /// A bordered block, thicker when `focused` so the focused window reads
    /// at a glance even where the border colors alone are hard to tell
    /// apart. A hidden border (`gui.border: hidden`) stays hidden either
    /// way, since there is no border to thicken.
    pub fn block<'a>(&self, focused: bool) -> ratatui::widgets::Block<'a> {
        match self.border {
            Some(_) if focused => {
                ratatui::widgets::Block::bordered().border_type(BorderType::Thick)
            }
            Some(border) => ratatui::widgets::Block::bordered().border_type(border),
            // Hidden borders keep the space so layouts and titles stay put.
            None => ratatui::widgets::Block::bordered().border_set(ratatui::symbols::border::EMPTY),
        }
    }

    /// The border style of a window: focused, searching, or neither.
    pub fn border_style(&self, focused: bool, searching: bool) -> Style {
        match (focused, searching) {
            (true, true) => self.searching_border,
            (true, false) => self.active_border,
            _ => self.inactive_border,
        }
    }

    pub fn selection(&self, focused: bool) -> Style {
        if focused {
            self.selected_line
        } else {
            self.inactive_selected_line
        }
    }
}

/// LazyGit's selection colors name a background; a bare attribute such as
/// `reverse` or `bold` stays an attribute.
fn as_background(style: Style) -> Style {
    match style.fg {
        Some(color) => Style::new().bg(color).add_modifier(style.add_modifier),
        None => style,
    }
}

/// A LazyGit color list such as `[green, bold]` or `'#ff00aa'`.
fn parse_style(value: &Value) -> Option<Style> {
    let words: Vec<&str> = match value {
        Value::String(word) => vec![word.as_str()],
        Value::Sequence(words) => words.iter().filter_map(Value::as_str).collect(),
        _ => return None,
    };
    if words.is_empty() {
        return None;
    }
    let mut style = Style::new();
    for word in words {
        let word = word.trim();
        style = match word.to_ascii_lowercase().as_str() {
            "bold" => style.add_modifier(Modifier::BOLD),
            "underline" => style.add_modifier(Modifier::UNDERLINED),
            "reverse" => style.add_modifier(Modifier::REVERSED),
            "italic" => style.add_modifier(Modifier::ITALIC),
            "dim" => style.add_modifier(Modifier::DIM),
            "strikethrough" => style.add_modifier(Modifier::CROSSED_OUT),
            "default" => style.fg(Color::Reset),
            name => match parse_color(name) {
                Some(color) => style.fg(color),
                None => style,
            },
        };
    }
    Some(style)
}

fn parse_color(name: &str) -> Option<Color> {
    if let Some(hex) = name.strip_prefix('#') {
        if hex.len() != 6 {
            return None;
        }
        let value = u32::from_str_radix(hex, 16).ok()?;
        return Some(Color::Rgb(
            (value >> 16) as u8,
            (value >> 8) as u8,
            value as u8,
        ));
    }
    Some(match name {
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" => Color::Magenta,
        "cyan" => Color::Cyan,
        "white" => Color::White,
        _ => return None,
    })
}

/// How a typed filter narrows a list (`gui.filterMode`).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum FilterMode {
    /// The text contains the query, ignoring case.
    #[default]
    Substring,
    /// The query's characters appear in order, ignoring case; better
    /// matches sort first.
    Fuzzy,
}

impl FilterMode {
    pub fn from_lazygit(value: &str) -> Option<Self> {
        match value {
            "substring" => Some(Self::Substring),
            "fuzzy" => Some(Self::Fuzzy),
            _ => None,
        }
    }

    /// How well `text` matches `query`: `None` for no match, otherwise a
    /// score where higher is better. An empty query matches everything.
    pub fn score(self, text: &str, query: &str) -> Option<i64> {
        if query.is_empty() {
            return Some(0);
        }
        let text = text.to_lowercase();
        let query = query.to_lowercase();
        match self {
            Self::Substring => text.contains(&query).then_some(0),
            Self::Fuzzy => fuzzy_score(&text, &query),
        }
    }

    /// Indexes of `items` matching `query`, best first in fuzzy mode and in
    /// their original order otherwise.
    pub fn filter<'a>(
        self,
        items: impl IntoIterator<Item = (usize, &'a str)>,
        query: &str,
    ) -> Vec<usize> {
        let mut scored: Vec<_> = items
            .into_iter()
            .filter_map(|(index, text)| Some((self.score(text, query)?, index)))
            .collect();
        if self == Self::Fuzzy && !query.is_empty() {
            // Stable, so equal scores keep the list's order.
            scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        }
        scored.into_iter().map(|(_, index)| index).collect()
    }
}

/// Subsequence matching with bonuses for consecutive characters and for
/// characters at the start of a word, and a penalty for a late first match.
fn fuzzy_score(text: &str, query: &str) -> Option<i64> {
    let text: Vec<char> = text.chars().collect();
    let mut score = 0i64;
    let mut position = 0;
    let mut previous: Option<usize> = None;
    let mut first = None;
    for wanted in query.chars() {
        let found = (position..text.len()).find(|&index| text[index] == wanted)?;
        first.get_or_insert(found);
        score += 1;
        if previous.is_some_and(|previous| previous + 1 == found) {
            score += 5;
        }
        if found == 0 || text.get(found - 1).is_some_and(|ch| !ch.is_alphanumeric()) {
            score += 3;
        }
        previous = Some(found);
        position = found + 1;
    }
    Some(score * 100 - i64::try_from(first.unwrap_or(0)).unwrap_or(i64::MAX / 2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lazygit_theme_colors() {
        let gui: Value = serde_yaml_ng::from_str(
            "theme:\n  activeBorderColor: [green, bold]\n  selectedLineBgColor: [blue]\n  inactiveBorderColor: ['#102030']\nborder: double\n",
        )
        .unwrap();
        let mut theme = Theme::default();
        theme.apply_lazygit(&gui);
        assert_eq!(
            theme.active_border,
            Style::new().fg(Color::Green).add_modifier(Modifier::BOLD)
        );
        assert_eq!(theme.selected_line, Style::new().bg(Color::Blue));
        assert_eq!(theme.inactive_border.fg, Some(Color::Rgb(0x10, 0x20, 0x30)));
        assert_eq!(theme.border, Some(BorderType::Double));
    }

    #[test]
    fn fuzzy_mode_matches_in_order_and_ranks_tighter_matches_first() {
        let items = ["feature/login-page", "fix-lint", "main", "flp"];
        let mode = FilterMode::Fuzzy;
        let matched = mode.filter(items.iter().copied().enumerate(), "flp");
        assert_eq!(matched[0], 3, "the exact run sorts first");
        assert!(matched.contains(&0));
        assert!(!matched.contains(&2));
        assert_eq!(
            FilterMode::Substring.filter(items.iter().copied().enumerate(), "LOG"),
            [0]
        );
    }
}
