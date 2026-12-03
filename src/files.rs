use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::OsStr,
    ops::RangeInclusive,
    path::{Path, PathBuf},
};

use crate::{Navigation, git::Change};

pub struct Row {
    pub path: PathBuf,
    pub change: Option<usize>,
    pub depth: usize,
    untracked: bool,
}

/// LazyGit's `Ctrl+B` in the files window: show only some changes.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum FileFilter {
    #[default]
    All,
    Staged,
    Unstaged,
    Tracked,
    Untracked,
    Conflicted,
}

impl FileFilter {
    pub fn matches(self, change: &Change) -> bool {
        match self {
            Self::All => true,
            Self::Staged => change.has_staged(),
            Self::Unstaged => change.working != '.' || change.conflicted(),
            Self::Tracked => !change.untracked(),
            Self::Untracked => change.untracked(),
            Self::Conflicted => change.conflicted(),
        }
    }

    pub fn name(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Staged => Some("staged"),
            Self::Unstaged => Some("unstaged"),
            Self::Tracked => Some("tracked"),
            Self::Untracked => Some("untracked"),
            Self::Conflicted => Some("conflicted"),
        }
    }
}

pub struct Files {
    pub nav: Navigation,
    pub rows: Vec<Row>,
    pub tree: bool,
    pub filter: FileFilter,
    collapsed: HashSet<PathBuf>,
    anchor: Option<usize>,
}

#[derive(Default)]
struct Directory<'a> {
    dirs: BTreeMap<&'a OsStr, Directory<'a>>,
    files: BTreeSet<(&'a OsStr, usize)>,
}

impl Directory<'_> {
    fn flatten(
        &self,
        path: &Path,
        depth: usize,
        changes: &[Change],
        collapsed: &HashSet<PathBuf>,
        rows: &mut Vec<Row>,
    ) {
        rows.push(Row {
            path: path.to_owned(),
            change: None,
            depth,
            untracked: false,
        });
        if collapsed.contains(path) {
            return;
        }
        for (name, dir) in &self.dirs {
            dir.flatten(&path.join(name), depth + 1, changes, collapsed, rows);
        }
        rows.extend(self.files.iter().map(|&(_, index)| Row {
            path: changes[index].path.clone(),
            change: Some(index),
            depth: depth + 1,
            untracked: changes[index].untracked(),
        }));
    }
}

impl Files {
    pub fn new(tree: bool) -> Self {
        Self {
            nav: Navigation::default(),
            rows: Vec::new(),
            tree,
            filter: FileFilter::All,
            collapsed: HashSet::new(),
            anchor: None,
        }
    }

    pub fn selected(&self) -> Option<&Row> {
        self.rows.get(self.nav.state.selected()?)
    }

    fn position(&self, path: &Path, file: bool, untracked: Option<bool>) -> Option<usize> {
        let matches = |row: &Row| row.path == path && row.change.is_some() == file;
        if let Some(untracked) = untracked
            && let Some(index) = self
                .rows
                .iter()
                .position(|row| matches(row) && row.untracked == untracked)
        {
            return Some(index);
        }
        self.rows.iter().position(matches)
    }

