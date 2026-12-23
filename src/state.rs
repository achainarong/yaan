//! What yaan remembers between runs, like LazyGit's `state.yml`: recent
//! repositories, shell command history, diff options, and per repository
//! the last window, its tabs, and the file view.
//!
//! The file lives at `$XDG_STATE_HOME/yaan/state.yml` (default
//! `~/.local/state/yaan/state.yml`), or `YAAN_STATE_FILE` when set. Reading
//! never fails loudly: a missing or damaged file is an empty state.

use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde_yaml_ng::{Mapping, Value};

const RECENT_REPOS: usize = 20;
const SHELL_HISTORY: usize = 1000;

#[derive(Clone, Default, PartialEq, Debug)]
pub struct State {
    pub recent_repos: Vec<PathBuf>,
    /// Every repository the profiles view last found on this computer, so
    /// it lists them at once while it searches again.
    pub known_repos: Vec<PathBuf>,
    /// The profiles view shows the repositories in no group folded.
    pub ungrouped_collapsed: bool,
    pub shell_history: Vec<String>,
    pub ignore_whitespace: Option<bool>,
    pub diff_context: Option<u32>,
    /// The app theme picked in the settings, by name.
    pub app_theme: Option<String>,
    /// The syntax theme picked in the settings, by name.
    pub syntax_theme: Option<String>,
    pub repos: BTreeMap<PathBuf, RepoState>,
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct RepoState {
    /// The focused overview window, by its number key (1–5).
    pub window: Option<u8>,
    /// The tab each side window was left on: a view name and, for a
    /// remote's branches, the remote.
    pub tabs: BTreeMap<u8, (String, Option<String>)>,
    pub file_tree: Option<bool>,
}

pub fn path() -> Option<PathBuf> {
    if let Some(file) = env::var_os("YAAN_STATE_FILE").filter(|file| !file.is_empty()) {
        return Some(file.into());
    }
    let base = env::var_os("XDG_STATE_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .map(|home| PathBuf::from(home).join(".local/state"))
        })?;
    Some(base.join("yaan/state.yml"))
}

