//! The profiles view: identity profiles on the left, created and edited
//! here and saved to `profiles.yml` in yaan's config directory; every
//! repository found under the home folder on the right, with the identity
//! Git uses in each. Enter on a repository applies a profile to its
//! `.git/config`.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, List, ListItem, Paragraph, Wrap},
};
use unicode_width::UnicodeWidthChar;

use crate::{
    Navigation, control, git,
    groups::{self, Group},
    identity::{self, Identity, Match, Profile, Setting},
    repository::ScreenMode,
    typed_character,
};

pub enum Outcome {
    Stay,
    /// Back to the screen it was opened from.
    Close,
    Quit,
    /// `o`: open a group as a workspace, by name, with its repositories.
    OpenGroup(String, Vec<PathBuf>),
}

/// Alt+P opens the view from any screen.
pub fn is_open_key(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('p') && key.modifiers == crossterm::event::KeyModifiers::ALT
}

/// Option+P on macOS, when the terminal does not send Option as Meta: it
/// types `π`. An ordinary character, so it counts only where no text is
/// being typed.
pub fn is_option_key(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('π')
        && !key.modifiers.intersects(
            crossterm::event::KeyModifiers::CONTROL | crossterm::event::KeyModifiers::ALT,
        )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    Profiles,
    Repos,
}

/// What a picker row does: apply a profile, or remove the identity yaan
/// manages from the local config.
#[derive(Clone)]
enum Choice {
    Apply(Profile),
    Clear,
}

impl Choice {
    fn run(&self, path: &Path) -> io::Result<()> {
        match self {
            Self::Apply(profile) => identity::apply(path, profile),
            Self::Clear => identity::clear(path),
        }
    }

    /// The profile name it leaves in a repository.
    fn name(&self) -> Option<String> {
        match self {
            Self::Apply(profile) => Some(profile.name.clone()),
            Self::Clear => None,
        }
    }

    /// The result line for a repository where it worked.
    fn done(&self) -> String {
        match self {
            Self::Apply(profile) => format!("profile {} set", profile.name),
            Self::Clear => "local identity removed".into(),
        }
    }
}

/// The form fields, in order: label, key in `profiles.yml` (empty for the
/// profile's own name), and the hint shown while the field has focus.
const FIELDS: [(&str, &str, &str); 6] = [
    ("Profile", "", "The name you pick this profile by"),
    ("Name", "name", "user.name in commits"),
    ("Email", "email", "user.email in commits"),
    (
        "SSH key",
        "sshKey",
        "Private key file for push and fetch · Ctrl+O choose from ~/.ssh",
    ),
    (
        "Signing key",
        "signingKey",
        "Optional: user.signingkey for signed commits",
    ),
    (
        "SSH command",
        "sshCommand",
        "Optional: a complete core.sshCommand, used instead of the SSH key",
    ),
];
const SSH_KEY_FIELD: usize = 3;

struct Form {
    /// The profile being edited, or `None` for a new one.
    editing: Option<usize>,
    values: [String; 6],
    focus: usize,
    error: Option<String>,
    /// Ctrl+O on the SSH key: key files found in `~/.ssh`.
    keys: Option<(Vec<String>, Navigation)>,
}

impl Form {
    fn new(editing: Option<usize>, profile: Option<&Profile>) -> Self {
        let mut values: [String; 6] = Default::default();
        if let Some(profile) = profile {
            values[0].clone_from(&profile.name);
            for (index, value) in [
                &profile.user_name,
                &profile.email,
                &profile.ssh_key,
                &profile.signing_key,
                &profile.ssh_command,
            ]
            .into_iter()
            .enumerate()
            {
                values[index + 1] = value.clone().unwrap_or_default();
            }
        }
        Self {
            editing,
            values,
            focus: 0,
            error: None,
            keys: None,
        }
    }

    fn profile(&self) -> Profile {
        let mut profile = Profile {
            name: self.values[0].trim().to_owned(),
            ..Profile::default()
        };
        for ((_, key, _), value) in FIELDS.iter().zip(&self.values).skip(1) {
            profile.set(key, value);
        }
        profile
    }
}

/// What the profile picker sets.
enum Target {
    Repo(PathBuf),
    /// The repositories marked with Space.
    Repos(Vec<PathBuf>),
    /// A group: its profile, and every member that is no exception.
    Group(usize),
}

/// What a typed name is for.
enum Naming {
    /// A new group holding these repositories.
    NewGroup(Vec<PathBuf>),
    Rename(usize),
}

enum Popup {
    /// Enter: the profile to set for `target`; `a` asks to set it in every
    /// listed repository instead.
    Picker {
        target: Target,
        nav: Navigation,
        all: bool,
    },
    Form(Form),
    /// `d` on a profile: waiting for `y`.
    Delete(usize),
    /// `g`: the group to put these repositories in, or a new one.
    GroupPicker {
        targets: Vec<PathBuf>,
        nav: Navigation,
    },
    /// A group name being typed.
    Name {
        naming: Naming,
        value: String,
        error: Option<String>,
    },
    /// `d` on a group: waiting for `y`.
    DeleteGroup(usize),
}

/// A row of the repository list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    /// A group's header, by index in `groups`.
    Group(usize),
    /// The header above the repositories in no group.
    Ungrouped,
    /// A repository, by index in `repos`.
    Repo(usize),
}

/// One repository's result in a batch.
struct Applied {
    path: PathBuf,
    line: String,
    ok: bool,
}

/// Every repository's identity, and the problems met reading them.
type Scanned = (Vec<(PathBuf, Identity)>, Vec<String>);

/// How deep below the home folder repositories are searched.
const SEARCH_DEPTH: usize = 8;

enum Scan {
    /// The repositories remembered from the last search, read again.
    Known(Scanned),
    /// The search is over; the list is complete.
    Done(Scanned),
}

pub struct ProfilesView {
    /// The folder searched for repositories: the home folder.
    home: Option<PathBuf>,
    /// Whether found repositories are remembered in yaan's state file.
    remember: bool,
    jobs: usize,
    /// Folders read by the running search, for progress.
    folders: Arc<AtomicUsize>,
    /// The running search walks the folders (`Ctrl+R`, opening), instead of
    /// only reading the known repositories again.
    searching_folders: bool,
    /// `f`: the repository column shows each path instead of the folder
    /// name.
    full_paths: bool,
    /// `profiles.yml`; `None` when the config directory is unknown.
    file: Option<PathBuf>,
    profiles: Vec<Profile>,
    /// The file could not be read; nothing is saved until it is fixed, so
    /// it is never overwritten.
    load_error: Option<String>,
    repos: Vec<(PathBuf, Identity)>,
    issues: Vec<String>,
    /// `groups.yml`; `None` when the config directory is unknown.
    groups_file: Option<PathBuf>,
    groups: Vec<Group>,
    /// `groups.yml` could not be read; it is not written until fixed.
    groups_error: Option<String>,
    /// Repositories marked with Space.
    marked: BTreeSet<PathBuf>,
    /// Repositories inside another listed repository, such as plugins a
    /// project checks out into an ignored folder: hidden unless `N` shows
    /// them or they are in a group.
    nested: HashSet<PathBuf>,
    show_nested: bool,
    /// `+`/`_`: how much room the repositories get.
    screen: ScreenMode,
    /// The "No group" header is folded; kept in the state file.
    ungrouped_collapsed: bool,
    /// How many listed repositories are in no group, folded or not.
    ungrouped: usize,
    rows: Vec<Row>,
    query: String,
    searching: bool,
    focus: Focus,
    profile_nav: Navigation,
    repo_nav: Navigation,
    scanning: Option<Receiver<Scan>>,
    batch: Option<Receiver<Vec<Applied>>>,
    /// The profile the running batch sets, to keep group exceptions up to
    /// date for each repository where it worked; `None` for a group's own
    /// profile, which changes no exception.
    record: Option<Option<String>>,
    report: Option<(Vec<String>, Navigation)>,
    popup: Option<Popup>,
    notice: Option<String>,
    /// `Ctrl+W` was pressed; the next key picks a pane, as in Vim.
    window_prefix: bool,
    help: Option<crate::keys::Help>,
    /// The repository to select once the first scan arrives.
    select: Option<PathBuf>,
}

