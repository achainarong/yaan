//! Colors for commit rows and `git log --graph` text, as LazyGit and
//! `git log --color` draw them: graph lanes by column, a yellow hash,
//! author initials in a color of their own, and decorations colored by kind.

use std::sync::RwLock;

use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};

pub const HASH: Color = Color::Yellow;

/// Git's graph colors, one per column, repeating.
const LANES: [Color; 6] = [
    Color::Red,
    Color::Green,
    Color::Yellow,
    Color::Blue,
    Color::Magenta,
    Color::Cyan,
];

const AUTHORS: [Color; 10] = [
    Color::Cyan,
    Color::Magenta,
    Color::Green,
    Color::Red,
    Color::Blue,
    Color::LightCyan,
    Color::LightMagenta,
    Color::LightGreen,
    Color::LightRed,
    Color::LightBlue,
];

/// Remote names of the repository last listed, so decorations in previews
/// can tell `origin/main` from a local `feature/main`.
static REMOTES: RwLock<Vec<String>> = RwLock::new(Vec::new());

pub fn set_remotes(remotes: Vec<String>) {
    if let Ok(mut current) = REMOTES.write() {
        *current = remotes;
    }
}

pub fn remotes() -> Vec<String> {
    REMOTES.read().map(|r| r.clone()).unwrap_or_default()
}

/// A graph prefix such as `| * ` with each lane in its column's color.
pub fn graph(graph: &str) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (column, ch) in graph.chars().enumerate() {
        let style = match ch {
            '|' | '_' | '-' | '.' => Style::new().fg(LANES[(column / 2) % LANES.len()]),
            // A diagonal between two lanes takes the color of the one on its right.
            '/' | '\\' => Style::new().fg(LANES[column.div_ceil(2) % LANES.len()]),
            '*' => Style::new().add_modifier(Modifier::BOLD),
            _ => Style::new(),
        };
        match spans.last_mut() {
            Some(last) if last.style == style => last.content.to_mut().push(ch),
            _ => spans.push(Span::styled(ch.to_string(), style)),
        }
    }
    spans
}

/// LazyGit's initials: the first letters of two words, or a single word's
/// first two letters, padded to two columns.
pub fn initials(author: &str) -> String {
    let mut words = author.split_whitespace();
    let initials: String = match (words.next(), words.next()) {
        (Some(first), Some(second)) => first
            .chars()
            .take(1)
            .chain(second.chars().take(1))
            .collect(),
        (Some(only), None) => only.chars().take(2).collect(),
        _ => String::new(),
    };
    format!("{initials:<2}")
}

/// The same author always gets the same color.
pub fn author_color(author: &str) -> Color {
    // FNV-1a: stable across runs, unlike the standard hasher.
    let hash = author
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    AUTHORS[(hash % AUTHORS.len() as u64) as usize]
}

/// `(HEAD -> main, origin/main, tag: v1)` from `%D`'s text, each ref
/// colored as `git log` colors it.
pub fn decorations(refs: &str, remotes: &[String]) -> Vec<Span<'static>> {
    let dim = Style::new().fg(Color::DarkGray);
    let mut spans = vec![Span::styled("(", dim)];
    for (index, reference) in refs.split(", ").enumerate() {
        if index > 0 {
            spans.push(Span::styled(", ", dim));
        }
        if let Some(target) = reference.strip_prefix("HEAD -> ") {
            spans.push(Span::styled("HEAD", head()));
            spans.push(Span::styled(" -> ", dim));
            spans.push(Span::styled(target.to_owned(), branch(target, remotes)));
        } else if let Some(tag) = reference.strip_prefix("tag: ") {
            spans.push(Span::styled("tag: ", dim));
            spans.push(Span::styled(
                tag.to_owned(),
                Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD),
            ));
        } else if reference == "HEAD" {
            spans.push(Span::styled("HEAD", head()));
        } else {
            spans.push(Span::styled(
                reference.to_owned(),
                branch(reference, remotes),
            ));
        }
    }
    spans.push(Span::styled(")", dim));
    spans
}