    pub fn rebuild(&mut self, changes: &[Change], prefer_file: Option<&Path>) {
        let index = self.nav.state.selected().unwrap_or_default();
        let old_rows = std::mem::take(&mut self.rows);
        let previous = old_rows.get(index);
        if let Some(path) = prefer_file {
            for dir in path.ancestors().skip(1) {
                self.collapsed.remove(dir);
            }
        }
        if self.tree && changes.iter().any(|change| self.filter.matches(change)) {
            let mut root = Directory::default();
            for (index, change) in changes.iter().enumerate() {
                if !self.filter.matches(change) {
                    continue;
                }
                let mut parts = change.path.iter();
                let Some(name) = parts.next_back() else {
                    continue;
                };
                let mut dir = &mut root;
                for part in parts {
                    dir = dir.dirs.entry(part).or_default();
                }
                dir.files.insert((name, index));
            }
            root.flatten(Path::new(""), 0, changes, &self.collapsed, &mut self.rows);
        } else {
            let filter = self.filter;
            self.rows.extend(
                changes
                    .iter()
                    .enumerate()
                    .filter(|(_, change)| filter.matches(change))
                    .map(|(index, change)| Row {
                        path: change.path.clone(),
                        change: Some(index),
                        depth: 0,
                        untracked: change.untracked(),
                    }),
            );
            if self.anchor.is_some() {
                // Porcelain status groups tracked and untracked entries separately.
                // Keep the displayed range in order as entries move between groups.
                let mut positions = HashMap::new();
                for (index, row) in old_rows.iter().enumerate() {
                    positions.entry(row.path.as_path()).or_insert(index);
                }
                self.rows.sort_by_key(|row| {
                    positions
                        .get(row.path.as_path())
                        .copied()
                        .unwrap_or(usize::MAX)
                });
            }
        }
        let preferred = prefer_file
            .and_then(|path| self.position(path, true, None))
            .or_else(|| {
                let row = previous?;
                self.position(&row.path, row.change.is_some(), Some(row.untracked))
                    .or_else(|| {
                        if self.tree {
                            row.path
                                .ancestors()
                                .skip(1)
                                .find_map(|dir| self.position(dir, false, None))
                        } else {
                            self.rows
                                .iter()
                                .position(|file| file.path.starts_with(&row.path))
                        }
                    })
            });
        self.nav.select(preferred.unwrap_or(index), self.rows.len());
        self.anchor = self.anchor.and_then(|index| {
            let row = old_rows.get(index)?;
            self.position(&row.path, row.change.is_some(), Some(row.untracked))
        });
    }

    pub fn clear_range(&mut self) -> bool {
        self.anchor.take().is_some()
    }

    pub fn toggle_range(&mut self) {
        if !self.clear_range() {
            self.anchor = self.nav.state.selected();
        }
    }

    pub fn range(&self) -> Option<RangeInclusive<usize>> {
        let start = self.anchor?;
        let end = self.nav.state.selected()?;
        Some(start.min(end)..=start.max(end))
    }

    pub fn targets<'a>(&self, changes: &'a [Change]) -> Vec<&'a Change> {
        let Some(cursor) = self.nav.state.selected() else {
            return Vec::new();
        };
        let range = match self.range() {
            Some(range) => range,
            None => {
                if let Some(index) = self.rows[cursor].change {
                    return vec![&changes[index]];
                }
                cursor..=cursor
            }
        };
        let rows = &self.rows[*range.start()..=*range.end()];
        let files: HashSet<_> = rows.iter().filter_map(|row| row.change).collect();
        let dirs: HashSet<_> = rows
            .iter()
            .filter(|row| row.change.is_none())
            .map(|row| row.path.as_path())
            .collect();
        changes
            .iter()
            .enumerate()
            .filter(|(index, change)| {
                files.contains(index)
                    || self.filter.matches(change)
                        && change
                            .path
                            .ancestors()
                            .skip(1)
                            .any(|dir| dirs.contains(dir))
            })
            .map(|(_, change)| change)
            .collect()
    }

    pub fn collapsed(&self, path: &Path) -> bool {
        self.collapsed.contains(path)
    }

    pub fn toggle_dir(&mut self) {
        if let Some(row) = self.selected()
            && row.change.is_none()
        {
            let path = row.path.clone();
            if !self.collapsed.remove(&path) {
                self.collapsed.insert(path);
            }
            self.clear_range();
        }
    }

    pub fn set_all_collapsed(&mut self, collapsed: bool, changes: &[Change]) {
        self.collapsed.clear();
        if collapsed {
            self.collapsed.extend(
                changes
                    .iter()
                    .flat_map(|change| change.path.ancestors().skip(1).map(Path::to_owned)),
            );
        }
        self.clear_range();
    }
}