impl ProfilesView {
    /// Every repository under the home folder, with `select` selected
    /// once found.
    pub fn new(select: Option<PathBuf>, jobs: usize) -> Self {
        let home = std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from);
        let file = crate::config::Config::directory()
            .ok()
            .map(|dir| dir.join("profiles.yml"));
        Self::create(home, true, file, select, jobs)
    }

    fn create(
        home: Option<PathBuf>,
        remember: bool,
        file: Option<PathBuf>,
        select: Option<PathBuf>,
        jobs: usize,
    ) -> Self {
        let groups_file = file
            .as_ref()
            .and_then(|file| file.parent())
            .map(|dir| dir.join("groups.yml"));
        let mut view = Self {
            home,
            remember,
            jobs,
            folders: Arc::new(AtomicUsize::new(0)),
            searching_folders: false,
            full_paths: false,
            file,
            profiles: Vec::new(),
            load_error: None,
            repos: Vec::new(),
            issues: Vec::new(),
            groups_file,
            groups: Vec::new(),
            groups_error: None,
            marked: BTreeSet::new(),
            nested: HashSet::new(),
            show_nested: false,
            screen: ScreenMode::Normal,
            ungrouped_collapsed: remember && crate::state::State::load().ungrouped_collapsed,
            ungrouped: 0,
            rows: Vec::new(),
            query: String::new(),
            searching: false,
            focus: Focus::Repos,
            profile_nav: Navigation::default(),
            repo_nav: Navigation::default(),
            scanning: None,
            batch: None,
            record: None,
            report: None,
            popup: None,
            notice: None,
            window_prefix: false,
            help: None,
            select,
        };
        view.load();
        view.search();
        view
    }

    fn load(&mut self) {
        let Some(file) = &self.file else {
            self.load_error = Some("yaan's config directory is unknown (HOME is unset)".into());
            return;
        };
        match identity::load_profiles(file) {
            Ok(profiles) => {
                self.profiles = profiles;
                self.load_error = None;
            }
            Err(error) => self.load_error = Some(error.to_string()),
        }
        let selected = self.profile_nav.state.selected().unwrap_or_default();
        self.profile_nav.state.select(None);
        self.profile_nav.select(selected, self.profiles.len());
        if let Some(file) = &self.groups_file {
            match groups::load(file, self.home.as_deref()) {
                Ok(groups) => {
                    self.groups = groups;
                    self.groups_error = None;
                }
                Err(error) => self.groups_error = Some(error.to_string()),
            }
        }
        self.regroup();
    }

    /// Search the home folder for repositories on another thread. The ones
    /// remembered from the last search are listed first, while it runs.
    fn search(&mut self) {
        if self.scanning.is_some() {
            return;
        }
        let Some(home) = self.home.clone() else {
            self.notice = Some("HOME is unset; there is no folder to search".into());
            return;
        };
        let (sender, receiver) = mpsc::channel();
        let (jobs, remember, folders) = (self.jobs, self.remember, Arc::clone(&self.folders));
        let first = self.repos.is_empty();
        folders.store(0, Ordering::Relaxed);
        thread::spawn(move || {
            if first && remember {
                let known: Vec<PathBuf> = crate::state::State::load()
                    .known_repos
                    .into_iter()
                    .filter(|path| path.join(".git").exists())
                    .collect();
                if !known.is_empty()
                    && sender
                        .send(Scan::Known(git::identities_of(known, jobs)))
                        .is_err()
                {
                    return;
                }
            }
            let found = git::find_repositories(&home, SEARCH_DEPTH, jobs, &folders);
            if remember {
                let paths = found.clone();
                crate::state::update(|state| state.known_repos = paths);
            }
            let _ = sender.send(Scan::Done(git::identities_of(found, jobs)));
        });
        self.searching_folders = true;
        self.scanning = Some(receiver);
    }

    /// Read the identities of the repositories already listed again, without
    /// searching the folders.
    fn rescan(&mut self) {
        if self.scanning.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let paths: Vec<PathBuf> = self.repos.iter().map(|(path, _)| path.clone()).collect();
        let jobs = self.jobs;
        thread::spawn(move || {
            let _ = sender.send(Scan::Done(git::identities_of(paths, jobs)));
        });
        self.searching_folders = false;
        self.scanning = Some(receiver);
    }

    pub fn busy(&self) -> bool {
        self.batch.is_some()
    }

    pub fn scanning(&self) -> bool {
        self.scanning.is_some()
    }

    pub fn refresh_if_idle(&mut self) {
        if !self.busy() && self.popup.is_none() && self.report.is_none() {
            self.rescan();
        }
    }

    pub fn tick(&mut self) {
        if let Some(receiver) = &self.scanning {
            let ((repos, issues), done) = match receiver.try_recv() {
                Ok(Scan::Known(scanned)) => (scanned, false),
                Ok(Scan::Done(scanned)) => (scanned, true),
                Err(TryRecvError::Empty) => ((Vec::new(), Vec::new()), false),
                Err(TryRecvError::Disconnected) => {
                    self.scanning = None;
                    ((Vec::new(), Vec::new()), false)
                }
            };
            if done {
                self.scanning = None;
                self.searching_folders = false;
            }
            if done || !repos.is_empty() {
                // The repository to select stays wanted until a list has it.
                let wanted = self
                    .select
                    .take_if(|path| done || repos.iter().any(|(repo, _)| repo == path));
                let selected = wanted.or_else(|| self.selected_repo().cloned());
                (self.repos, self.issues) = (sorted_by_name(repos), issues);
                self.nested = nested(&self.repos);
                self.filter(selected);
            }
        }
        if let Some(receiver) = &self.batch {
            let applied = match receiver.try_recv() {
                Ok(applied) => applied,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Vec::new(),
            };
            self.batch = None;
            self.notice = None;
            if let Some(profile) = self.record.take() {
                let mut changed = false;
                for result in applied.iter().filter(|result| result.ok) {
                    changed |= self.record_profile(&result.path, profile.as_deref());
                }
                if changed {
                    self.save_groups();
                }
            }
            let mut report: Vec<String> = applied.into_iter().map(|result| result.line).collect();
            if report.is_empty() {
                report.push("Nothing to change".into());
            }
            let mut nav = Navigation::default();
            nav.select(0, report.len());
            self.report = Some((report, nav));
            self.rescan();
        }
    }

    pub fn paste(&mut self, text: &str) {
        if let Some(Popup::Form(form)) = &mut self.popup {
            if form.keys.is_none() {
                crate::append_paste(&mut form.values[form.focus], text);
            }
        } else if self.searching {
            crate::append_paste(&mut self.query, text);
            self.filter(None);
        }
    }

    fn selected_row(&self) -> Option<Row> {
        self.rows.get(self.repo_nav.state.selected()?).copied()
    }

    fn selected_repo(&self) -> Option<&PathBuf> {
        match self.selected_row()? {
            Row::Repo(index) => self.repos.get(index).map(|(path, _)| path),
            _ => None,
        }
    }

    /// The repositories the list shows.
    fn listed(&self) -> Vec<PathBuf> {
        self.rows
            .iter()
            .filter_map(|row| match row {
                Row::Repo(index) => Some(self.repos[*index].0.clone()),
                _ => None,
            })
            .collect()
    }

    /// How many nested repositories the list leaves out.
    fn hidden_nested(&self) -> usize {
        if self.show_nested {
            return 0;
        }
        self.nested
            .iter()
            .filter(|path| self.group_of(path).is_none())
            .count()
    }

    /// The group `path` belongs to.
    fn group_of(&self, path: &Path) -> Option<usize> {
        self.groups.iter().position(|group| group.contains(path))
    }

    /// What a key acts on: the marked repositories, else the selected one.
    fn targets(&self) -> Vec<PathBuf> {
        if self.marked.is_empty() {
            self.selected_repo().cloned().into_iter().collect()
        } else {
            self.marked.iter().cloned().collect()
        }
    }

    /// Rebuild the rows, keeping the selected repository or group.
    fn regroup(&mut self) {
        match self.selected_row() {
            Some(Row::Group(group)) => {
                let name = self.groups.get(group).map(|group| group.name.clone());
                self.filter(None);
                if let Some(row) = name.and_then(|name| {
                    self.rows.iter().position(
                        |row| matches!(row, Row::Group(index) if self.groups[*index].name == name),
                    )
                }) {
                    self.repo_nav.select(row, self.rows.len());
                }
            }
            _ => {
                let selected = self.selected_repo().cloned();
                self.filter(selected);
            }
        }
    }

    fn relative(&self, path: &Path) -> String {
        display_path(self.home.as_deref(), path)
    }

    /// The repository column: the folder name, or the path after `f`.
    fn label(&self, path: &Path) -> String {
        if self.full_paths {
            self.relative(path)
        } else {
            git::label(&folder_name(path))
        }
    }

    fn filter(&mut self, selected: Option<PathBuf>) {
        let query = self.query.to_lowercase();
        let group_names: HashMap<&Path, &str> = self
            .groups
            .iter()
            .flat_map(|group| {
                group
                    .repos
                    .iter()
                    .map(move |repo| (repo.as_path(), group.name.as_str()))
            })
            .collect();
        let matching: Vec<bool> = self
            .repos
            .iter()
            .map(|(path, identity)| {
                let row = format!(
                    "{} {} {} {} {}",
                    group_names.get(path.as_path()).unwrap_or(&""),
                    self.relative(path),
                    identity.profile.as_deref().unwrap_or_default(),
                    identity
                        .email
                        .as_ref()
                        .map_or("", |email| email.value.as_str()),
                    identity
                        .name
                        .as_ref()
                        .map_or("", |name| name.value.as_str()),
                )
                .to_lowercase();
                query.split_whitespace().all(|word| row.contains(word))
                    && (self.show_nested
                        || !self.nested.contains(path)
                        || group_names.contains_key(path.as_path()))
            })
            .collect();
        let index_of: HashMap<&Path, usize> = self
            .repos
            .iter()
            .enumerate()
            .map(|(index, (path, _))| (path.as_path(), index))
            .collect();
        let mut rows = Vec::new();
        let mut grouped = vec![false; self.repos.len()];
        // Groups in file order, which Ctrl+J/Ctrl+K change.
        for (group, each) in self.groups.iter().enumerate() {
            let mut members: Vec<usize> = each
                .repos
                .iter()
                .filter_map(|repo| index_of.get(repo.as_path()).copied())
                .collect();
            members.sort_unstable();
            for &member in &members {
                grouped[member] = true;
            }
            members.retain(|&member| matching[member]);
            if query.is_empty() {
                rows.push(Row::Group(group));
                // A search shows the matching members of folded groups too.
                if !each.collapsed {
                    rows.extend(members.into_iter().map(Row::Repo));
                }
            } else if !members.is_empty() {
                rows.push(Row::Group(group));
                rows.extend(members.into_iter().map(Row::Repo));
            }
        }
        let rest: Vec<usize> = (0..self.repos.len())
            .filter(|&index| !grouped[index] && matching[index])
            .collect();
        self.ungrouped = rest.len();
        if !self.groups.is_empty() && !rest.is_empty() {
            rows.push(Row::Ungrouped);
            // A search shows the matching repositories even when folded.
            if !self.ungrouped_collapsed || !query.is_empty() {
                rows.extend(rest.into_iter().map(Row::Repo));
            }
        } else {
            rows.extend(rest.into_iter().map(Row::Repo));
        }
        self.rows = rows;
        let index = selected
            .and_then(|path| {
                self.rows
                    .iter()
                    .position(|row| matches!(row, Row::Repo(index) if self.repos[*index].0 == path))
            })
            .unwrap_or_default();
        self.repo_nav.state.select(None);
        self.repo_nav.select(index, self.rows.len());
    }

    /// How many repositories have `name` applied.
    fn users(&self, name: &str) -> usize {
        self.repos
            .iter()
            .filter(|(_, identity)| identity.profile.as_deref() == Some(name))
            .count()
    }

    pub fn handle(&mut self, key: KeyEvent) -> Outcome {
        if let Some(help) = &mut self.help {
            if let crate::keys::Outcome::Close = help.handle(key) {
                self.help = None;
            }
            return Outcome::Stay;
        }
        if let Some((report, nav)) = &mut self.report {
            if matches!(key.code, KeyCode::Esc | KeyCode::Enter)
                || typed_character(key) == Some('q')
            {
                self.report = None;
            } else {
                nav.handle(key, report.len());
            }
            return Outcome::Stay;
        }
        if self.busy() {
            return Outcome::Stay;
        }
        if self.popup.is_some() {
            self.handle_popup(key);
            return Outcome::Stay;
        }
        if self.searching {
            self.handle_search(key);
            return Outcome::Stay;
        }
        if self.window_prefix {
            self.window_prefix = false;
            self.notice = None;
            match key.code {
                KeyCode::Left => self.focus = Focus::Profiles,
                KeyCode::Right => self.focus = Focus::Repos,
                _ => match typed_character(key) {
                    Some('h') => self.focus = Focus::Profiles,
                    Some('l') => self.focus = Focus::Repos,
                    Some('w' | 'W' | 'p') => self.toggle_focus(),
                    _ if control(key, 'w') => self.toggle_focus(),
                    _ => {}
                },
            }
            return Outcome::Stay;
        }
        if control(key, 'w') {
            self.window_prefix = true;
            self.notice = Some("Ctrl+W · h profiles · l repositories · w/p switch".into());
            return Outcome::Stay;
        }
        if control(key, 'r') {
            self.load();
            self.search();
            return Outcome::Stay;
        }
        match (key.code, typed_character(key)) {
            (_, Some('?')) => {
                self.help = Some(crate::keys::Help::new(Some("Profiles")));
                return Outcome::Stay;
            }
            (_, Some('q')) => return Outcome::Quit,
            (KeyCode::Esc, _) if !self.marked.is_empty() => {
                self.marked.clear();
                return Outcome::Stay;
            }
            (KeyCode::Esc, _) if !self.query.is_empty() => {
                self.query.clear();
                self.filter(None);
                return Outcome::Stay;
            }
            (KeyCode::Esc, _) => return Outcome::Close,
            (KeyCode::Tab | KeyCode::BackTab, _) => {
                self.toggle_focus();
                return Outcome::Stay;
            }
            (KeyCode::Left, _) | (_, Some('h')) => {
                self.focus = Focus::Profiles;
                return Outcome::Stay;
            }
            (KeyCode::Right, _) | (_, Some('l')) => {
                self.focus = Focus::Repos;
                return Outcome::Stay;
            }
            (_, Some('/' | 'i')) => {
                self.focus = Focus::Repos;
                self.searching = true;
                return Outcome::Stay;
            }
            (_, Some('n')) => {
                self.open_form(None);
                return Outcome::Stay;
            }
            (_, Some('f')) => {
                self.full_paths = !self.full_paths;
                return Outcome::Stay;
            }
            _ => {}
        }
        if let Some(ch @ ('+' | '_')) = typed_character(key) {
            self.screen = self.screen.step(ch == '+');
            if self.screen == ScreenMode::Full {
                self.focus = Focus::Repos;
            }
            return Outcome::Stay;
        }
        match self.focus {
            Focus::Profiles => self.handle_profiles(key),
            Focus::Repos if control(key, 'j') => self.move_group(1),
            Focus::Repos if control(key, 'k') => self.move_group(-1),
            Focus::Repos if typed_character(key) == Some('o') => return self.open_group(),
            Focus::Repos => self.handle_repos(key),
        }
        Outcome::Stay
    }

    fn toggle_focus(&mut self) {
        self.focus = match self.focus {
            Focus::Profiles => Focus::Repos,
            Focus::Repos => Focus::Profiles,
        };
    }

    fn handle_search(&mut self, key: KeyEvent) {
        if matches!(key.code, KeyCode::Esc | KeyCode::Enter) {
            self.searching = false;
        } else if control(key, 'n') || control(key, 'j') || key.code == KeyCode::Down {
            self.repo_nav.select(
                self.repo_nav.state.selected().unwrap_or_default() + 1,
                self.rows.len(),
            );
        } else if control(key, 'p') || control(key, 'k') || key.code == KeyCode::Up {
            self.repo_nav.select(
                self.repo_nav
                    .state
                    .selected()
                    .unwrap_or_default()
                    .saturating_sub(1),
                self.rows.len(),
            );
        } else if control(key, 'w') {
            self.query.clear();
            self.filter(None);
        } else if key.code == KeyCode::Backspace {
            self.query.pop();
            self.filter(None);
        } else if let Some(ch) = typed_character(key) {
            self.query.push(ch);
            self.filter(None);
        }
    }

    fn handle_profiles(&mut self, key: KeyEvent) {
        let selected = self.profile_nav.state.selected();
        match (key.code, typed_character(key)) {
            (KeyCode::Enter, _) | (_, Some('e')) => {
                if let Some(index) = selected {
                    self.open_form(Some(index));
                }
            }
            (_, Some('d')) => {
                if let Some(index) = selected
                    && self.writable()
                {
                    self.popup = Some(Popup::Delete(index));
                }
            }
            _ => {
                self.profile_nav.handle(key, self.profiles.len());
            }
        }
    }

    fn handle_repos(&mut self, key: KeyEvent) {
        let row = self.selected_row();
        match (key.code, typed_character(key), row) {
            (KeyCode::Enter, _, _) => self.open_picker(),
            (_, Some(' '), Some(Row::Repo(index))) => {
                let path = self.repos[index].0.clone();
                if !self.marked.remove(&path) {
                    self.marked.insert(path);
                }
            }
            (_, Some(' '), Some(Row::Group(group))) => {
                let members: Vec<PathBuf> = self.groups[group]
                    .repos
                    .iter()
                    .filter(|repo| self.repos.iter().any(|(path, _)| path == *repo))
                    .cloned()
                    .collect();
                if members.iter().all(|member| self.marked.contains(member)) {
                    for member in &members {
                        self.marked.remove(member);
                    }
                } else {
                    self.marked.extend(members);
                }
            }
            (_, Some('g'), _) => self.open_group_picker(),
            (_, Some('z'), _) => self.fold(),
            (_, Some('N'), _) => {
                self.show_nested = !self.show_nested;
                self.notice = Some(if self.show_nested {
                    format!(
                        "Showing {} inside other repositories",
                        count(self.nested.len())
                    )
                } else {
                    "Hiding repositories inside other repositories (unless grouped)".into()
                });
                self.regroup();
            }
            (_, Some(fold @ ('-' | '=')), _) => self.fold_all(fold == '-'),
            (_, Some('x'), _) => self.leave_groups(),
            (_, Some('r'), Some(Row::Group(group))) => {
                if self.groups_writable() {
                    self.popup = Some(Popup::Name {
                        value: self.groups[group].name.clone(),
                        naming: Naming::Rename(group),
                        error: None,
                    });
                }
            }
            (_, Some('d'), Some(Row::Group(group))) => {
                if self.groups_writable() {
                    self.popup = Some(Popup::DeleteGroup(group));
                }
            }
            _ => {
                self.repo_nav.handle(key, self.rows.len());
            }
        }
    }

    /// Ctrl+J/Ctrl+K: move the selected group (or the selected repository's
    /// group) one place down or up; `groups.yml` keeps the order.
    fn move_group(&mut self, step: isize) {
        let Some(Row::Group(group)) = self.selected_header() else {
            return;
        };
        let Some(target) = group
            .checked_add_signed(step)
            .filter(|target| *target < self.groups.len())
        else {
            return;
        };
        if !self.groups_writable() {
            return;
        }
        self.groups.swap(group, target);
        self.save_groups();
        // Indexes changed: follow the moved group by its new index.
        self.refold(Some(Row::Group(target)));
    }

    /// `o`: the selected group, or the selected repository's group, as a
    /// workspace.
    fn open_group(&mut self) -> Outcome {
        let Some(Row::Group(group)) = self.selected_header() else {
            self.notice = Some("Select a group, or a repository in one, to open it".into());
            return Outcome::Stay;
        };
        let group = &self.groups[group];
        let repos: Vec<PathBuf> = group
            .repos
            .iter()
            .filter(|repo| repo.join(".git").exists())
            .cloned()
            .collect();
        if repos.is_empty() {
            self.notice = Some(format!("Group {} has no repositories", group.name));
            return Outcome::Stay;
        }
        Outcome::OpenGroup(group.name.clone(), repos)
    }

    /// `z`: fold or unfold the selected group, or the selected
    /// repository's group ("No group" included); its header stays
    /// selected.
    fn fold(&mut self) {
        match self.selected_header() {
            Some(Row::Group(group)) => {
                self.groups[group].collapsed = !self.groups[group].collapsed;
                self.save_groups();
            }
            Some(Row::Ungrouped) => self.fold_ungrouped(!self.ungrouped_collapsed),
            _ => return,
        }
        self.refold(self.selected_header());
    }

    /// `-` folds every group, `=` unfolds every group, "No group" included.
    fn fold_all(&mut self, collapsed: bool) {
        if self.groups.is_empty() {
            return;
        }
        let header = self.selected_header();
        for each in &mut self.groups {
            each.collapsed = collapsed;
        }
        self.save_groups();
        self.fold_ungrouped(collapsed);
        if collapsed {
            self.refold(header);
        } else {
            self.regroup();
        }
    }

    fn fold_ungrouped(&mut self, collapsed: bool) {
        self.ungrouped_collapsed = collapsed;
        if self.remember {
            crate::state::update(|state| state.ungrouped_collapsed = collapsed);
        }
    }

    /// The header of the selected row's group: the row itself on a header,
    /// "No group" for a repository in none (when there are groups).
    fn selected_header(&self) -> Option<Row> {
        match self.selected_row()? {
            Row::Repo(index) => match self.group_of(&self.repos[index].0) {
                Some(group) => Some(Row::Group(group)),
                None if !self.groups.is_empty() => Some(Row::Ungrouped),
                None => None,
            },
            header => Some(header),
        }
    }

    /// Rebuild the rows after folding, selecting `header`.
    fn refold(&mut self, header: Option<Row>) {
        let Some(header) = header else {
            self.regroup();
            return;
        };
        self.filter(None);
        if let Some(row) = self.rows.iter().position(|row| *row == header) {
            self.repo_nav.select(row, self.rows.len());
        }
    }

    /// Whether `groups.yml` may be written; explains why not otherwise.
    fn groups_writable(&mut self) -> bool {
        match (&self.groups_error, &self.groups_file) {
            (Some(error), _) => {
                self.notice = Some(format!("Fix groups.yml first (Ctrl+R reloads): {error}"));
                false
            }
            (None, None) => {
                self.notice = Some("yaan's config directory is unknown".into());
                false
            }
            (None, Some(_)) => true,
        }
    }

    fn save_groups(&mut self) {
        let (None, Some(file)) = (&self.groups_error, &self.groups_file) else {
            return;
        };
        if let Err(error) = groups::save(file, self.home.as_deref(), &self.groups) {
            self.notice = Some(format!("groups.yml: {error}"));
        }
    }

    /// Keep a group member's exception in step with the profile just set in
    /// it; true when the group changed.
    fn record_profile(&mut self, path: &Path, profile: Option<&str>) -> bool {
        let Some(group) = self.group_of(path) else {
            return false;
        };
        let before = self.groups[group].clone();
        self.groups[group].record(path, profile);
        self.groups[group] != before
    }

    fn open_group_picker(&mut self) {
        let targets = self.targets();
        if targets.is_empty() {
            self.notice = Some("Select a repository, or mark some with Space, first".into());
            return;
        }
        if !self.groups_writable() {
            return;
        }
        let mut nav = Navigation::default();
        nav.select(0, self.groups.len() + 1);
        self.popup = Some(Popup::GroupPicker { targets, nav });
    }

    /// Put `targets` in `group`, out of any other group. A group with a
    /// profile sets it in them.
    fn join_group(&mut self, group: usize, targets: Vec<PathBuf>) {
        groups::join(&mut self.groups, group, &targets);
        self.save_groups();
        self.marked.clear();
        let name = self.groups[group].name.clone();
        self.notice = Some(format!("Added {} to group {name}", count(targets.len())));
        let profile = self.groups[group]
            .profile
            .as_ref()
            .and_then(|profile| self.profiles.iter().find(|known| known.name == *profile))
            .cloned();
        if let Some(profile) = profile {
            self.start_batch(targets, Choice::Apply(profile), None);
        }
        self.regroup();
    }

    /// `x`: take the marked repositories, or the selected one, out of their
    /// groups. Their settings stay.
    fn leave_groups(&mut self) {
        let targets = self.targets();
        if !targets.iter().any(|target| self.group_of(target).is_some()) {
            self.notice = Some("Not in a group".into());
            return;
        }
        if !self.groups_writable() {
            return;
        }
        for group in &mut self.groups {
            for target in &targets {
                group.remove(target);
            }
        }
        self.save_groups();
        self.marked.clear();
        self.notice = Some(format!("Took {} out of their group", count(targets.len())));
        self.regroup();
    }

    /// Whether `profiles.yml` may be written; explains why not otherwise.
    fn writable(&mut self) -> bool {
        match &self.load_error {
            Some(error) => {
                self.notice = Some(format!("Fix profiles.yml first (Ctrl+R reloads): {error}"));
                false
            }
            None => true,
        }
    }

    fn open_form(&mut self, editing: Option<usize>) {
        if !self.writable() {
            return;
        }
        let profile = editing.and_then(|index| self.profiles.get(index));
        self.popup = Some(Popup::Form(Form::new(editing, profile)));
    }

    fn open_picker(&mut self) {
        let target = if !self.marked.is_empty() {
            Target::Repos(self.marked.iter().cloned().collect())
        } else {
            match self.selected_row() {
                Some(Row::Repo(index)) => Target::Repo(self.repos[index].0.clone()),
                Some(Row::Group(group)) => Target::Group(group),
                _ => return,
            }
        };
        if self.profiles.is_empty() {
            self.focus = Focus::Profiles;
            self.notice = Some("No profiles yet: press n to create one".into());
            return;
        }
        let current_name = match &target {
            Target::Repo(path) => self
                .repos
                .iter()
                .find(|(repo, _)| repo == path)
                .and_then(|(_, identity)| identity.profile.clone()),
            Target::Group(group) => self.groups[*group].profile.clone(),
            Target::Repos(_) => None,
        };
        let current = current_name
            .and_then(|name| {
                self.profiles
                    .iter()
                    .position(|profile| profile.name == name)
            })
            .unwrap_or_default();
        let mut nav = Navigation::default();
        nav.select(current, self.profiles.len() + 1);
        self.popup = Some(Popup::Picker {
            target,
            nav,
            all: false,
        });
    }

    fn handle_popup(&mut self, key: KeyEvent) {
        let Some(popup) = self.popup.take() else {
            return;
        };
        self.popup = match popup {
            Popup::Picker { target, nav, all } => self.handle_picker(key, target, nav, all),
            Popup::Form(form) => self.handle_form(key, form),
            Popup::GroupPicker { targets, mut nav } => match key.code {
                KeyCode::Esc => None,
                KeyCode::Enter => match nav.state.selected() {
                    Some(group) if group < self.groups.len() => {
                        self.join_group(group, targets);
                        None
                    }
                    _ => Some(Popup::Name {
                        naming: Naming::NewGroup(targets),
                        value: String::new(),
                        error: None,
                    }),
                },
                _ => {
                    nav.handle(key, self.groups.len() + 1);
                    Some(Popup::GroupPicker { targets, nav })
                }
            },
            Popup::Name {
                naming,
                mut value,
                error,
            } => match key.code {
                KeyCode::Esc => None,
                KeyCode::Enter => self.name_group(naming, value),
                KeyCode::Backspace => {
                    value.pop();
                    Some(Popup::Name {
                        naming,
                        value,
                        error,
                    })
                }
                _ => {
                    if control(key, 'w') || control(key, 'u') {
                        value.clear();
                    } else if let Some(ch) = typed_character(key) {
                        value.push(ch);
                    }
                    Some(Popup::Name {
                        naming,
                        value,
                        error,
                    })
                }
            },
            Popup::DeleteGroup(group) => {
                if typed_character(key) == Some('y') {
                    if group < self.groups.len() {
                        let removed = self.groups.remove(group);
                        self.save_groups();
                        self.notice = Some(format!(
                            "Deleted group {}; its repositories keep their settings",
                            removed.name
                        ));
                        self.regroup();
                    }
                    None
                } else if key.code == KeyCode::Esc || typed_character(key) == Some('n') {
                    None
                } else {
                    Some(Popup::DeleteGroup(group))
                }
            }
            Popup::Delete(index) => {
                if typed_character(key) == Some('y') {
                    self.delete(index);
                    None
                } else if key.code == KeyCode::Esc || typed_character(key) == Some('n') {
                    None
                } else {
                    Some(Popup::Delete(index))
                }
            }
        };
    }

    /// Create or rename a group; the popup stays open with the reason when
    /// the name cannot be used.
    fn name_group(&mut self, naming: Naming, value: String) -> Option<Popup> {
        let name = value.trim().to_owned();
        let renaming = match &naming {
            Naming::Rename(group) => Some(*group),
            Naming::NewGroup(_) => None,
        };
        let problem = if name.is_empty() {
            Some("Give the group a name".to_owned())
        } else if self
            .groups
            .iter()
            .enumerate()
            .any(|(index, group)| group.name == name && Some(index) != renaming)
        {
            Some(format!("A group named {name} exists already"))
        } else {
            None
        };
        if problem.is_some() {
            return Some(Popup::Name {
                naming,
                value,
                error: problem,
            });
        }
        match naming {
            Naming::Rename(group) => {
                if let Some(group) = self.groups.get_mut(group) {
                    group.name = name;
                }
                self.save_groups();
                self.regroup();
            }
            Naming::NewGroup(targets) => {
                self.groups.push(Group {
                    name,
                    ..Group::default()
                });
                self.join_group(self.groups.len() - 1, targets);
            }
        }
        None
    }

    fn choice(&self, index: Option<usize>) -> Choice {
        match index.and_then(|index| self.profiles.get(index)) {
            Some(profile) => Choice::Apply(profile.clone()),
            None => Choice::Clear,
        }
    }

    fn handle_picker(
        &mut self,
        key: KeyEvent,
        target: Target,
        mut nav: Navigation,
        all: bool,
    ) -> Option<Popup> {
        let choice = self.choice(nav.state.selected());
        if all {
            return match (key.code, typed_character(key)) {
                (_, Some('y')) => {
                    let name = choice.name();
                    self.start_batch(self.listed(), choice, Some(name));
                    None
                }
                (KeyCode::Esc, _) | (_, Some('n' | 'q')) => Some(Popup::Picker {
                    target,
                    nav,
                    all: false,
                }),
                _ => Some(Popup::Picker { target, nav, all }),
            };
        }
        match (key.code, typed_character(key)) {
            (KeyCode::Esc, _) | (_, Some('q')) => None,
            (_, Some('a')) => Some(Popup::Picker {
                target,
                nav,
                all: true,
            }),
            (KeyCode::Enter, _) => {
                match target {
                    Target::Repo(path) => self.apply_to(&path, &choice),
                    Target::Repos(paths) => {
                        let name = choice.name();
                        self.marked.clear();
                        self.start_batch(paths, choice, Some(name));
                    }
                    Target::Group(group) => self.set_group_profile(group, choice),
                }
                None
            }
            _ => {
                nav.handle(key, self.profiles.len() + 1);
                Some(Popup::Picker { target, nav, all })
            }
        }
    }

    /// Apply to one repository and read its identity again.
    fn apply_to(&mut self, path: &Path, choice: &Choice) {
        let name = self.relative(path);
        let result = choice.run(path);
        self.notice = Some(match &result {
            Ok(()) => format!("{name}: {}", choice.done()),
            Err(error) => format!("{name}: {error}"),
        });
        if result.is_ok() && self.record_profile(path, choice.name().as_deref()) {
            self.save_groups();
        }
        if let Some((_, identity)) = self.repos.iter_mut().find(|(repo, _)| repo == path) {
            match identity::read(path) {
                Ok(read) => *identity = read,
                Err(error) => self.notice = Some(format!("{name}: {error}")),
            }
        }
    }

    /// Set a group's profile, and set it in every member that is no
    /// exception.
    fn set_group_profile(&mut self, group: usize, choice: Choice) {
        if !self.groups_writable() || group >= self.groups.len() {
            return;
        }
        self.groups[group].profile = choice.name();
        self.save_groups();
        let followers: Vec<PathBuf> = self.groups[group]
            .followers()
            .into_iter()
            .filter(|repo| self.repos.iter().any(|(path, _)| path == repo))
            .collect();
        self.start_batch(followers, choice, None);
    }

    /// Set `choice` in each of `paths` on another thread; the results open
    /// as a report. `record` is the profile to keep group exceptions in step
    /// with, or `None` when a group's own profile is set.
    fn start_batch(&mut self, paths: Vec<PathBuf>, choice: Choice, record: Option<Option<String>>) {
        let targets: Vec<(PathBuf, String)> = paths
            .into_iter()
            .map(|path| {
                let name = self.relative(&path);
                (path, name)
            })
            .collect();
        self.notice = Some(format!("Updating {}…", count(targets.len())));
        self.record = record;
        let (sender, receiver) = mpsc::channel();
        self.batch = Some(receiver);
        thread::spawn(move || {
            let applied = targets
                .into_iter()
                .map(|(path, name)| match choice.run(&path) {
                    Ok(()) => Applied {
                        line: format!("{name}: {}", choice.done()),
                        ok: true,
                        path,
                    },
                    Err(error) => Applied {
                        line: format!("{name}: {error}"),
                        ok: false,
                        path,
                    },
                })
                .collect();
            let _ = sender.send(applied);
        });
    }

    fn handle_form(&mut self, key: KeyEvent, mut form: Form) -> Option<Popup> {
        if let Some((keys, mut nav)) = form.keys.take() {
            match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    if let Some(key) = nav.state.selected().and_then(|index| keys.get(index)) {
                        form.values[SSH_KEY_FIELD] = format!("~/.ssh/{key}");
                    }
                }
                _ => {
                    nav.handle(key, keys.len());
                    form.keys = Some((keys, nav));
                }
            }
            return Some(Popup::Form(form));
        }
        let field = &mut form.values[form.focus];
        match key.code {
            KeyCode::Esc => return None,
            KeyCode::Enter => return self.save(form),
            KeyCode::Tab | KeyCode::Down => form.focus = (form.focus + 1) % FIELDS.len(),
            KeyCode::BackTab | KeyCode::Up => {
                form.focus = (form.focus + FIELDS.len() - 1) % FIELDS.len();
            }
            KeyCode::Backspace => {
                field.pop();
            }
            _ if control(key, 'w') || control(key, 'u') => field.clear(),
            _ if control(key, 'o') && form.focus == SSH_KEY_FIELD => {
                let keys = ssh_keys();
                if keys.is_empty() {
                    form.error = Some("No key files found in ~/.ssh".into());
                } else {
                    let mut nav = Navigation::default();
                    nav.select(0, keys.len());
                    form.keys = Some((keys, nav));
                }
            }
            _ => {
                if let Some(ch) = typed_character(key) {
                    field.push(ch);
                }
            }
        }
        Some(Popup::Form(form))
    }

    /// Check the form and write `profiles.yml`; the form stays open with
    /// the reason when it cannot be saved.
    fn save(&mut self, mut form: Form) -> Option<Popup> {
        let profile = form.profile();
        let problem = if profile.name.is_empty() {
            Some("Give the profile a name".to_owned())
        } else if self
            .profiles
            .iter()
            .enumerate()
            .any(|(index, other)| other.name == profile.name && Some(index) != form.editing)
        {
            Some(format!("A profile named {} exists already", profile.name))
        } else if profile.is_empty() {
            Some("Fill in at least one setting".to_owned())
        } else {
            profile
                .missing_key()
                .map(|path| format!("SSH key {} does not exist", path.display()))
        };
        if let Some(problem) = problem {
            form.error = Some(problem);
            return Some(Popup::Form(form));
        }
        let mut profiles = self.profiles.clone();
        let renamed = form
            .editing
            .and_then(|index| profiles.get(index))
            .map(|old| old.name.clone())
            .filter(|old| *old != profile.name);
        let index = match form.editing {
            Some(index) if index < profiles.len() => {
                profiles[index] = profile.clone();
                index
            }
            _ => {
                profiles.push(profile.clone());
                profiles.len() - 1
            }
        };
        if let Err(error) = self.write(&profiles) {
            form.error = Some(error.to_string());
            return Some(Popup::Form(form));
        }
        self.profiles = profiles;
        self.profile_nav.select(index, self.profiles.len());
        if let Some(old) = &renamed {
            let mut changed = false;
            for group in &mut self.groups {
                for value in
                    std::iter::once(&mut group.profile).chain(group.exceptions.values_mut())
                {
                    if value.as_deref() == Some(old.as_str()) {
                        *value = Some(profile.name.clone());
                        changed = true;
                    }
                }
            }
            if changed {
                self.save_groups();
            }
        }
        self.notice = Some(match renamed {
            Some(old) if self.users(&old) > 0 => format!(
                "Saved {}; {} repositories still use the old name {old}: apply it to them again",
                profile.name,
                self.users(&old)
            ),
            _ if self.users(&profile.name) > 0 => format!(
                "Saved {}; repositories that use it change only when you apply it again",
                profile.name
            ),
            _ => format!("Saved {}", profile.name),
        });
        None
    }

    fn delete(&mut self, index: usize) {
        if index >= self.profiles.len() {
            return;
        }
        let mut profiles = self.profiles.clone();
        let removed = profiles.remove(index);
        match self.write(&profiles) {
            Ok(()) => {
                self.profiles = profiles;
                self.profile_nav.select(index, self.profiles.len());
                if self.profiles.is_empty() {
                    self.profile_nav.state.select(None);
                }
                self.notice = Some(format!("Deleted {}", removed.name));
            }
            Err(error) => self.notice = Some(error.to_string()),
        }
    }

    fn write(&self, profiles: &[Profile]) -> io::Result<()> {
        if let Some(error) = &self.load_error {
            return Err(io::Error::other(format!("Fix profiles.yml first: {error}")));
        }
        let file = self
            .file
            .as_ref()
            .ok_or_else(|| io::Error::other("yaan's config directory is unknown"))?;
        identity::save_profiles(file, profiles)
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        let [title, status, contents, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(2),
        ])
        .areas(frame.area());
        frame.render_widget(
            Line::styled(
                format!(
                    " yaan / profiles · every repository under {}",
                    self.home
                        .as_deref()
                        .map_or_else(|| "?".into(), |home| git::label(&home.to_string_lossy()))
                ),
                Color::Cyan,
            ),
            title,
        );
        if let Some(help) = &mut self.help {
            let area = Rect {
                y: status.y,
                height: footer.bottom().saturating_sub(status.y),
                ..status
            };
            help.draw(frame, area);
            return;
        }
        let mode = if self.searching { "SEARCH" } else { "NORMAL" };
        // The selected repository's path: names alone can repeat.
        let file = self
            .selected_repo()
            .map_or_else(String::new, |path| format!("  {}", self.relative(path)));
        let scanning = if self.searching_folders {
            format!(
                " · searching… {} folders",
                self.folders.load(Ordering::Relaxed)
            )
        } else if self.scanning.is_some() {
            " · reading…".into()
        } else {
            String::new()
        };
        let marked = if self.marked.is_empty() {
            String::new()
        } else {
            format!(" · {} marked", self.marked.len())
        };
        let hidden = self.hidden_nested();
        let marked = if hidden == 0 {
            marked
        } else {
            format!("{marked} · {hidden} nested hidden, N shows")
        };
        frame.render_widget(
            Line::raw(format!(
                " {mode} /{}  [repos: {}/{}{marked}{scanning}]{file}",
                self.query,
                self.listed().len(),
                self.repos.len()
            )),
            status,
        );
        if let Some((report, nav)) = &mut self.report {
            let list = List::new(report.iter().map(|line| git::label(line)))
                .block(Block::bordered().title("Profile results · Esc close"))
                .highlight_symbol("› ")
                .highlight_style(crate::theme::get().selection(true));
            nav.set_page(contents.height);
            frame.render_stateful_widget(list, contents, &mut nav.state);
            return;
        }
        // `+` gives the repositories more room: the profiles pane narrows,
        // then goes. Moving to the hidden pane shows it again.
        if self.screen == ScreenMode::Full && self.focus == Focus::Profiles {
            self.screen = ScreenMode::Normal;
        }
        let share = match self.screen {
            ScreenMode::Normal => 32,
            ScreenMode::Half => 18,
            ScreenMode::Full => 0,
        };
        let [left, right] = if contents.width >= 100 {
            Layout::horizontal([Constraint::Percentage(share), Constraint::Fill(1)]).areas(contents)
        } else {
            Layout::vertical([
                Constraint::Percentage(share + share / 10),
                Constraint::Fill(1),
            ])
            .areas(contents)
        };
        if self.screen != ScreenMode::Full {
            self.draw_profiles(frame, left);
        }
        self.draw_repos(frame, right);
        self.draw_footer(frame, footer);
        self.draw_popup(frame);
    }

    fn pane(&self, focus: Focus) -> Style {
        if self.focus == focus {
            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(Color::DarkGray)
        }
    }

    fn draw_profiles(&mut self, frame: &mut Frame, area: Rect) {
        let block = Block::bordered()
            .border_style(self.pane(Focus::Profiles))
            .title(format!("Profiles ({})", self.profiles.len()))
            .title_bottom(Line::styled(
                self.file.as_deref().map_or_else(String::new, |file| {
                    format!(" {} ", display_path(self.home.as_deref(), file))
                }),
                Color::DarkGray,
            ));
        if let Some(error) = &self.load_error {
            frame.render_widget(
                Paragraph::new(format!(
                    "{}\n\nFix the file, then press Ctrl+R.",
                    git::label(error)
                ))
                .style(Style::new().fg(Color::Red))
                .wrap(Wrap { trim: false })
                .block(block),
                area,
            );
            return;
        }
        if self.profiles.is_empty() {
            frame.render_widget(
                Paragraph::new("No profiles yet.\n\nPress n to create one: a name, email and SSH key you can apply to any repository.")
                    .style(Style::new().fg(Color::DarkGray))
                    .wrap(Wrap { trim: false })
                    .block(block),
                area,
            );
            return;
        }
        let selected = self.profile_nav.state.selected();
        let items: Vec<ListItem> = self
            .profiles
            .iter()
            .enumerate()
            .map(|(index, profile)| {
                let users = self.users(&profile.name);
                let mut lines = vec![Line::from(vec![
                    Span::styled(
                        git::label(&profile.name),
                        Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        match users {
                            0 => String::new(),
                            1 => "  1 repository".into(),
                            users => format!("  {users} repositories"),
                        },
                        Color::DarkGray,
                    ),
                ])];
                let details = [profile.email.as_deref(), profile.user_name.as_deref()]
                    .into_iter()
                    .flatten()
                    .map(git::label)
                    .collect::<Vec<_>>()
                    .join(" · ");
                lines.push(Line::raw(format!("  {details}")));
                let key = match (&profile.ssh_command, &profile.ssh_key) {
                    (Some(_), _) => "custom SSH command".to_owned(),
                    (None, Some(key)) => file_name(key),
                    (None, None) => "default SSH".into(),
                };
                let style = if profile.missing_key().is_some() {
                    Style::new().fg(Color::Red)
                } else {
                    Style::new().fg(Color::DarkGray)
                };
                let missing = if profile.missing_key().is_some() {
                    " (missing)"
                } else {
                    ""
                };
                lines.push(Line::styled(
                    format!("  {}{missing}", git::label(&key)),
                    style,
                ));
                ListItem::new(plain_if(Some(index) == selected, lines))
            })
            .collect();
        let list = List::new(items)
            .block(block)
            .highlight_symbol("› ")
            .highlight_style(crate::theme::get().selection(self.focus == Focus::Profiles));
        self.profile_nav.set_page(area.height / 3);
        frame.render_stateful_widget(list, area, &mut self.profile_nav.state);
    }

    fn draw_repos(&mut self, frame: &mut Frame, area: Rect) {
        let block = Block::bordered()
            .border_style(self.pane(Focus::Repos))
            .title("Repositories");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let [header, rows] =
            Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(inner);
        let grouped = !self.groups.is_empty();
        // Repositories under a group header are indented; a mark takes the
        // first two columns.
        let labels: Vec<String> = self
            .rows
            .iter()
            .map(|row| match row {
                Row::Repo(index) => {
                    let path = &self.repos[*index].0;
                    let mark = if self.marked.contains(path) {
                        "● "
                    } else {
                        "  "
                    };
                    let indent = if grouped { "  " } else { "" };
                    format!("{indent}{mark}{}", self.label(path))
                }
                _ => String::new(),
            })
            .collect();
        let longest = labels
            .iter()
            .map(|label| unicode_width::UnicodeWidthStr::width(label.as_str()))
            .max()
            .unwrap_or_default();
        let widths = column_widths(inner.width.saturating_sub(2), longest);
        let titles: String = ["Repository", "Profile", "Email", "SSH key", "Name"]
            .into_iter()
            .zip(widths)
            .map(|(text, width)| column(text, width))
            .collect::<Vec<_>>()
            .join(" ");
        frame.render_widget(Line::styled(format!("  {titles}"), Color::DarkGray), header);
        if self.rows.is_empty() {
            let message = if self.scanning.is_some() && self.repos.is_empty() {
                "Searching your home folder for repositories…"
            } else if self.repos.is_empty() {
                "No Git repositories found"
            } else {
                "No matching repositories"
            };
            frame.render_widget(Paragraph::new(message), rows);
            return;
        }
        let selected = self.repo_nav.state.selected();
        let items: Vec<ListItem> = self
            .rows
            .iter()
            .zip(&labels)
            .enumerate()
            .map(|(position, (row, label))| {
                let line = match row {
                    Row::Group(group) => self.group_header(*group),
                    Row::Ungrouped => Line::styled(
                        format!(
                            "{} No group · {}",
                            if self.ungrouped_collapsed && self.query.is_empty() {
                                "▶"
                            } else {
                                "▼"
                            },
                            count(self.ungrouped)
                        ),
                        Style::new()
                            .fg(Color::DarkGray)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Row::Repo(index) => {
                        let (path, identity) = &self.repos[*index];
                        let note = self.group_of(path).and_then(|group| {
                            let group = &self.groups[group];
                            if group.exceptions.contains_key(path) {
                                Some(("*", Color::Blue))
                            } else if group.profile.is_some() && group.profile != identity.profile {
                                Some(("≠", Color::Yellow))
                            } else {
                                None
                            }
                        });
                        identity_row(label, identity, &self.profiles, widths, note)
                    }
                };
                ListItem::new(plain_if(Some(position) == selected, vec![line]))
            })
            .collect();
        let list = List::new(items)
            .highlight_symbol("› ")
            .highlight_style(crate::theme::get().selection(self.focus == Focus::Repos));
        self.repo_nav.set_page(rows.height.saturating_add(2));
        frame.render_stateful_widget(list, rows, &mut self.repo_nav.state);
    }

    /// A group's header row: its name, profile, size and exceptions.
    fn group_header(&self, group: usize) -> Line<'static> {
        let group = &self.groups[group];
        let present = group
            .repos
            .iter()
            .filter(|repo| self.repos.iter().any(|(path, _)| path == *repo))
            .count();
        let mut spans = vec![
            Span::styled(
                format!(
                    "{} {}",
                    if group.collapsed && self.query.is_empty() {
                        "▶"
                    } else {
                        "▼"
                    },
                    git::label(&group.name)
                ),
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" · "),
            match &group.profile {
                Some(profile) => Span::styled(git::label(profile), Color::Green),
                None => Span::styled("no profile", Color::DarkGray),
            },
            Span::styled(format!(" · {}", count(present)), Color::DarkGray),
        ];
        if !group.exceptions.is_empty() {
            spans.push(Span::styled(
                format!(
                    " · {} exception{}",
                    group.exceptions.len(),
                    if group.exceptions.len() == 1 { "" } else { "s" }
                ),
                Color::Blue,
            ));
        }
        Line::from(spans)
    }

    fn draw_footer(&self, frame: &mut Frame, area: Rect) {
        let keys: Vec<&str> = if self.searching {
            vec![
                "type to search",
                "↑/↓ move",
                "Enter keep",
                "^W clear",
                "Esc done",
            ]
        } else if self.focus == Focus::Profiles {
            vec![
                "n new",
                "e edit",
                "d delete",
                "l repositories",
                "^R reload",
                "Esc back",
                "q quit",
            ]
        } else {
            let mut keys = Vec::new();
            if let Some(Row::Group(_)) = self.selected_row() {
                keys.extend([
                    "Enter set group profile",
                    "o open as workspace",
                    "^J/^K move",
                    "z fold",
                    "-/= fold all",
                    "Space mark all",
                    "r rename",
                    "d delete",
                ]);
            } else if self.marked.is_empty() {
                keys.extend([
                    "Enter set profile",
                    "Space mark",
                    "g group",
                    "x ungroup",
                    "z fold",
                ]);
            } else {
                keys.extend([
                    "Enter set marked",
                    "g group marked",
                    "x ungroup",
                    "Esc unmark",
                ]);
            }
            keys.extend([
                "/ search",
                if self.full_paths {
                    "f names"
                } else {
                    "f paths"
                },
                if self.show_nested {
                    "N hide nested"
                } else {
                    "N show nested"
                },
                "+/_ size",
                "n new profile",
                "h edit profiles",
                "^R rescan",
                "Esc back",
                "q quit",
            ]);
            keys
        };
        let mut lines = vec![Line::styled(
            crate::fit_keys(&keys, area.width),
            Color::DarkGray,
        )];
        if let Some(notice) = &self.notice {
            lines.push(Line::styled(
                format!(" {}", git::label(notice)),
                Color::Yellow,
            ));
        } else if let Some(issue) = self.issues.first() {
            lines.push(Line::styled(
                format!(
                    " {} scan issue(s): {}",
                    self.issues.len(),
                    git::label(issue)
                ),
                Color::Yellow,
            ));
        }
        frame.render_widget(Paragraph::new(lines), area);
    }

    fn draw_popup(&mut self, frame: &mut Frame) {
        let area = frame.area();
        let width = area.width.saturating_sub(4).min(78);
        match &mut self.popup {
            None => {}
            Some(Popup::Delete(index)) => {
                let Some(profile) = self.profiles.get(*index) else {
                    return;
                };
                let users = self.users(&profile.name);
                let body = format!(
                    "Delete profile {}?\n\n{}",
                    git::label(&profile.name),
                    if users == 0 {
                        "No repository uses it.".to_owned()
                    } else {
                        format!(
                            "{users} repositories keep its settings in their .git/config and show it as (gone)."
                        )
                    }
                );
                let popup = crate::actions::centered(area, width, 7);
                frame.render_widget(Clear, popup);
                frame.render_widget(
                    Paragraph::new(body).wrap(Wrap { trim: false }).block(
                        Block::bordered()
                            .border_type(BorderType::Rounded)
                            .border_style(Style::new().fg(Color::Red))
                            .title(Line::styled(
                                " Delete profile ",
                                Style::new().add_modifier(Modifier::BOLD),
                            ))
                            .title_bottom(Line::styled(" y delete · Esc cancel ", Color::DarkGray)),
                    ),
                    popup,
                );
            }
            Some(Popup::Picker { target, nav, all }) => {
                let name = match target {
                    Target::Repo(path) => display_path(self.home.as_deref(), path),
                    Target::Repos(paths) => format!("{} marked", count(paths.len())),
                    Target::Group(group) => {
                        let group = &self.groups[*group];
                        let exceptions = group.exceptions.len();
                        format!(
                            "group {}{}",
                            git::label(&group.name),
                            match exceptions {
                                0 => String::new(),
                                1 => " (1 exception keeps its own)".into(),
                                _ => format!(" ({exceptions} exceptions keep their own)"),
                            }
                        )
                    }
                };
                let title = Line::styled(
                    format!(" Identity for {name} "),
                    Style::new().add_modifier(Modifier::BOLD),
                );
                if *all {
                    let choice = nav
                        .state
                        .selected()
                        .and_then(|index| self.profiles.get(index))
                        .map_or_else(
                            || "Remove the local name, email, SSH key and signing key".to_owned(),
                            |profile| format!("Set profile {}", git::label(&profile.name)),
                        );
                    let body = format!(
                        "{choice} in all {} repositories the list shows (the search applies).\n\nOnly each repository's .git/config changes.",
                        self.listed().len()
                    );
                    let popup = crate::actions::centered(area, width, 7);
                    frame.render_widget(Clear, popup);
                    frame.render_widget(
                        Paragraph::new(body).wrap(Wrap { trim: false }).block(
                            Block::bordered()
                                .border_type(BorderType::Rounded)
                                .title(title)
                                .title_bottom(Line::styled(
                                    " y apply · Esc back ",
                                    Color::DarkGray,
                                )),
                        ),
                        popup,
                    );
                    return;
                }
                let selected = nav.state.selected();
                let mut items: Vec<ListItem> = self
                    .profiles
                    .iter()
                    .enumerate()
                    .map(|(index, profile)| {
                        let key = match (&profile.ssh_command, &profile.ssh_key) {
                            (Some(_), _) => "custom SSH".to_owned(),
                            (None, Some(key)) => file_name(key),
                            (None, None) => "default SSH".into(),
                        };
                        let details = [profile.email.clone(), profile.user_name.clone(), Some(key)]
                            .into_iter()
                            .flatten()
                            .map(|text| git::label(&text))
                            .collect::<Vec<_>>()
                            .join(" · ");
                        let line = Line::from(vec![
                            Span::styled(
                                format!("{} ", column(&git::label(&profile.name), 14)),
                                Color::Cyan,
                            ),
                            Span::raw(details),
                        ]);
                        ListItem::new(plain_if(Some(index) == selected, vec![line]))
                    })
                    .collect();
                let none = Line::styled(
                    format!(
                        "{} remove the local identity (global settings apply)",
                        column("None", 14)
                    ),
                    Color::DarkGray,
                );
                items.push(ListItem::new(plain_if(
                    selected == Some(self.profiles.len()),
                    vec![none],
                )));
                let height = u16::try_from(items.len())
                    .unwrap_or(u16::MAX)
                    .saturating_add(2);
                let popup = crate::actions::centered(area, width, height);
                frame.render_widget(Clear, popup);
                let list = List::new(items)
                    .block(
                        Block::bordered()
                            .border_type(BorderType::Rounded)
                            .title(title)
                            .title_bottom(Line::styled(
                                " Enter apply · a all listed · Esc cancel ",
                                Color::DarkGray,
                            )),
                    )
                    .highlight_symbol("› ")
                    .highlight_style(crate::theme::get().selection(true));
                nav.set_page(popup.height);
                frame.render_stateful_widget(list, popup, &mut nav.state);
            }
            Some(Popup::Form(form)) => draw_form(frame, area, width, form),
            Some(Popup::GroupPicker { targets, nav }) => {
                let selected = nav.state.selected();
                let mut items: Vec<ListItem> = self
                    .groups
                    .iter()
                    .enumerate()
                    .map(|(index, group)| {
                        let line = Line::from(vec![
                            Span::styled(
                                format!("{} ", column(&git::label(&group.name), 20)),
                                Color::Cyan,
                            ),
                            Span::styled(
                                format!(
                                    "{} · {}",
                                    group
                                        .profile
                                        .as_deref()
                                        .map_or("no profile".into(), git::label),
                                    count(group.repos.len())
                                ),
                                Color::DarkGray,
                            ),
                        ]);
                        ListItem::new(plain_if(Some(index) == selected, vec![line]))
                    })
                    .collect();
                items.push(ListItem::new(plain_if(
                    selected == Some(self.groups.len()),
                    vec![Line::styled("New group…", Color::Green)],
                )));
                let height = u16::try_from(items.len())
                    .unwrap_or(u16::MAX)
                    .saturating_add(2);
                let popup = crate::actions::centered(area, width, height);
                frame.render_widget(Clear, popup);
                let list = List::new(items)
                    .block(
                        Block::bordered()
                            .border_type(BorderType::Rounded)
                            .title(Line::styled(
                                format!(" Put {} in a group ", count(targets.len())),
                                Style::new().add_modifier(Modifier::BOLD),
                            ))
                            .title_bottom(Line::styled(
                                " Enter choose · Esc cancel ",
                                Color::DarkGray,
                            )),
                    )
                    .highlight_symbol("› ")
                    .highlight_style(crate::theme::get().selection(true));
                nav.set_page(popup.height);
                frame.render_stateful_widget(list, popup, &mut nav.state);
            }
            Some(Popup::Name {
                naming,
                value,
                error,
            }) => {
                let title = match naming {
                    Naming::NewGroup(targets) => {
                        format!(" New group for {} ", count(targets.len()))
                    }
                    Naming::Rename(_) => " Rename group ".to_owned(),
                };
                let mut lines = vec![Line::from(vec![
                    Span::styled("Name ", Color::Cyan),
                    Span::raw(git::label(value)),
                    Span::styled("▏", Color::Cyan),
                ])];
                if let Some(error) = error {
                    lines.push(Line::styled(
                        git::label(error),
                        Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
                    ));
                }
                let height = u16::try_from(lines.len()).unwrap_or(1).saturating_add(2);
                let popup = crate::actions::centered(area, width.min(60), height);
                frame.render_widget(Clear, popup);
                frame.render_widget(
                    Paragraph::new(lines).block(
                        Block::bordered()
                            .border_type(BorderType::Rounded)
                            .title(Line::styled(
                                title,
                                Style::new().add_modifier(Modifier::BOLD),
                            ))
                            .title_bottom(Line::styled(
                                " Enter save · ^W clear · Esc cancel ",
                                Color::DarkGray,
                            )),
                    ),
                    popup,
                );
            }
            Some(Popup::DeleteGroup(group)) => {
                let Some(group) = self.groups.get(*group) else {
                    return;
                };
                let body = format!(
                    "Delete group {}?\n\nIts {} keep their profiles; only the group goes.",
                    git::label(&group.name),
                    count(group.repos.len())
                );
                let popup = crate::actions::centered(area, width, 6);
                frame.render_widget(Clear, popup);
                frame.render_widget(
                    Paragraph::new(body).wrap(Wrap { trim: false }).block(
                        Block::bordered()
                            .border_type(BorderType::Rounded)
                            .border_style(Style::new().fg(Color::Red))
                            .title(Line::styled(
                                " Delete group ",
                                Style::new().add_modifier(Modifier::BOLD),
                            ))
                            .title_bottom(Line::styled(" y delete · Esc cancel ", Color::DarkGray)),
                    ),
                    popup,
                );
            }
        }
    }
}

