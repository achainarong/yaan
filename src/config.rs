use crate::custom::Imported;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_yaml_ng::Value;
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
};

const EXAMPLE: &str = "\
# Workspace columns
repo_width = 22
status_width = 14
branch_width = 12
date_width = 16
commit_width = 48

# Discovery and preview
max_depth = 3
parallel_jobs = 16
dirty_only = false
recursive = false
preview_percent = 50

# Commands; quote arguments containing spaces.
view_tool = yaan
# edit_tool = vim
session_tool = tea

# Badges (optional)
# icon_clean = ✓
# icon_dirty = ●
icon_ahead = ↑
icon_behind = ↓

# Repository display and tool configuration
# pager = less -FR
log_order = topo-order
log_graph = true
log_all = false
refresh_interval = 0
fetch_interval = 0
# bind.repo.ctrl-p = m
# bind.workspace.ctrl-f = ctrl-u
# command.Show git status = git status --short --branch
";

#[derive(Clone, PartialEq)]
pub struct CustomCommand {
    pub name: String,
    pub argv: Vec<String>,
    pub imported: Option<Imported>,
    pub grouped: bool,
}

#[derive(Clone, PartialEq)]
pub struct Config {
    pub widths: [u16; 5],
    pub max_depth: usize,
    pub jobs: usize,
    pub dirty: bool,
    pub recursive: bool,
    pub preview: u16,
    pub view: Vec<String>,
    pub editor: Vec<String>,
    pub session: Vec<String>,
    pub clean_icon: String,
    pub dirty_icon: String,
    pub ahead_icon: String,
    pub behind_icon: String,
    pub shortcut_icons: [String; 8],
    pub pager: Option<String>,
    pub log_order: String,
    pub log_graph: bool,
    pub log_all: bool,
    pub main_branches: Vec<String>,
    pub branch_prefix: String,
    commit_prefix: Vec<(String, String)>,
    commit_prefixes: BTreeMap<String, Vec<(String, String)>>,
    pub wrap_commit_message: bool,
    pub commit_wrap_width: usize,
    pub services: BTreeMap<String, String>,
    pub open_link: Option<String>,
    pub copy_to_clipboard: Option<String>,
    pub read_from_clipboard: Option<String>,
    pub auto_forward_branches: AutoForwardBranches,
    pub disable_force_pushing: bool,
    pub refresh_interval: u64,
    pub fetch_interval: u64,
    pub show_command_log: bool,
    pub show_file_tree: bool,
    pub mouse_events: bool,
    pub diff_options: crate::git::DiffOptions,
    pub auto_stage_conflicts: bool,
    pub custom_commands: Vec<CustomCommand>,
    /// `gui.theme` and `gui.border`.
    pub theme: crate::theme::Theme,
    /// `gui.filterMode`: substring or fuzzy list filtering.
    pub filter_mode: crate::theme::FilterMode,
    /// `gui.sidePanelWidth` as a percentage of the screen width.
    pub side_panel_width: Option<u16>,
    /// `gui.expandFocusedSidePanel`: the focused window grows.
    pub expand_focused_side_panel: bool,
    /// `gui.screenMode`: normal, half, or full.
    pub screen_mode: Option<String>,
    /// `gui.scrollHeight`: rows `J`/`K` and the mouse wheel scroll.
    pub scroll_height: usize,
    /// `gui.statusPanelView`: the status window's main view shows the
    /// repository dashboard (`false`) or the all-branches log (`true`).
    pub status_all_branches_log: bool,
    /// `git.allBranchesLogCmds`, cycled with `a` in the status window.
    pub all_branches_log_cmds: Vec<String>,
    /// `gui.skipDiscardChangeWarning`.
    pub skip_discard_warning: bool,
    /// `gui.skipStashWarning`.
    pub skip_stash_warning: bool,
    /// `gui.skipNoStagedFilesWarning`.
    pub skip_no_staged_warning: bool,
    /// `confirmOnQuit`.
    pub confirm_on_quit: bool,
    /// `quitOnTopLevelReturn`; unset keeps yaan's Esc-to-leave.
    pub quit_on_top_level_return: Option<bool>,
    /// `git.merging.args`, added to merges started from yaan.
    pub merging_args: Vec<String>,
    /// `git.pagers`: every configured pager, cycled with `|`.
    pub pagers: Vec<String>,
    /// `git.skipHookPrefix`: commits whose subject starts with it skip hooks.
    pub skip_hook_prefix: String,
    /// `gui.showBottomLine`: the key hints at the bottom.
    pub show_bottom_line: bool,
    bindings: Vec<(bool, KeyEvent, Option<KeyEvent>)>,
    yaml: Option<Value>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum AutoForwardBranches {
    None,
    #[default]
    OnlyMain,
    All,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            widths: [22, 14, 12, 16, 48],
            max_depth: 3,
            jobs: 16,
            dirty: false,
            recursive: false,
            preview: 50,
            view: vec!["yaan".into()],
            editor: Vec::new(),
            session: vec!["tea".into()],
            clean_icon: String::new(),
            dirty_icon: String::new(),
            ahead_icon: "↑".into(),
            behind_icon: "↓".into(),
            shortcut_icons: Default::default(),
            pager: None,
            log_order: "topo-order".into(),
            log_graph: true,
            log_all: false,
            main_branches: vec!["master".into(), "main".into()],
            branch_prefix: String::new(),
            commit_prefix: Vec::new(),
            commit_prefixes: BTreeMap::new(),
            wrap_commit_message: true,
            commit_wrap_width: 72,
            services: BTreeMap::new(),
            open_link: None,
            copy_to_clipboard: None,
            read_from_clipboard: None,
            auto_forward_branches: AutoForwardBranches::default(),
            disable_force_pushing: false,
            refresh_interval: 0,
            fetch_interval: 0,
            show_command_log: true,
            show_file_tree: true,
            mouse_events: true,
            diff_options: Default::default(),
            auto_stage_conflicts: true,
            custom_commands: Vec::new(),
            theme: crate::theme::Theme::default(),
            filter_mode: crate::theme::FilterMode::default(),
            side_panel_width: None,
            expand_focused_side_panel: true,
            screen_mode: None,
            scroll_height: 3,
            status_all_branches_log: false,
            all_branches_log_cmds: vec![
                "git log --graph --all --color=always --abbrev-commit --decorate --date=relative --pretty=medium".into(),
            ],
            skip_discard_warning: false,
            skip_stash_warning: false,
            skip_no_staged_warning: false,
            confirm_on_quit: false,
            quit_on_top_level_return: None,
            merging_args: Vec::new(),
            pagers: Vec::new(),
            skip_hook_prefix: "WIP".into(),
            show_bottom_line: true,
            bindings: Vec::new(),
            yaml: None,
        }
    }
}