impl State {
    pub fn load() -> Self {
        path()
            .and_then(|path| fs::read_to_string(path).ok())
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    fn parse(text: &str) -> Self {
        let Ok(value) = serde_yaml_ng::from_str::<Value>(text) else {
            return Self::default();
        };
        let strings = |value: &Value| -> Vec<String> {
            value
                .as_sequence()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut state = Self {
            recent_repos: strings(&value["recentRepos"])
                .into_iter()
                .map(PathBuf::from)
                .collect(),
            known_repos: strings(&value["knownRepos"])
                .into_iter()
                .map(PathBuf::from)
                .collect(),
            ungrouped_collapsed: value["ungroupedCollapsed"].as_bool().unwrap_or_default(),
            shell_history: strings(&value["shellHistory"]),
            ignore_whitespace: value["ignoreWhitespaceInDiffView"].as_bool(),
            diff_context: value["diffContextSize"]
                .as_u64()
                .and_then(|size| u32::try_from(size).ok()),
            app_theme: value["appTheme"].as_str().map(str::to_owned),
            syntax_theme: value["syntaxTheme"].as_str().map(str::to_owned),
            repos: BTreeMap::new(),
        };
        if let Some(repos) = value["repos"].as_mapping() {
            for (path, repo) in repos {
                let Some(path) = path.as_str() else { continue };
                let mut tabs = BTreeMap::new();
                if let Some(entries) = repo["tabs"].as_mapping() {
                    for (window, tab) in entries {
                        let window = window
                            .as_u64()
                            .or_else(|| window.as_str().and_then(|text| text.parse().ok()))
                            .and_then(|window| u8::try_from(window).ok());
                        if let (Some(window), Some(view)) = (window, tab["view"].as_str()) {
                            let scope = tab["scope"].as_str().map(str::to_owned);
                            tabs.insert(window, (view.to_owned(), scope));
                        }
                    }
                }
                state.repos.insert(
                    PathBuf::from(path),
                    RepoState {
                        window: repo["window"]
                            .as_u64()
                            .and_then(|window| u8::try_from(window).ok()),
                        tabs,
                        file_tree: repo["fileTree"].as_bool(),
                    },
                );
            }
        }
        state
    }

    fn to_yaml(&self) -> Value {
        let list =
            |items: Vec<String>| Value::Sequence(items.into_iter().map(Value::String).collect());
        let mut root = Mapping::new();
        root.insert(
            "recentRepos".into(),
            list(
                self.recent_repos
                    .iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect(),
            ),
        );
        if !self.known_repos.is_empty() {
            root.insert(
                "knownRepos".into(),
                list(
                    self.known_repos
                        .iter()
                        .map(|path| path.to_string_lossy().into_owned())
                        .collect(),
                ),
            );
        }
        if self.ungrouped_collapsed {
            root.insert("ungroupedCollapsed".into(), true.into());
        }
        root.insert("shellHistory".into(), list(self.shell_history.clone()));
        if let Some(ignore) = self.ignore_whitespace {
            root.insert("ignoreWhitespaceInDiffView".into(), ignore.into());
        }
        if let Some(context) = self.diff_context {
            root.insert("diffContextSize".into(), u64::from(context).into());
        }
        if let Some(theme) = &self.app_theme {
            root.insert("appTheme".into(), theme.clone().into());
        }
        if let Some(theme) = &self.syntax_theme {
            root.insert("syntaxTheme".into(), theme.clone().into());
        }
        let mut repos = Mapping::new();
        for (path, repo) in &self.repos {
            let mut entry = Mapping::new();
            if let Some(window) = repo.window {
                entry.insert("window".into(), u64::from(window).into());
            }
            let mut tabs = Mapping::new();
            for (window, (view, scope)) in &repo.tabs {
                let mut tab = Mapping::new();
                tab.insert("view".into(), view.clone().into());
                if let Some(scope) = scope {
                    tab.insert("scope".into(), scope.clone().into());
                }
                tabs.insert(u64::from(*window).into(), Value::Mapping(tab));
            }
            if !tabs.is_empty() {
                entry.insert("tabs".into(), Value::Mapping(tabs));
            }
            if let Some(tree) = repo.file_tree {
                entry.insert("fileTree".into(), tree.into());
            }
            repos.insert(
                path.to_string_lossy().into_owned().into(),
                Value::Mapping(entry),
            );
        }
        root.insert("repos".into(), Value::Mapping(repos));
        Value::Mapping(root)
    }

    /// Write the state atomically, so concurrent yaan processes never leave
    /// a half-written file. The last writer wins.
    pub fn save(&self) -> io::Result<()> {
        let path = path().ok_or_else(|| io::Error::other("No state directory"))?;
        let directory = path
            .parent()
            .ok_or_else(|| io::Error::other("No state directory"))?;
        fs::create_dir_all(directory)?;
        let text = serde_yaml_ng::to_string(&self.to_yaml()).map_err(io::Error::other)?;
        let mut temp = tempfile::NamedTempFile::new_in(directory)?;
        temp.write_all(text.as_bytes())?;
        temp.persist(&path).map_err(|error| error.error)?;
        Ok(())
    }

    /// Put `root` first among the recent repositories.
    pub fn visit(&mut self, root: &Path) {
        self.recent_repos.retain(|path| path != root);
        self.recent_repos.insert(0, root.to_owned());
        self.recent_repos.truncate(RECENT_REPOS);
    }

    pub fn set_shell_history(&mut self, history: &[String]) {
        self.shell_history = history.iter().take(SHELL_HISTORY).cloned().collect();
    }
}

/// Load, change, and save the state in one step, re-reading the file so
/// another yaan's recent changes are kept.
pub fn update(change: impl FnOnce(&mut State)) {
    let mut state = State::load();
    let before = state.clone();
    change(&mut state);
    if state != before {
        let _ = state.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_round_trips_through_yaml() {
        let mut state = State {
            shell_history: vec!["git status".into()],
            ignore_whitespace: Some(true),
            diff_context: Some(5),
            app_theme: Some("Nord".into()),
            syntax_theme: Some("Off".into()),
            ..State::default()
        };
        state.visit(Path::new("/one"));
        state.visit(Path::new("/two"));
        state.visit(Path::new("/one"));
        let mut tabs = BTreeMap::new();
        tabs.insert(3, ("remote-branches".to_owned(), Some("origin".to_owned())));
        state.repos.insert(
            PathBuf::from("/one"),
            RepoState {
                window: Some(4),
                tabs,
                file_tree: Some(false),
            },
        );
        assert_eq!(state.recent_repos, [Path::new("/one"), Path::new("/two")]);
        let text = serde_yaml_ng::to_string(&state.to_yaml()).unwrap();
        assert_eq!(State::parse(&text), state);
        assert_eq!(State::parse("not: [valid"), State::default());
    }
}