/// A group by name (ignoring case) from `groups.yml` in yaan's config
/// directory, with the repositories in it that still exist, for
/// `yaan --group`.
pub fn find_group(name: &str) -> Result<(String, Vec<PathBuf>), String> {
    let directory = crate::config::Config::directory().map_err(|error| error.to_string())?;
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from);
    let file = directory.join("groups.yml");
    let all = groups::load(&file, home.as_deref()).map_err(|error| error.to_string())?;
    let Some(group) = all
        .iter()
        .find(|group| group.name.eq_ignore_ascii_case(name.trim()))
    else {
        let names: Vec<&str> = all.iter().map(|group| group.name.as_str()).collect();
        return Err(if names.is_empty() {
            format!(
                "no group named {name}: {} has no groups yet (make them in the profiles view, Alt+P)",
                file.display()
            )
        } else {
            format!("no group named {name}; groups: {}", names.join(", "))
        });
    };
    let repos: Vec<PathBuf> = group
        .repos
        .iter()
        .filter(|repo| repo.join(".git").exists())
        .cloned()
        .collect();
    if repos.is_empty() {
        return Err(format!("group {} has no repositories", group.name));
    }
    Ok((group.name.clone(), repos))
}

/// `1 repository`, `3 repositories`.
pub fn count(repositories: usize) -> String {
    if repositories == 1 {
        "1 repository".into()
    } else {
        format!("{repositories} repositories")
    }
}