impl Config {
    pub fn commit_subject_prefix(&self, root: &Path) -> io::Result<String> {
        if self.commit_prefix.is_empty() && self.commit_prefixes.is_empty() {
            return Ok(String::new());
        }
        let Ok(branch) = crate::git::text(root, ["symbolic-ref", "--short", "HEAD"]) else {
            return Ok(String::new());
        };
        let repo = if self.commit_prefixes.is_empty() {
            None
        } else {
            let (worktree, _) = crate::git::config_paths(root)?;
            worktree
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| self.commit_prefixes.get(name))
        };
        for (pattern, replacement) in repo.into_iter().flatten().chain(&self.commit_prefix) {
            let pattern = regex::Regex::new(pattern).map_err(|error| {
                io::Error::other(format!("Invalid commit prefix pattern: {error}"))
            })?;
            if pattern.is_match(&branch) {
                return Ok(pattern.replace_all(&branch, replacement).into_owned());
            }
        }
        Ok(String::new())
    }

    pub fn open_link(&self, root: &Path, url: &str) -> Command {
        if let Some(template) = &self.open_link {
            return crate::custom::shell(
                root,
                &template.replace("{{link}}", &shell_words::quote(url)),
            );
        }
        let mut command = Command::new(if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        });
        command.current_dir(root).arg(url);
        command
    }
}

fn home() -> io::Result<PathBuf> {
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("HOME is unset"))
}

fn config_root() -> io::Result<PathBuf> {
    if let Some(directory) = env::var_os("XDG_CONFIG_HOME").filter(|path| !path.is_empty()) {
        return Ok(directory.into());
    }
    Ok(home()?.join(".config"))
}

pub enum Source {
    Default,
    File(PathBuf),
    Directory(PathBuf),
    Layers(Vec<PathBuf>),
}

impl Source {
    pub fn load(&self) -> io::Result<Config> {
        match self {
            Self::Default => Config::load(None),
            Self::File(path) => Config::load(Some(path)),
            Self::Layers(paths) => Config::load_layers(paths),
            Self::Directory(dir) => {
                for path in [dir.join("config"), dir.join("config.yml")] {
                    match Config::read(&path) {
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        result => return result,
                    }
                }
                Ok(Config::default())
            }
        }
    }