fn head() -> Style {
    Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
}

fn branch(name: &str, remotes: &[String]) -> Style {
    let name = name.strip_prefix("refs/").unwrap_or(name);
    let remote = name.starts_with("remotes/")
        || remotes.iter().any(|remote| {
            name.strip_prefix(remote.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
        });
    let color = if remote { Color::Red } else { Color::Green };
    Style::new().fg(color).add_modifier(Modifier::BOLD)
}

fn is_graph(ch: char) -> bool {
    matches!(ch, '*' | '|' | '/' | '\\' | '_' | ' ')
}

/// Color a line of `git log --graph --format='%h %d %s'` (yaan's branch
/// preview), or a graph-only line between commits. Other lines give `None`.
pub fn log_line(line: &str) -> Option<Line<'static>> {
    let graph_end = line
        .char_indices()
        .find(|(_, ch)| !is_graph(*ch))
        .map_or(line.len(), |(index, _)| index);
    let (prefix, rest) = line.split_at(graph_end);
    if rest.is_empty() {
        return prefix
            .contains(['|', '/', '\\', '_'])
            .then(|| Line::from(graph(prefix)));
    }
    if !prefix.contains('*') {
        return None;
    }
    let (hash, rest) = rest.split_at(rest.find(' ').unwrap_or(rest.len()));
    if hash.len() < 7 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut spans = graph(prefix);
    spans.push(Span::styled(hash.to_owned(), HASH));
    let mut subject = rest;
    // `%d` text: ` (refs)` before the subject. Refs hold no spaces except
    // after `->`, `tag:`, and the commas between them.
    let trimmed = rest.trim_start();
    if let Some(inner) = trimmed.strip_prefix('(')
        && let Some(end) = inner.find(')')
        && inner[..end].split(", ").all(|reference| {
            !reference.is_empty()
                && !reference
                    .trim_start_matches("HEAD -> ")
                    .trim_start_matches("tag: ")
                    .contains(' ')
        })
    {
        spans.push(Span::raw(rest[..rest.len() - trimmed.len()].to_owned()));
        spans.extend(decorations(&inner[..end], &remotes()));
        subject = &inner[end + 1..];
    }
    spans.push(Span::raw(subject.to_owned()));
    Some(Line::from(spans))
}

/// Headings of `git::preview`'s sections.
const SECTIONS: [&str; 6] = [
    "Status",
    "Unpushed commits",
    "Recent commits",
    "Staged changes",
    "Unstaged changes",
    "Keys",
];

/// Color the repository overview from `git::preview`: the path and URL,
/// section headings, `git status -sb` lines, the commit graph, and the
/// `--stat` bars. `lines` are already made safe to draw.
pub fn overview<'a>(lines: impl IntoIterator<Item = &'a str>) -> Vec<Line<'static>> {
    let heading = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
    let mut section = "";
    lines
        .into_iter()
        .enumerate()
        .map(|(row, line)| {
            if row == 0 {
                return Line::styled(line.to_owned(), Style::new().add_modifier(Modifier::BOLD));
            }
            if let Some(name) = SECTIONS.iter().find(|name| **name == line) {
                section = name;
                return Line::styled(line.to_owned(), heading);
            }
            match section {
                "" if line.contains("://") => Line::styled(line.to_owned(), Color::Blue),
                "Status" => status_line(line),
                "Unpushed commits" | "Recent commits" => {
                    log_line(line).unwrap_or_else(|| Line::raw(line.to_owned()))
                }
                "Staged changes" | "Unstaged changes" => stat_line(line),
                _ => Line::raw(line.to_owned()),
            }
        })
        .collect()
}