/// The selected row loses its own colors, so the theme's selection (often
/// reversed colors) covers it evenly instead of in patches.
pub fn plain_if(selected: bool, lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    if !selected {
        return lines;
    }
    lines
        .into_iter()
        .map(|line| {
            Line::from(
                line.spans
                    .into_iter()
                    .map(|span| Span::raw(span.content))
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

/// A repository's path, with `~` for the home folder.
fn display_path(home: Option<&Path>, path: &Path) -> String {
    let shown = match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(relative) => Path::new("~").join(relative),
        None => path.to_owned(),
    };
    git::label(&shown.to_string_lossy())
}

fn draw_form(frame: &mut Frame, area: Rect, width: u16, form: &mut Form) {
    let label_width = 13;
    let mut lines: Vec<Line> = FIELDS
        .iter()
        .zip(&form.values)
        .enumerate()
        .map(|(index, ((label, _, _), value))| {
            let focused = index == form.focus;
            let label_style = if focused {
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(Color::DarkGray)
            };
            let mut spans = vec![
                Span::styled(format!("{} ", column(label, label_width)), label_style),
                Span::raw(git::label(value)),
            ];
            if focused {
                spans.push(Span::styled("▏", Color::Cyan));
            }
            Line::from(spans)
        })
        .collect();
    lines.push(Line::raw(""));
    lines.push(Line::styled(FIELDS[form.focus].2, Color::DarkGray));
    if let Some(error) = &form.error {
        lines.push(Line::styled(
            git::label(error),
            Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        ));
    }
    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2);
    let popup = crate::actions::centered(area, width, height);
    frame.render_widget(Clear, popup);
    let title = if form.editing.is_some() {
        " Edit profile "
    } else {
        " New profile "
    };
    frame.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }).block(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .title(Line::styled(
                    title,
                    Style::new().add_modifier(Modifier::BOLD),
                ))
                .title_bottom(Line::styled(
                    " Tab/↓ next · Shift+Tab/↑ back · ^W clear · Enter save · Esc cancel ",
                    Color::DarkGray,
                )),
        ),
        popup,
    );
    if let Some((keys, nav)) = &mut form.keys {
        let height = u16::try_from(keys.len())
            .unwrap_or(u16::MAX)
            .saturating_add(2)
            .min(area.height);
        // Just under the SSH key line, so the fields above stay readable.
        let below = Rect {
            y: popup.y.saturating_add(2 + SSH_KEY_FIELD as u16),
            ..crate::actions::centered(area, width.saturating_sub(8), height)
        };
        let below = below.intersection(area);
        frame.render_widget(Clear, below);
        let list = List::new(keys.iter().map(|key| ListItem::new(git::label(key))))
            .block(
                Block::bordered()
                    .border_type(BorderType::Rounded)
                    .title(" Keys in ~/.ssh ")
                    .title_bottom(Line::styled(" Enter choose · Esc back ", Color::DarkGray)),
            )
            .highlight_symbol("› ")
            .highlight_style(crate::theme::get().selection(true));
        nav.set_page(below.height);
        frame.render_stateful_widget(list, below, &mut nav.state);
    }
}