    pub fn from_environment() -> Self {
        if let Ok(value) = env::var("LG_CONFIG_FILE")
            && !value.is_empty()
        {
            return Self::Layers(value.split(',').map(PathBuf::from).collect());
        }
        if let Some(dir) = env::var_os("CONFIG_DIR").filter(|dir| !dir.is_empty()) {
            return Self::Directory(dir.into());
        }
        Self::Default
    }
}

fn lazygit_candidates() -> io::Result<Vec<PathBuf>> {
    let local = match env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        Some(dir) => dir.into(),
        None if cfg!(target_os = "macos") => home()?.join("Library/Application Support"),
        None => config_root()?,
    };
    let mut roots = vec![local];
    if let Some(dirs) = env::var_os("XDG_CONFIG_DIRS").filter(|value| !value.is_empty()) {
        roots.extend(env::split_paths(&dirs).filter(|path| path.is_absolute()));
    } else if !cfg!(target_os = "macos") {
        roots.push(PathBuf::from("/etc/xdg"));
    }
    Ok(["jesseduffield/lazygit/config.yml", "lazygit/config.yml"]
        .into_iter()
        .flat_map(|file| roots.iter().map(move |dir| dir.join(file)))
        .collect())
}

impl Config {
    pub fn directory() -> io::Result<PathBuf> {
        Ok(config_root()?.join("yaan"))
    }

    pub fn path() -> io::Result<PathBuf> {
        Ok(Self::directory()?.join("config"))
    }