/// A `git status -sb` line: `## branch...upstream`, or `XY path` with the
/// staged column green and the unstaged one red.
fn status_line(line: &str) -> Line<'static> {
    let dim = Style::new().fg(Color::DarkGray);
    if let Some(rest) = line.strip_prefix("## ") {
        let (branch, upstream) = rest.split_once("...").unwrap_or((rest, ""));
        let mut spans = vec![
            Span::styled("## ", dim),
            Span::styled(
                branch.to_owned(),
                Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
            ),
        ];
        if !upstream.is_empty() {
            let (name, track) = upstream.split_once(' ').unwrap_or((upstream, ""));
            spans.push(Span::styled("...", dim));
            spans.push(Span::styled(name.to_owned(), Color::Red));
            if !track.is_empty() {
                spans.push(Span::styled(format!(" {track}"), Color::Yellow));
            }
        }
        return Line::from(spans);
    }
    let mut chars = line.chars();
    match (chars.next(), chars.next(), chars.as_str().strip_prefix(' ')) {
        (Some(index), Some(worktree), Some(path)) => {
            let untracked = index == '?' || index == '!';
            Line::from(vec![
                Span::styled(
                    index.to_string(),
                    if untracked { Color::Red } else { Color::Green },
                ),
                Span::styled(worktree.to_string(), Color::Red),
                Span::raw(format!(" {path}")),
            ])
        }
        _ => Line::raw(line.to_owned()),
    }
}

/// A `git diff --stat` line with green `+` and red `-` bars.
fn stat_line(line: &str) -> Line<'static> {
    let Some((name, bar)) = line.rsplit_once(" | ") else {
        return Line::styled(line.to_owned(), Color::DarkGray);
    };
    let mut spans = vec![Span::raw(format!("{name} | "))];
    let plus = bar.find(['+', '-']).unwrap_or(bar.len());
    spans.push(Span::raw(bar[..plus].to_owned()));
    let bars = &bar[plus..];
    let minus = bars.find('-').unwrap_or(bars.len());
    spans.push(Span::styled(bars[..minus].to_owned(), Color::Green));
    spans.push(Span::styled(bars[minus..].to_owned(), Color::Red));
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: &Line) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn initials_follow_lazygit() {
        assert_eq!(initials("Apiseg Chainarong"), "AC");
        assert_eq!(initials("Christoph"), "Ch");
        assert_eq!(initials("X"), "X ");
    }

    #[test]
    fn log_lines_keep_their_text() {
        for line in [
            "* c9d53e6  (HEAD -> main, origin/main, tag: v1) subject here",
            "| * d427a6e  chore(deps): update",
            "* be59b39  (fix) not a ref list",
            "|\\",
            "|/",
        ] {
            let colored = log_line(line).unwrap();
            assert_eq!(text(&colored), line);
        }
    }

    #[test]
    fn other_lines_are_left_alone() {
        for line in ["commit abc", " context", "+* abcdef1 x", "Author: A", ""] {
            assert!(log_line(line).is_none(), "{line}");
        }
    }

    #[test]
    fn overview_keeps_its_text() {
        let text = [
            "/repo",
            "https://example.com/repo",
            "",
            "Status",
            "## main...origin/main [ahead 1]",
            " M file.rs",
            "?? new/",
            "",
            "Recent commits",
            "* 45da6a3 subject",
            "|\\",
            "",
            "Unstaged changes",
            " file.rs | 32 +++++-----",
            " 1 file changed, 5 insertions(+), 5 deletions(-)",
        ];
        let lines = overview(text);
        for (line, original) in lines.iter().zip(text) {
            assert_eq!(super::tests::text(line), original);
        }
    }

    #[test]
    fn remote_branches_are_red() {
        let spans = decorations("HEAD -> main, origin/main", &["origin".into()]);
        let style = |name: &str| {
            spans
                .iter()
                .find(|span| span.content == name)
                .unwrap()
                .style
        };
        assert_eq!(style("main").fg, Some(Color::Green));
        assert_eq!(style("origin/main").fg, Some(Color::Red));
    }
}