/// Private key files in `~/.ssh`: files with a `.pub` partner, or whose
/// first line marks a private key.
fn ssh_keys() -> Vec<String> {
    let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) else {
        return Vec::new();
    };
    let directory = PathBuf::from(home).join(".ssh");
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return Vec::new();
    };
    let mut keys: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| !name.ends_with(".pub") && !name.starts_with('.'))
        .filter(|name| {
            let path = directory.join(name);
            path.with_file_name(format!("{name}.pub")).is_file() || starts_like_a_key(&path)
        })
        .collect();
    keys.sort();
    keys
}

fn starts_like_a_key(path: &Path) -> bool {
    use std::io::Read;
    let mut start = [0u8; 40];
    std::fs::File::open(path)
        .and_then(|mut file| file.read(&mut start))
        .is_ok_and(|read| {
            let start = &start[..read];
            start.starts_with(b"-----BEGIN") && start.windows(11).any(|word| word == b"PRIVATE KEY")
        })
}

fn file_name(path: &str) -> String {
    Path::new(path).file_name().map_or_else(
        || path.to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Column widths for the repository table, from the space inside its
/// borders: the email gets the most, the name what is left.
fn column_widths(width: u16, longest: usize) -> [u16; 5] {
    let longest = u16::try_from(longest).unwrap_or(u16::MAX);
    let repo = longest.clamp(12, (width / 3).max(12));
    let profile = (width / 6).clamp(14, 22);
    let email = (width / 4).clamp(16, 34);
    let key = (width / 7).clamp(10, 22);
    let used = repo + profile + email + key + 4;
    [repo, profile, email, key, width.saturating_sub(used).max(4)]
}

/// A repository's own folder name.
fn folder_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy())
        .into_owned()
}