    pub fn template() -> &'static str {
        EXAMPLE
    }

    pub fn load(explicit: Option<&Path>) -> io::Result<Self> {
        if let Some(path) = explicit {
            return Self::read(path);
        }
        let directory = config_root()?;
        let mut candidates = vec![
            directory.join("yaan/config"),
            directory.join("repowatch/config"),
        ];
        if let Ok(home) = home() {
            candidates.push(home.join(".repowatchrc"));
        }
        for path in candidates {
            match fs::read_to_string(&path) {
                Ok(text) => {
                    return Self::parse(
                        &text,
                        path.parent()
                            .and_then(Path::file_name)
                            .is_some_and(|name| name == "yaan"),
                    )
                    .map_err(|error| io::Error::other(format!("{}: {error}", path.display())));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(io::Error::other(format!("{}: {error}", path.display()))),
            }
        }
        for path in lazygit_candidates()? {
            match Self::read(&path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                result => return result,
            }
        }
        Ok(Self::default())
    }

    fn read(path: &Path) -> io::Result<Self> {
        let contents = fs::read_to_string(path).map_err(|error| {
            io::Error::new(error.kind(), format!("{}: {error}", path.display()))
        })?;
        let config = match path.extension().and_then(|extension| extension.to_str()) {
            Some("yaml" | "yml") => Self::lazygit(&contents),
            _ => Self::parse(&contents, true),
        };
        config.map_err(|error| io::Error::other(format!("{}: {error}", path.display())))
    }

    pub fn load_layers(paths: &[PathBuf]) -> io::Result<Self> {
        if let [path] = paths
            && !matches!(
                path.extension().and_then(|extension| extension.to_str()),
                Some("yaml" | "yml")
            )
        {
            let contents = fs::read_to_string(path)?;
            // --use-config-file already accepted native files. A YAML mapping
            // also works here when its filename has no extension.
            if serde_yaml_ng::from_str::<Value>(&contents).is_ok_and(|value| value.is_mapping()) {
                return Self::lazygit(&contents);
            }
            return Self::read(path);
        }
        let mut merged = Value::Mapping(Default::default());
        for path in paths {
            let text = fs::read_to_string(path)
                .map_err(|error| io::Error::other(format!("{}: {error}", path.display())))?;
            let layer = parse_yaml(&text)
                .map_err(|error| io::Error::other(format!("{}: {error}", path.display())))?;
            merge_config_layer(&mut merged, layer);
        }
        Ok(Self::from_lazygit(merged))
    }

    pub fn for_repository(&self, root: &Path) -> io::Result<Option<Self>> {
        let (worktree, git_dir) = crate::git::config_paths(root)?;
        let parents: Vec<_> = worktree.ancestors().skip(1).collect();
        let paths = parents
            .into_iter()
            .rev()
            .map(|parent| parent.join(".lazygit.yml"))
            .chain(std::iter::once(git_dir.join("lazygit.yml")));
        let mut yaml = self
            .yaml
            .clone()
            .unwrap_or_else(|| Value::Mapping(Default::default()));
        let mut loaded = false;
        for path in paths {
            let text = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(io::Error::other(format!("{}: {error}", path.display()))),
            };
            let layer = parse_yaml(&text)
                .map_err(|error| io::Error::other(format!("{}: {error}", path.display())))?;
            merge_config_layer(&mut yaml, layer);
            loaded = true;
        }
        if !loaded {
            return Ok(None);
        }
        if self.yaml.is_some() {
            Ok(Some(Self::from_lazygit(yaml)))
        } else {
            let mut config = self.clone();
            config.apply_lazygit(&yaml);
            Ok(Some(config))
        }
    }

    pub fn init(explicit: Option<&Path>) -> io::Result<PathBuf> {
        let path = match explicit {
            Some(path) => path.to_owned(),
            None => Self::path()?,
        };
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| io::Error::other(format!("{}: {error}", path.display())))?;
        file.write_all(EXAMPLE.as_bytes())?;
        Ok(path)
    }

    fn parse(text: &str, native: bool) -> io::Result<Self> {
        let mut config = Self::default();
        for (index, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let invalid = || {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid setting at line {}", index + 1),
                )
            };
            let (key, value) = line.split_once('=').ok_or_else(invalid)?;
            let key = key.trim();
            let value = value.trim();
            let scalar = value.split('#').next().unwrap_or_default().trim();
            let width = match key {
                "repo_width" => Some(0),
                "status_width" => Some(1),
                "branch_width" => Some(2),
                "date_width" => Some(3),
                "commit_width" => Some(4),
                _ => None,
            };
            if let Some(column) = width {
                config.widths[column] = scalar.parse::<u16>().map_err(|_| invalid())?.clamp(1, 200);
                continue;
            }
            match key {
                "max_depth" => config.max_depth = scalar.parse().map_err(|_| invalid())?,
                "parallel_jobs" => {
                    config.jobs = scalar.parse::<usize>().map_err(|_| invalid())?.clamp(1, 64)
                }
                "dirty_only" => config.dirty = scalar.parse().map_err(|_| invalid())?,
                "recursive" => config.recursive = scalar.parse().map_err(|_| invalid())?,
                "preview_percent" => {
                    config.preview = scalar.parse::<u16>().map_err(|_| invalid())?.min(90)
                }
                "view_tool" | "edit_tool" | "session_tool" => {
                    let words = shell_words::split(value).map_err(|_| invalid())?;
                    match key {
                        "view_tool" if !native && words == ["lazygit"] => {}
                        "view_tool" => config.view = words,
                        "edit_tool" => config.editor = words,
                        _ => config.session = words,
                    }
                }
                "icon_clean" => config.clean_icon = crate::git::label(scalar),
                "icon_dirty" => config.dirty_icon = crate::git::label(scalar),
                "icon_ahead" => config.ahead_icon = crate::git::label(scalar),
                "icon_behind" => config.behind_icon = crate::git::label(scalar),
                "icon_view" => config.shortcut_icons[0] = crate::git::label(scalar),
                "icon_session" => config.shortcut_icons[1] = crate::git::label(scalar),
                "icon_edit" => config.shortcut_icons[2] = crate::git::label(scalar),
                "icon_web" => config.shortcut_icons[3] = crate::git::label(scalar),
                "icon_shell" => config.shortcut_icons[4] = crate::git::label(scalar),
                "icon_sync" => config.shortcut_icons[5] = crate::git::label(scalar),
                "icon_upstream" => config.shortcut_icons[6] = crate::git::label(scalar),
                "icon_refresh" => config.shortcut_icons[7] = crate::git::label(scalar),
                "pager" => config.pager = (!value.is_empty()).then(|| value.to_owned()),
                "log_order" if valid_log_order(scalar) => config.log_order = scalar.to_owned(),
                "log_order" => return Err(invalid()),
                "log_graph" => config.log_graph = scalar.parse().map_err(|_| invalid())?,
                "log_all" => config.log_all = scalar.parse().map_err(|_| invalid())?,
                "show_file_tree" => {
                    config.show_file_tree = scalar.parse().map_err(|_| invalid())?
                }
                "mouse_events" => config.mouse_events = scalar.parse().map_err(|_| invalid())?,
                "refresh_interval" => {
                    config.refresh_interval = scalar.parse().map_err(|_| invalid())?
                }
                "fetch_interval" => {
                    config.fetch_interval = scalar.parse().map_err(|_| invalid())?
                }
                key if key.starts_with("command.") => {
                    let name = key["command.".len()..].trim();
                    let argv = shell_words::split(value).map_err(|_| invalid())?;
                    if name.is_empty() || argv.is_empty() {
                        return Err(invalid());
                    }
                    config.custom_commands.push(CustomCommand {
                        name: crate::git::label(name),
                        argv,
                        imported: None,
                        grouped: false,
                    });
                }
                key if key.starts_with("bind.") => {
                    let (scope, key) = key["bind.".len()..].split_once('.').ok_or_else(invalid)?;
                    let workspace = match scope {
                        "workspace" => true,
                        "repo" => false,
                        _ => return Err(invalid()),
                    };
                    let key = parse_key(key).ok_or_else(invalid)?;
                    let mapped = if scalar == "disabled" {
                        None
                    } else {
                        Some(parse_key(scalar).ok_or_else(invalid)?)
                    };
                    config.bindings.push((workspace, key, mapped));
                }
                _ => {}
            }
        }
        Ok(config)
    }

    fn lazygit(text: &str) -> io::Result<Self> {
        Ok(Self::from_lazygit(parse_yaml(text)?))
    }

    fn from_lazygit(source: Value) -> Self {
        let mut config = Self {
            diff_options: crate::git::DiffOptions {
                context: Some(3),
                ..Default::default()
            },
            ..Self::default()
        };
        config.apply_lazygit(&source);
        config.yaml = Some(source);
        config
    }

    fn apply_lazygit(&mut self, source: &Value) {
        let gui = &source["gui"];
        let git = &source["git"];
        for (setting, field) in [
            (&gui["showCommandLog"], &mut self.show_command_log),
            (&gui["showFileTree"], &mut self.show_file_tree),
            (&gui["mouseEvents"], &mut self.mouse_events),
            (
                &git["commit"]["autoWrapCommitMessage"],
                &mut self.wrap_commit_message,
            ),
            (
                &git["autoStageResolvedConflicts"],
                &mut self.auto_stage_conflicts,
            ),
            (
                &git["ignoreWhitespaceInDiffView"],
                &mut self.diff_options.ignore_whitespace,
            ),
        ] {
            if let Some(value) = setting.as_bool() {
                *field = value;
            }
        }
        if let Some(context) = git["diffContextSize"].as_u64() {
            self.diff_options.context = Some(context.min(u64::from(u32::MAX)) as u32);
        }
        let log = &git["log"];
        if let Some(order) = log["order"].as_str().filter(|order| valid_log_order(order)) {
            self.log_order = order.to_owned();
        }
        if let Some(show) = log["showGraph"]
            .as_bool()
            .or_else(|| log["showGraph"].as_str().map(|value| value != "never"))
        {
            self.log_graph = show;
        }
        if let Some(all) = log["showWholeGraph"].as_bool() {
            self.log_all = all;
        }
        if let Some(branches) = git["mainBranches"].as_sequence() {
            self.main_branches = branches
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
        }
        if let Some(prefix) = git["branchPrefix"].as_str() {
            self.branch_prefix = prefix.to_owned();
        }
        if let Some(width) = git["commit"]["autoWrapWidth"].as_u64() {
            self.commit_wrap_width = usize::try_from(width).unwrap_or(usize::MAX);
        }
        if let Some(prefixes) = git.get("commitPrefix") {
            self.commit_prefix = commit_prefix_rules(prefixes);
        }
        if let Some(repos) = git["commitPrefixes"].as_mapping() {
            self.commit_prefixes = repos
                .iter()
                .filter_map(|(name, rules)| {
                    Some((name.as_str()?.to_owned(), commit_prefix_rules(rules)))
                })
                .collect();
        }
        if let Some(services) = source["services"].as_mapping() {
            self.services
                .extend(services.iter().filter_map(|(host, service)| {
                    Some((
                        host.as_str()?.to_ascii_lowercase(),
                        service.as_str()?.to_owned(),
                    ))
                }));
        }
        if let Some(template) = source["os"]["openLink"].as_str() {
            self.open_link = (!template.is_empty()).then(|| template.to_owned());
        }
        for (setting, field) in [
            ("copyToClipboardCmd", &mut self.copy_to_clipboard),
            ("readFromClipboardCmd", &mut self.read_from_clipboard),
        ] {
            if let Some(command) = source["os"][setting].as_str() {
                *field = (!command.is_empty()).then(|| command.to_owned());
            }
        }
        self.auto_forward_branches = match git["autoForwardBranches"].as_str() {
            Some("none") => AutoForwardBranches::None,
            Some("onlyMainBranches") => AutoForwardBranches::OnlyMain,
            Some("allBranches") => AutoForwardBranches::All,
            _ => self.auto_forward_branches,
        };
        if let Some(disabled) = git["disableForcePushing"].as_bool() {
            self.disable_force_pushing = disabled;
        }
        if let Some(refresh) = source["refresher"]["refreshInterval"].as_u64() {
            self.refresh_interval = refresh;
        }
        match (
            git["autoFetch"].as_bool(),
            source["refresher"]["fetchInterval"].as_u64(),
        ) {
            (Some(false), _) => self.fetch_interval = 0,
            (_, Some(interval)) => self.fetch_interval = interval,
            (Some(true), None) if self.fetch_interval == 0 => self.fetch_interval = 60,
            _ => {}
        }
        let pagers: Vec<String> = git["pagers"]
            .as_sequence()
            .map(|pagers| {
                pagers
                    .iter()
                    .filter_map(|pager| pager["pager"].as_str())
                    .filter(|pager| !pager.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if let Some(pager) = pagers
            .first()
            .map(String::as_str)
            .or_else(|| git["paging"]["pager"].as_str())
        {
            self.pager = Some(pager.to_owned());
        }
        if !pagers.is_empty() {
            self.pagers = pagers;
        }
        self.theme.apply_lazygit(gui);
        if let Some(mode) = gui["filterMode"]
            .as_str()
            .and_then(crate::theme::FilterMode::from_lazygit)
        {
            self.filter_mode = mode;
        }
        if let Some(width) = gui["sidePanelWidth"].as_f64() {
            self.side_panel_width = Some((width.clamp(0.1, 0.9) * 100.0).round() as u16);
        }
        if let Some(mode) = gui["screenMode"]
            .as_str()
            .filter(|mode| matches!(*mode, "normal" | "half" | "full"))
        {
            self.screen_mode = Some(mode.to_owned());
        }
        if let Some(height) = gui["scrollHeight"].as_u64() {
            self.scroll_height = usize::try_from(height.clamp(1, 100)).unwrap_or(3);
        }
        if let Some(view) = gui["statusPanelView"].as_str() {
            self.status_all_branches_log = view == "allBranchesLog";
        }
        for (setting, field) in [
            (
                &gui["expandFocusedSidePanel"],
                &mut self.expand_focused_side_panel,
            ),
            (
                &gui["skipDiscardChangeWarning"],
                &mut self.skip_discard_warning,
            ),
            (&gui["skipStashWarning"], &mut self.skip_stash_warning),
            (
                &gui["skipNoStagedFilesWarning"],
                &mut self.skip_no_staged_warning,
            ),
            (&source["confirmOnQuit"], &mut self.confirm_on_quit),
            (&gui["showBottomLine"], &mut self.show_bottom_line),
        ] {
            if let Some(value) = setting.as_bool() {
                *field = value;
            }
        }
        if let Some(quit) = source["quitOnTopLevelReturn"].as_bool() {
            self.quit_on_top_level_return = Some(quit);
        }
        let log_cmds: Vec<String> = git["allBranchesLogCmds"]
            .as_sequence()
            .map(|commands| {
                commands
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if !log_cmds.is_empty() {
            self.all_branches_log_cmds = log_cmds;
        } else if let Some(command) = git["allBranchesLogCmd"].as_str() {
            self.all_branches_log_cmds = vec![command.to_owned()];
        }
        if let Some(args) = git["merging"]["args"].as_str() {
            self.merging_args = shell_words::split(args).unwrap_or_default();
        }
        if let Some(prefix) = git["skipHookPrefix"].as_str() {
            self.skip_hook_prefix = prefix.to_owned();
        }
        for (operation, native) in [
            ("quit", "q"),
            ("return", "esc"),
            ("prevItem", "up"),
            ("nextItem", "down"),
            ("prevItem-alt", "k"),
            ("nextItem-alt", "j"),
            ("startSearch", "/"),
            ("goInto", "enter"),
            ("optionMenu", "m"),
            ("scrollDownMain", "pgdown"),
            ("scrollUpMain", "pgup"),
            ("refresh", "ctrl-r"),
            ("extrasMenu", "@"),
            ("executeShellCommand", ":"),
            ("filteringMenu", "ctrl-s"),
            ("toggleWhitespaceInDiffView", "alt-w"),
            ("increaseContextInDiffView", "}"),
            ("decreaseContextInDiffView", "{"),
            ("prevPage", ","),
            ("nextPage", "."),
            ("gotoTop", "<"),
            ("gotoBottom", ">"),
            ("scrollUpMain-alt1", "K"),
            ("scrollDownMain-alt1", "J"),
            ("prevTab", "["),
            ("nextTab", "]"),
            ("prevBlock", "left"),
            ("nextBlock", "right"),
            ("prevBlock-alt", "h"),
            ("nextBlock-alt", "l"),
            ("cyclePagers", "|"),
        ] {
            if let Some(from) = source["keybinding"]["universal"][operation]
                .as_str()
                .and_then(parse_key)
            {
                self.bindings.push((false, from, parse_key(native)));
            }
        }
        if let Some(commands) = source["customCommands"].as_sequence() {
            for entry in commands {
                if let Some(items) = entry["commandMenu"].as_sequence() {
                    let members: Vec<_> = items
                        .iter()
                        .filter_map(|item| {
                            let command = Imported::read(item)?;
                            Some(self.add_imported(item, command, true))
                        })
                        .collect();
                    if !members.is_empty() {
                        self.add_imported(entry, Imported::menu(entry, members), false);
                    }
                } else if let Some(command) = Imported::read(entry) {
                    self.add_imported(entry, command, false);
                }
            }
        }
    }

    fn add_imported(&mut self, entry: &Value, imported: Imported, grouped: bool) -> usize {
        let index = self.custom_commands.len();
        self.custom_commands.push(CustomCommand {
            name: crate::git::label(
                entry["description"]
                    .as_str()
                    .unwrap_or("Imported LazyGit command"),
            ),
            argv: Vec::new(),
            imported: Some(imported),
            grouped,
        });
        index
    }

    pub fn custom_matches(
        &self,
        index: usize,
        view: Option<crate::git_ui::View>,
        item: Option<&crate::git_ui::Item>,
    ) -> bool {
        self.custom_commands[index]
            .imported
            .as_ref()
            .is_none_or(|command| {
                if command.members.is_empty() {
                    command.matches(view, item)
                } else {
                    command
                        .members
                        .iter()
                        .any(|&member| self.custom_matches(member, view, item))
                }
            })
    }

    pub fn binding(&self, workspace: bool, editing: bool, event: KeyEvent) -> Option<KeyEvent> {
        if editing && crate::typed_character(event).is_some() {
            return Some(event);
        }
        self.bindings
            .iter()
            .rev()
            .find(|(scope, key, _)| {
                *scope == workspace && event.code == key.code && event.modifiers == key.modifiers
            })
            .map_or(Some(event), |(_, _, binding)| *binding)
    }

    pub fn editor(&self, path: &Path) -> Command {
        let editor = (!self.editor.is_empty())
            .then(|| self.editor.clone())
            .or_else(|| {
                env::var("EDITOR")
                    .ok()
                    .and_then(|value| shell_words::split(&value).ok())
            })
            .filter(|editor| !editor.is_empty())
            .unwrap_or_else(|| {
                vec![
                    ["nvim", "vim", "nano", "vi"]
                        .into_iter()
                        .find(|name| available(name))
                        .unwrap_or("vi")
                        .to_owned(),
                ]
            });
        tool(&editor, path).unwrap_or_else(|| Command::new("vi"))
    }

    pub fn session(&self, path: &Path) -> Command {
        if self
            .session
            .first()
            .is_some_and(|program| program != "tmux" && available(program))
            && let Some(mut command) = tool(&self.session, path)
        {
            command.arg(path);
            return command;
        }
        let name: String = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .chars()
            .map(|ch| {
                if ch.is_alphanumeric() || ch == '-' {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        let mut command = Command::new("tmux");
        command
            .args(["new-session", "-A", "-s"])
            .arg(if name.is_empty() { "yaan" } else { &name })
            .arg("-c")
            .arg(path);
        if env::var_os("TMUX").is_some() {
            // tmux's command queue switches to the session when it already exists,
            // and creates it detached if needed.
            command = Command::new("tmux");
            command
                .args(["new-session", "-Ad", "-s"])
                .arg(if name.is_empty() { "yaan" } else { &name })
                .arg("-c")
                .arg(path)
                .args([";", "switch-client", "-t"])
                .arg(if name.is_empty() { "yaan" } else { &name });
        }
        command
    }
}

fn commit_prefix_rules(source: &Value) -> Vec<(String, String)> {
    let rules = source
        .as_sequence()
        .map_or_else(|| std::slice::from_ref(source), Vec::as_slice);
    rules
        .iter()
        .filter_map(|rule| {
            let pattern = rule["pattern"]
                .as_str()
                .filter(|pattern| !pattern.is_empty())?;
            let replace = rule["replace"].as_str().unwrap_or_default();
            Some((pattern.to_owned(), replace.to_owned()))
        })
        .collect()
}

fn parse_yaml(text: &str) -> io::Result<Value> {
    let yaml: Value = serde_yaml_ng::from_str(text).map_err(io::Error::other)?;
    if matches!(yaml, Value::Mapping(_) | Value::Null) {
        Ok(yaml)
    } else {
        Err(io::Error::other("expected a YAML mapping"))
    }
}

fn merge_config_layer(base: &mut Value, mut layer: Value) {
    if let Some(new) = layer
        .get_mut("customCommands")
        .and_then(Value::as_sequence_mut)
        && let Some(previous) = base["customCommands"].as_sequence()
    {
        new.splice(0..0, previous.iter().cloned());
    }
    merge_yaml(base, layer);
}

fn merge_yaml(base: &mut Value, layer: Value) {
    match (base, layer) {
        (_, Value::Null) => {}
        (Value::Mapping(base), Value::Mapping(layer)) => {
            for (key, value) in layer {
                merge_yaml(base.entry(key).or_insert(Value::Null), value);
            }
        }
        (base, layer) => *base = layer,
    }
}

pub fn parse_key(raw: &str) -> Option<KeyEvent> {
    let raw = raw
        .strip_prefix('<')
        .and_then(|value| value.strip_suffix('>'))
        .unwrap_or(raw);
    let mut rest = raw;
    let mut modifiers = KeyModifiers::NONE;
    loop {
        let next = ["ctrl-", "c-", "alt-", "a-", "shift-", "s-"]
            .into_iter()
            .find_map(|prefix| rest.strip_prefix(prefix).map(|key| (prefix, key)));
        let Some((prefix, remaining)) = next else {
            break;
        };
        modifiers |= match prefix.as_bytes()[0] {
            b'c' => KeyModifiers::CONTROL,
            b'a' => KeyModifiers::ALT,
            _ => KeyModifiers::SHIFT,
        };
        rest = remaining;
    }
    let code = match rest {
        "enter" => KeyCode::Enter,
        "esc" => KeyCode::Esc,
        "tab" => KeyCode::Tab,
        "backtab" => KeyCode::BackTab,
        "space" => KeyCode::Char(' '),
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "pgup" => KeyCode::PageUp,
        "pgdown" => KeyCode::PageDown,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "backspace" => KeyCode::Backspace,
        _ => {
            let mut chars = rest.chars();
            let ch = chars.next()?;
            if chars.next().is_some() || ch.is_control() {
                return None;
            }
            if ch.is_uppercase() {
                modifiers |= KeyModifiers::SHIFT;
            }
            KeyCode::Char(ch)
        }
    };
    Some(KeyEvent::new(code, modifiers))
}

fn valid_log_order(order: &str) -> bool {
    matches!(
        order,
        "default" | "topo-order" | "date-order" | "author-date-order"
    )
}

pub fn tool(words: &[String], path: &Path) -> Option<Command> {
    let (program, args) = words.split_first()?;
    let mut command = Command::new(program);
    command.args(args).current_dir(path);
    Some(command)
}

fn available(program: &str) -> bool {
    let path = Path::new(program);
    if path.components().count() > 1 {
        return path.is_file();
    }
    env::var_os("PATH")
        .is_some_and(|paths| env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_supported_lazygit_preferences_and_templated_commands() {
        let config = Config::lazygit(
            "git:\n  log:\n    order: date-order\n    showGraph: never\n    showWholeGraph: true\n\
             refresher:\n  refreshInterval: 12\n\
             keybinding:\n  universal:\n    refresh: <c-l>\n\
             customCommands:\n  - description: plain\n    command: echo hi\n  - command: 'echo {{.SelectedLocalBranch.Name}}'\n",
        ).unwrap();
        assert_eq!(config.log_order, "date-order");
        assert!(!config.log_graph);
        assert!(config.log_all);
        assert_eq!(config.refresh_interval, 12);
        assert_eq!(
            config.binding(false, false, parse_key("ctrl-l").unwrap()),
            parse_key("ctrl-r")
        );
        assert_eq!(config.custom_commands.len(), 2);
        assert_eq!(
            config.custom_commands[0].imported.as_ref().unwrap().script,
            "echo hi"
        );
    }

    #[test]
    fn reads_legacy_tools_without_replacing_the_native_viewer() {
        let example = "view_tool = lazygit\nedit_tool = vim -f # comment\nmax_depth = 5\n";
        let config = Config::parse(example, false).unwrap();
        assert_eq!(config.view, ["yaan"]);
        assert_eq!(config.editor, ["vim", "-f"]);
        assert_eq!(config.max_depth, 5);
        assert_eq!(Config::parse(example, true).unwrap().view, ["lazygit"]);
    }
}