/// The repositories inside another one of `repos`.
fn nested(repos: &[(PathBuf, Identity)]) -> HashSet<PathBuf> {
    let all: HashSet<&Path> = repos.iter().map(|(path, _)| path.as_path()).collect();
    repos
        .iter()
        .filter(|(path, _)| path.ancestors().skip(1).any(|parent| all.contains(parent)))
        .map(|(path, _)| path.clone())
        .collect()
}

/// Repositories by folder name, case ignored, then by path.
fn sorted_by_name(mut repos: Vec<(PathBuf, Identity)>) -> Vec<(PathBuf, Identity)> {
    repos.sort_by_cached_key(|(path, _)| (folder_name(path).to_lowercase(), path.clone()));
    repos
}

/// `value` in `width` columns, keeping its end: a long path shows the
/// repository's own folder rather than where it starts.
fn tail(value: &str, width: u16) -> String {
    let width = usize::from(width);
    let cells: usize = value.chars().map(|ch| ch.width().unwrap_or_default()).sum();
    if cells <= width {
        return column(value, width as u16);
    }
    let mut kept = Vec::new();
    let mut used = 1;
    for ch in value.chars().rev() {
        let cells = ch.width().unwrap_or_default();
        if used + cells > width {
            break;
        }
        used += cells;
        kept.push(ch);
    }
    let text: String = std::iter::once('…').chain(kept.into_iter().rev()).collect();
    column(&text, width as u16)
}

/// A repository row: the profile applied, then the email, SSH key and name
/// Git uses, each marked with its level when it is not the repository's
/// own.
fn identity_row(
    path: &str,
    identity: &Identity,
    profiles: &[Profile],
    widths: [u16; 5],
    note: Option<(&str, Color)>,
) -> Line<'static> {
    let (profile, profile_style) = match identity.matching(profiles) {
        Match::Profile(name) => (name, Style::new().fg(Color::Green)),
        Match::Changed(name) => (format!("{name} (edited)"), Style::new().fg(Color::Yellow)),
        Match::Unknown(name) => (
            format!("{name} (gone)"),
            Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        ),
        Match::None => ("none".into(), Style::new().fg(Color::DarkGray)),
    };
    let scoped = |setting: Option<&Setting>, value: String| match setting {
        Some(setting) if setting.scope == "local" => (value, Style::new()),
        Some(setting) => (
            format!("{value} ({})", setting.scope),
            Style::new().fg(Color::DarkGray),
        ),
        None => ("unset".into(), Style::new().fg(Color::Red)),
    };
    let value = |setting: &Option<Setting>| {
        setting
            .as_ref()
            .map(|setting| setting.value.clone())
            .unwrap_or_default()
    };
    let (email, email_style) = scoped(identity.email.as_ref(), value(&identity.email));
    let (key, key_style) = match &identity.ssh_command {
        None => ("default".into(), Style::new().fg(Color::DarkGray)),
        setting => scoped(setting.as_ref(), identity.ssh_label()),
    };
    let (name, name_style) = scoped(identity.name.as_ref(), value(&identity.name));
    Line::from(vec![
        format!("{} ", tail(path, widths[0])).into(),
        profile_cell(&git::label(&profile), profile_style, note, widths[1]),
        " ".into(),
        Span::styled(column(&git::label(&email), widths[2]), email_style),
        " ".into(),
        Span::styled(column(&git::label(&key), widths[3]), key_style),
        " ".into(),
        Span::styled(column(&git::label(&name), widths[4]), name_style),
    ])
}

/// The profile column, with a mark after the name: `*` for a group member
/// with its own profile (an exception), `≠` for one that differs from its
/// group's profile without being an exception.
fn profile_cell(
    profile: &str,
    style: Style,
    note: Option<(&str, Color)>,
    width: u16,
) -> Span<'static> {
    match note {
        None => Span::styled(column(profile, width), style),
        Some((note, color)) => {
            // One span keeps the column aligned; the note's color wins.
            Span::styled(column(&format!("{profile} {note}"), width), color)
        }
    }
}

fn column(value: &str, width: u16) -> String {
    let mut remaining = usize::from(width);
    let mut output = String::new();
    for ch in value.chars() {
        let cells = ch.width().unwrap_or_default();
        if cells > remaining {
            break;
        }
        remaining -= cells;
        output.push(ch);
    }
    output.extend(std::iter::repeat_n(' ', remaining));
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    fn press(view: &mut ProfilesView, code: KeyCode) {
        view.handle(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn typing(view: &mut ProfilesView, text: &str) {
        for ch in text.chars() {
            press(view, KeyCode::Char(ch));
        }
    }

    fn view(file: PathBuf) -> ProfilesView {
        // An empty home of its own: the test never searches the real one
        // or writes yaan's state file.
        let home = tempfile::tempdir().unwrap().keep();
        ProfilesView::create(Some(home), false, Some(file), None, 1)
    }

    #[test]
    fn creates_and_deletes_a_profile_through_the_form() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("profiles.yml");
        let mut view = view(file.clone());

        press(&mut view, KeyCode::Char('n'));
        typing(&mut view, "work");
        press(&mut view, KeyCode::Enter);
        // Nothing but a name is refused, and the form stays open.
        assert!(matches!(&view.popup, Some(Popup::Form(form)) if form.error.is_some()));
        press(&mut view, KeyCode::Tab);
        press(&mut view, KeyCode::Tab);
        typing(&mut view, "work@example.com");
        press(&mut view, KeyCode::Enter);
        assert!(view.popup.is_none());
        let saved = identity::load_profiles(&file).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].name, "work");
        assert_eq!(saved[0].email.as_deref(), Some("work@example.com"));

        // A second profile with the same name is refused.
        press(&mut view, KeyCode::Char('n'));
        typing(&mut view, "work");
        press(&mut view, KeyCode::Tab);
        typing(&mut view, "Example User");
        press(&mut view, KeyCode::Enter);
        assert!(
            matches!(&view.popup, Some(Popup::Form(form)) if form.error.as_deref().is_some_and(|error| error.contains("exists")))
        );
        press(&mut view, KeyCode::Esc);

        view.focus = Focus::Profiles;
        press(&mut view, KeyCode::Char('d'));
        press(&mut view, KeyCode::Char('y'));
        assert_eq!(identity::load_profiles(&file).unwrap(), []);
    }

    #[test]
    fn never_overwrites_a_profile_file_it_cannot_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("profiles.yml");
        std::fs::write(&file, "work:\n  emial: typo@example.com\n").unwrap();
        let mut view = view(file.clone());
        assert!(view.load_error.is_some());
        press(&mut view, KeyCode::Char('n'));
        assert!(view.popup.is_none());
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "work:\n  emial: typo@example.com\n"
        );
    }

    /// Run the view's background work until it is idle.
    fn settle(view: &mut ProfilesView) {
        for _ in 0..500 {
            view.tick();
            if view.scanning.is_none() && view.batch.is_none() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the view did not settle");
    }

    fn select_row(view: &mut ProfilesView, wanted: Row) {
        let row = view.rows.iter().position(|row| *row == wanted).unwrap();
        view.repo_nav.select(row, view.rows.len());
    }

    fn repo_row(view: &ProfilesView, name: &str) -> Row {
        Row::Repo(
            view.repos
                .iter()
                .position(|(path, _)| path.ends_with(name))
                .unwrap(),
        )
    }

    #[test]
    fn groups_set_a_profile_for_their_members_but_keep_exceptions() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        for name in ["alpha", "beta", "gamma"] {
            let status = std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(home.join("code").join(name))
                .status()
                .unwrap();
            assert!(status.success());
        }
        let config = home.join("config");
        let profiles = config.join("profiles.yml");
        let work = Profile {
            name: "work".into(),
            email: Some("work@example.com".into()),
            ..Profile::default()
        };
        let personal = Profile {
            name: "personal".into(),
            email: Some("personal@example.com".into()),
            ..Profile::default()
        };
        identity::save_profiles(&profiles, &[work, personal]).unwrap();
        let mut view = ProfilesView::create(Some(home.clone()), false, Some(profiles), None, 2);
        settle(&mut view);
        assert_eq!(view.repos.len(), 3);
        let applied = |view: &ProfilesView, name: &str| {
            let (path, _) = view
                .repos
                .iter()
                .find(|(path, _)| path.ends_with(name))
                .unwrap();
            identity::read(path).unwrap().profile
        };

        // Mark alpha and beta, and put them in a new group.
        let row = repo_row(&view, "alpha");
        select_row(&mut view, row);
        press(&mut view, KeyCode::Char(' '));
        assert_eq!(
            view.selected_row(),
            Some(repo_row(&view, "alpha")),
            "Space stays"
        );
        press(&mut view, KeyCode::Char('j'));
        press(&mut view, KeyCode::Char(' '));
        assert_eq!(view.marked.len(), 2);
        press(&mut view, KeyCode::Char('g'));
        press(&mut view, KeyCode::Enter);
        typing(&mut view, "clients");
        press(&mut view, KeyCode::Enter);
        assert!(view.popup.is_none());
        assert!(view.marked.is_empty());
        assert_eq!(view.groups.len(), 1);
        assert_eq!(view.groups[0].repos.len(), 2);
        assert_eq!(view.rows[0], Row::Group(0));
        assert!(view.rows.contains(&Row::Ungrouped));

        // The group's profile goes to both members, not to gamma.
        select_row(&mut view, Row::Group(0));
        press(&mut view, KeyCode::Enter);
        press(&mut view, KeyCode::Enter);
        settle(&mut view);
        press(&mut view, KeyCode::Esc);
        assert_eq!(applied(&view, "alpha").as_deref(), Some("work"));
        assert_eq!(applied(&view, "beta").as_deref(), Some("work"));
        assert_eq!(applied(&view, "gamma"), None);

        // Beta gets its own profile: an exception the group keeps.
        let row = repo_row(&view, "beta");
        select_row(&mut view, row);
        press(&mut view, KeyCode::Enter);
        press(&mut view, KeyCode::Char('j'));
        press(&mut view, KeyCode::Enter);
        assert_eq!(applied(&view, "beta").as_deref(), Some("personal"));
        assert_eq!(view.groups[0].exceptions.len(), 1);

        // Clearing the group's profile leaves the exception alone.
        select_row(&mut view, Row::Group(0));
        press(&mut view, KeyCode::Enter);
        press(&mut view, KeyCode::Char('G'));
        press(&mut view, KeyCode::Enter);
        settle(&mut view);
        press(&mut view, KeyCode::Esc);
        assert_eq!(applied(&view, "alpha"), None);
        assert_eq!(applied(&view, "beta").as_deref(), Some("personal"));

        // Everything is in groups.yml for the next start.
        let saved = groups::load(&config.join("groups.yml"), Some(&home)).unwrap();
        assert_eq!(saved, view.groups);
        assert_eq!(saved[0].profile, None);

        // Folding hides the members until the group is unfolded again.
        let rows = view.rows.len();
        let row = repo_row(&view, "alpha");
        select_row(&mut view, row);
        press(&mut view, KeyCode::Char('z'));
        assert_eq!(view.rows.len(), rows - 2);
        assert_eq!(view.selected_row(), Some(Row::Group(0)));
        assert!(groups::load(&config.join("groups.yml"), Some(&home)).unwrap()[0].collapsed);
        press(&mut view, KeyCode::Char('='));
        assert_eq!(view.rows.len(), rows);

        // "No group" folds the same way, from its header or a member.
        let row = repo_row(&view, "gamma");
        select_row(&mut view, row);
        press(&mut view, KeyCode::Char('z'));
        assert_eq!(view.rows.len(), rows - 1);
        assert_eq!(view.selected_row(), Some(Row::Ungrouped));
        press(&mut view, KeyCode::Char('z'));
        assert_eq!(view.rows.len(), rows);

        // Ctrl+J/Ctrl+K move a group, and groups.yml keeps the order.
        view.groups.push(Group {
            name: "archive".into(),
            ..Group::default()
        });
        view.save_groups();
        view.filter(None);
        select_row(&mut view, Row::Group(1));
        view.handle(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
        assert_eq!(view.groups[0].name, "archive");
        assert_eq!(view.rows[0], Row::Group(0));
        assert_eq!(view.selected_row(), Some(Row::Group(0)));
        view.handle(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
        assert_eq!(
            view.groups[0].name, "archive",
            "the first group stays first"
        );
        let saved = groups::load(&config.join("groups.yml"), Some(&home)).unwrap();
        assert_eq!(saved[0].name, "archive");
        view.handle(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
        assert_eq!(view.groups[0].name, "clients");

        // `o` opens the group (from a member too) as a workspace.
        let row = repo_row(&view, "alpha");
        select_row(&mut view, row);
        match view.handle(KeyEvent::from(KeyCode::Char('o'))) {
            Outcome::OpenGroup(name, repos) => {
                assert_eq!(name, "clients");
                assert_eq!(repos.len(), 2);
            }
            _ => panic!("o did not open the group"),
        }

        // Taking beta out of the group drops its exception too.
        let row = repo_row(&view, "beta");
        select_row(&mut view, row);
        press(&mut view, KeyCode::Char('x'));
        assert_eq!(view.groups[0].repos.len(), 1);
        assert!(view.groups[0].exceptions.is_empty());
    }

    #[test]
    fn hides_repositories_inside_other_repositories_unless_asked_or_grouped() {
        let mut view = ProfilesView::create(None, false, None, None, 1);
        view.scanning = None;
        view.repos = sorted_by_name(
            [
                "/code/shop",
                "/code/shop/custom/plugins/Payment",
                "/code/tool",
            ]
            .into_iter()
            .map(|path| (PathBuf::from(path), Identity::default()))
            .collect(),
        );
        view.nested = nested(&view.repos);
        view.filter(None);
        let listed = |view: &ProfilesView| view.listed().len();
        assert_eq!(listed(&view), 2);
        assert_eq!(view.hidden_nested(), 1);
        press(&mut view, KeyCode::Char('l'));
        press(&mut view, KeyCode::Char('N'));
        assert_eq!(listed(&view), 3);
        press(&mut view, KeyCode::Char('N'));
        assert_eq!(listed(&view), 2);

        // A nested repository in a group shows anyway.
        view.groups.push(Group {
            name: "shop".into(),
            repos: vec!["/code/shop/custom/plugins/Payment".into()],
            ..Group::default()
        });
        view.filter(None);
        assert_eq!(listed(&view), 3);
        assert_eq!(view.hidden_nested(), 0);
    }

    #[test]
    fn lists_repositories_by_folder_name() {
        let repos = sorted_by_name(vec![
            (PathBuf::from("/home/b/zeta"), Identity::default()),
            (PathBuf::from("/home/a/Alpha"), Identity::default()),
            (PathBuf::from("/home/c/alpha"), Identity::default()),
        ]);
        let names: Vec<_> = repos
            .iter()
            .map(|(path, _)| path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["/home/a/Alpha", "/home/c/alpha", "/home/b/zeta"]);

        let dir = tempfile::tempdir().unwrap();
        let mut view = view(dir.path().join("profiles.yml"));
        let home = view.home.clone().unwrap();
        let path = home.join("work/project");
        assert_eq!(view.label(&path), "project");
        press(&mut view, KeyCode::Char('f'));
        assert_eq!(view.label(&path), "~/work/project");
    }

    #[test]
    fn long_paths_keep_their_end() {
        assert_eq!(tail("~/a/b/project", 9), "…/project");
        assert_eq!(tail("~/short", 9), "~/short  ");
    }

    #[test]
    fn column_widths_fit_the_space() {
        for width in [40, 80, 120, 200] {
            let widths = column_widths(width, 30);
            assert!(widths.iter().all(|&width| width > 0));
            if width >= 80 {
                assert!(widths.iter().sum::<u16>() + 4 <= width);
            }
        }
    }
}
