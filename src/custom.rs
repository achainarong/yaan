use std::{
    cell::RefCell,
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    process::Command,
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};

use crossterm::event::{KeyCode, KeyEvent};
use gtmpl::{Context, FuncError, Template, Value};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    widgets::{Block, List, Paragraph, Wrap},
};
use serde_yaml_ng::Value as Yaml;

use crate::{
    Navigation,
    config::{Config, parse_key},
    git,
    git_ui::{Item, View},
    typed_character,
};

#[derive(Clone, PartialEq)]
pub struct Imported {
    pub script: String,
    key: Option<KeyEvent>,
    contexts: Vec<String>,
    prompts: Vec<Yaml>,
    pub output: String,
    pub output_title: Option<String>,
    loading_text: Option<String>,
    check_for_conflicts: bool,
    pub members: Vec<usize>,
}

impl Imported {
    pub fn read(value: &Yaml) -> Option<Self> {
        Some(Self {
            script: value["command"].as_str()?.into(),
            key: value["key"].as_str().and_then(parse_key),
            contexts: value["context"]
                .as_str()
                .unwrap_or("global")
                .split(',')
                .map(|s| s.trim().to_owned())
                .collect(),
            prompts: value["prompts"].as_sequence().cloned().unwrap_or_default(),
            output: value["output"].as_str().unwrap_or("none").into(),
            output_title: value["outputTitle"].as_str().map(str::to_owned),
            loading_text: value["loadingText"].as_str().map(str::to_owned),
            check_for_conflicts: value["after"]["checkForConflicts"]
                .as_bool()
                .unwrap_or(false),
            members: Vec::new(),
        })
    }

    pub fn menu(value: &Yaml, members: Vec<usize>) -> Self {
        Self {
            script: String::new(),
            key: value["key"].as_str().and_then(parse_key),
            contexts: Vec::new(),
            prompts: Vec::new(),
            output: String::new(),
            output_title: None,
            loading_text: None,
            check_for_conflicts: false,
            members,
        }
    }

    pub fn matches(&self, view: Option<View>, item: Option<&Item>) -> bool {
        self.contexts.iter().any(|context| match context.as_str() {
            "global" => true,
            "files" | "status" => view.is_none(),
            "localBranches" => {
                view == Some(View::Branches)
                    && item.is_none_or(|item| item.id.starts_with("refs/heads/"))
            }
            "remoteBranches" => {
                view == Some(View::RemoteBranches)
                    || (view == Some(View::Branches)
                        && item.is_some_and(|item| item.id.starts_with("refs/remotes/")))
            }
            "commits" => view == Some(View::Commits),
            "subCommits" => view == Some(View::SubCommits),
            "reflogCommits" => view == Some(View::Reflog),
            "commitFiles" => view == Some(View::CommitFiles),
            "remotes" => view == Some(View::Remotes),
            "tags" => view == Some(View::Tags),
            "stash" => view == Some(View::Stash),
            "worktrees" => view == Some(View::Worktrees),
            "submodules" => view == Some(View::Submodules),
            _ => false,
        })
    }

    pub fn bound(&self, key: KeyEvent) -> bool {
        self.key
            .is_some_and(|binding| binding.code == key.code && binding.modifiers == key.modifiers)
    }
}

thread_local! {
    static TEMPLATE_ROOT: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

fn render(root: &Path, source: &str, values: &HashMap<String, Value>) -> io::Result<String> {
    if !source.contains("{{") {
        return Ok(source.to_owned());
    }
    let mut template = Template::default();
    template.add_func("quote", |args| match args {
        [Value::String(value)] => Ok(shell_words::quote(value).into_owned().into()),
        _ => Err(FuncError::Generic("quote expects one string".into())),
    });
    template.add_func("runCommand", |args| {
        let [Value::String(command)] = args else {
            return Err(FuncError::Generic(
                "runCommand expects one command string".into(),
            ));
        };
        let output = TEMPLATE_ROOT
            .with_borrow(|root| {
                let root = root
                    .as_deref()
                    .ok_or_else(|| io::Error::other("No repository context"))?;
                git::checked(shell(root, command).output()?)
            })
            .map_err(|error| FuncError::Generic(error.to_string()))?;
        let output = String::from_utf8_lossy(&output);
        let line = output.strip_suffix('\n').unwrap_or(&output);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.contains(['\n', '\r']) {
            return Err(FuncError::Generic(
                "runCommand expects at most one line of output".into(),
            ));
        }
        Ok(line.into())
    });
    for color in [
        "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white", "bold",
    ] {
        template.add_func(color, |args| match args {
            [value] => Ok(value.clone()),
            _ => Err(FuncError::Generic("format expects one value".into())),
        });
    }
    template.parse(source).map_err(io::Error::other)?;
    let previous = TEMPLATE_ROOT.replace(Some(root.to_owned()));
    let result = template
        .render(&Context::from(values.clone()))
        .map_err(io::Error::other);
    TEMPLATE_ROOT.replace(previous);
    result
}

pub(crate) type Values = HashMap<String, Value>;

pub(crate) fn checked_out_context(root: &Path) -> Values {
    let mut values = Values::new();
    if let Ok(branch) = crate::rebase::branch(root) {
        values.insert(
            "CheckedOutBranch".into(),
            branch_data(root, &branch, &format!("refs/heads/{branch}"), true).into(),
        );
    } else if let Ok(hash) = crate::rebase::commit_id(root, "HEAD") {
        let short =
            git::text(root, ["rev-parse", "--short", "HEAD"]).unwrap_or_else(|_| hash.clone());
        let mut branch = branch_data(root, &hash, "HEAD", true);
        branch.insert("DetachedHead".into(), true.into());
        branch.insert(
            "DisplayName".into(),
            format!("(HEAD detached at {short})").into(),
        );
        branch.insert("CommitHash".into(), hash.into());
        branch.insert("Recency".into(), "  *".into());
        values.insert("CheckedOutBranch".into(), branch.into());
    }
    values
}

pub(crate) fn selected_context(
    root: &Path,
    view: Option<View>,
    item: &Item,
    change: Option<&git::Change>,
    status: Option<i64>,
) -> Values {
    let mut values = Values::new();
    let mut data = Values::from([
        ("Name".into(), item.name.clone().into()),
        ("Path".into(), item.name.clone().into()),
        ("Hash".into(), item.id.clone().into()),
        ("RefName".into(), item.id.clone().into()),
    ]);
    let names: &[&str] = match view {
        None => {
            if let Some(change) = change {
                data.insert("HasStagedChanges".into(), change.has_staged().into());
                data.insert("HasUnstagedChanges".into(), (change.working != '.').into());
                let tracked = !matches!(
                    (change.index, change.working),
                    ('?', '?') | ('A', '.' | 'M')
                );
                data.insert("Tracked".into(), tracked.into());
                data.insert("HasMergeConflicts".into(), change.conflicted().into());
                data.insert("Added".into(), (change.working == 'A' || !tracked).into());
                data.insert(
                    "HasInlineMergeConflicts".into(),
                    matches!((change.index, change.working), ('U', 'U') | ('A', 'A')).into(),
                );
                let path = root.join(&change.path);
                let is_worktree = path.join(".git").is_file()
                    && worktree_data(root, &path.to_string_lossy()).is_some();
                data.insert("IsWorktree".into(), is_worktree.into());
                data.insert(
                    "Deleted".into(),
                    (change.index == 'D' || change.working == 'D').into(),
                );
                data.insert(
                    "ShortStatus".into(),
                    format!("{}{}", change.index, change.working)
                        .replace('.', " ")
                        .into(),
                );
                data.insert(
                    "PreviousName".into(),
                    change
                        .previous_path()
                        .map(|path| path.to_string_lossy().into_owned())
                        .unwrap_or_default()
                        .into(),
                );
                data.insert("DisplayString".into(), change.name().into());
            }
            values.insert("SelectedPath".into(), item.name.clone().into());
            &["SelectedFile"]
        }
        Some(View::Branches) if item.id.starts_with("refs/heads/") => {
            data.extend(branch_data(root, &item.name, &item.id, item.head));
            &["SelectedLocalBranch"]
        }
        Some(View::Branches | View::RemoteBranches) => {
            if let Some((remote, branch)) = item.name.split_once('/') {
                data.insert("Name".into(), branch.into());
                data.insert("RemoteName".into(), remote.into());
            }
            &["SelectedRemoteBranch"]
        }
        Some(View::Commits | View::SubCommits | View::Reflog) => {
            data.insert("Status".into(), status.unwrap_or(7).into());
            if let Ok(details) = git::text(
                root,
                [
                    "show",
                    "-s",
                    "--no-show-signature",
                    "--no-notes",
                    "--format=%s%x00%an%x00%ae%x00%at%x00%P%x00%D",
                    "--decorate=short",
                    &item.id,
                    "--",
                ],
            ) {
                let fields: Vec<_> = details.split('\0').collect();
                if let [subject, author, email, timestamp, parents, decorations] = fields.as_slice()
                {
                    data.insert("Name".into(), (*subject).into());
                    data.insert("AuthorName".into(), (*author).into());
                    data.insert("AuthorEmail".into(), (*email).into());
                    data.insert(
                        "UnixTimestamp".into(),
                        timestamp.parse::<i64>().unwrap_or_default().into(),
                    );
                    data.insert(
                        "Parents".into(),
                        Value::Array(parents.split_whitespace().map(Value::from).collect()),
                    );
                    data.insert("ExtraInfo".into(), (*decorations).into());
                    data.insert(
                        "Tags".into(),
                        Value::Array(
                            decorations
                                .split(", ")
                                .filter_map(|decoration| decoration.strip_prefix("tag: "))
                                .map(Value::from)
                                .collect(),
                        ),
                    );
                }
            }
            data.insert("Action".into(), 0.into());
            data.insert("Divergence".into(), 0.into());
            data.insert("Sha".into(), item.id.clone().into());
            match view {
                Some(View::Reflog) => &["SelectedCommit", "SelectedReflogCommit"],
                Some(View::SubCommits) => &["SelectedCommit", "SelectedSubCommit"],
                _ => &["SelectedCommit", "SelectedLocalCommit"],
            }
        }
        Some(View::CommitFiles) => {
            values.insert("SelectedPath".into(), item.name.clone().into());
            values.insert("SelectedCommitFilePath".into(), item.name.clone().into());
            data.insert("ChangeStatus".into(), item.change_status().into());
            &["SelectedCommitFile"]
        }
        Some(View::Remotes) => {
            if let Ok(urls) = git::text(root, ["remote", "get-url", "--all", "--", &item.name]) {
                data.insert(
                    "Urls".into(),
                    Value::Array(urls.lines().map(Value::from).collect()),
                );
            }
            if let Ok(refs) = git::text(
                root,
                [
                    "for-each-ref",
                    "--format=%(refname)%09%(symref)",
                    &format!("refs/remotes/{}", item.name),
                ],
            ) {
                let prefix = format!("refs/remotes/{}/", item.name);
                let branches = refs
                    .lines()
                    .filter_map(|line| {
                        let (reference, symref) = line.split_once('\t')?;
                        let name = reference.strip_prefix(&prefix)?;
                        symref.is_empty().then(|| {
                            Values::from([
                                ("Name".into(), name.into()),
                                ("RemoteName".into(), item.name.clone().into()),
                            ])
                            .into()
                        })
                    })
                    .collect();
                data.insert("Branches".into(), Value::Array(branches));
            }
            &["SelectedRemote"]
        }
        Some(View::Stash) => {
            if let Some(index) = item
                .id
                .strip_prefix("stash@{")
                .and_then(|id| id.strip_suffix('}'))
                .and_then(|id| id.parse::<i64>().ok())
            {
                data.insert("Index".into(), index.into());
            }
            if let Ok(subject) = git::text(
                root,
                [
                    "show",
                    "-s",
                    "--no-show-signature",
                    "--format=%ct%x00%s",
                    &item.id,
                    "--",
                ],
            ) && let Some((timestamp, subject)) = subject.split_once('\0')
            {
                data.insert("Recency".into(), recency(timestamp).into());
                data.insert("Name".into(), subject.into());
            }
            &["SelectedStashEntry"]
        }
        Some(View::Tags) => {
            if let Ok(message) = git::text(
                root,
                ["for-each-ref", "--format=%(contents:subject)", &item.id],
            ) {
                data.insert("Message".into(), message.into());
            }
            &["SelectedTag"]
        }
        Some(View::Worktrees) => {
            if let Some(worktree) = worktree_data(root, &item.id) {
                data.extend(worktree);
            }
            &["SelectedWorktree"]
        }
        Some(View::Submodules) => {
            data.insert("Path".into(), item.id.clone().into());
            if let Ok(url) = git::text(
                root,
                [
                    "config",
                    "--file",
                    ".gitmodules",
                    "--get",
                    &format!("submodule.{}.url", item.name),
                ],
            ) {
                data.insert("Url".into(), url.into());
            }
            &["SelectedSubmodule"]
        }
        Some(View::Help) => &[],
    };
    for name in names {
        values.insert((*name).into(), data.clone().into());
    }
    values
}

pub(crate) fn main_refs(root: &Path, config: &Config) -> Vec<String> {
    config
        .main_branches
        .iter()
        .filter_map(|branch| {
            let local = format!("refs/heads/{branch}");
            upstream_ref(root, &local).or_else(|| {
                [format!("refs/remotes/origin/{branch}"), local]
                    .into_iter()
                    .find(|name| crate::rebase::commit_id(root, name).is_ok())
            })
        })
        .collect()
}

fn upstream_ref(root: &Path, reference: &str) -> Option<String> {
    git::text(
        root,
        [
            "rev-parse",
            "--symbolic-full-name",
            &format!("{reference}@{{u}}"),
        ],
    )
    .ok()
    .filter(|reference| !reference.is_empty())
}

pub(crate) fn commit_status(root: &Path, item: &Item, scope: &str, mains: &[String]) -> i64 {
    let contained_in = |reference: &str| {
        git::output(root, ["merge-base", "--is-ancestor", &item.id, reference]).is_ok()
    };
    let in_scope = contained_in(scope);
    if !mains.is_empty() && (!in_scope || mains.iter().any(|reference| contained_in(reference))) {
        3 // LazyGit StatusMerged
    } else if in_scope && upstream_ref(root, scope).is_some_and(|upstream| !contained_in(&upstream))
    {
        1 // LazyGit StatusUnpushed
    } else {
        2 // LazyGit StatusPushed
    }
}

fn branch_data(root: &Path, name: &str, reference: &str, head: bool) -> Values {
    let mut data = Values::from([
        ("Name".into(), name.into()),
        ("DisplayName".into(), name.into()),
        ("Head".into(), head.into()),
        ("DetachedHead".into(), false.into()),
        ("Recency".into(), if head { "  *" } else { "" }.into()),
        ("CommitHash".into(), String::new().into()),
        ("Subject".into(), String::new().into()),
        ("UpstreamRemote".into(), String::new().into()),
        ("UpstreamBranch".into(), String::new().into()),
        ("UpstreamGone".into(), false.into()),
    ]);
    let mut pull = ("?", "?");
    let mut push = ("?", "?");
    let details = git::text(
        root,
        [
            "for-each-ref",
            "--format=%(objectname)%00%(subject)%00%(committerdate:unix)%00%(upstream:remotename)%00%(upstream:remoteref)%00%(upstream:track)%00%(push:track)%00%(upstream)",
            reference,
        ],
    ).unwrap_or_default();
    {
        let fields: Vec<_> = details.split('\0').collect();
        if let [
            hash,
            subject,
            timestamp,
            remote,
            branch,
            track,
            push_track,
            upstream,
        ] = fields.as_slice()
        {
            data.insert("CommitHash".into(), (*hash).into());
            data.insert("Subject".into(), (*subject).into());
            if !head {
                data.insert("Recency".into(), recency(timestamp).into());
            }
            data.insert("UpstreamRemote".into(), (*remote).into());
            data.insert(
                "UpstreamBranch".into(),
                branch.strip_prefix("refs/heads/").unwrap_or(branch).into(),
            );
            data.insert("UpstreamGone".into(), (*track == "[gone]").into());
            if !upstream.is_empty() {
                pull = track_counts(track);
                push = track_counts(push_track);
            }
        }
    }
    for (field, value) in [
        ("Pushables", pull.0),
        ("Pullables", pull.1),
        ("AheadForPull", pull.0),
        ("BehindForPull", pull.1),
        ("AheadForPush", push.0),
        ("BehindForPush", push.1),
    ] {
        data.insert(field.into(), value.into());
    }
    data
}

fn track_counts(track: &str) -> (&str, &str) {
    if track == "[gone]" {
        return ("?", "?");
    }
    let mut parts = track.trim_matches(['[', ']']).split(", ");
    let ahead = parts
        .clone()
        .find_map(|part| part.strip_prefix("ahead "))
        .unwrap_or("0");
    let behind = parts
        .find_map(|part| part.strip_prefix("behind "))
        .unwrap_or("0");
    (ahead, behind)
}

fn recency(timestamp: &str) -> String {
    let Ok(timestamp) = timestamp.parse::<i64>() else {
        return String::new();
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let elapsed = now.saturating_sub(timestamp);
    for (unit, seconds) in [
        ("y", 31_536_000),
        ("M", 2_628_000),
        ("w", 604_800),
        ("d", 86_400),
        ("h", 3600),
        ("m", 60),
    ] {
        if elapsed >= seconds {
            return format!("{}{unit}", elapsed / seconds);
        }
    }
    format!("{elapsed}s")
}

fn worktree_data(root: &Path, selected: &str) -> Option<Values> {
    let output = git::text(root, ["worktree", "list", "--porcelain", "-z"]).ok()?;
    let entries = output
        .split("\0\0")
        .filter_map(|entry| {
            let (path, fields) = entry.strip_prefix("worktree ")?.split_once('\0')?;
            Some((path, fields))
        })
        .collect::<Vec<_>>();
    let index = entries.iter().position(|(path, _)| *path == selected)?;
    let (path, fields) = entries[index];
    let path = Path::new(path);
    let branch = fields
        .split('\0')
        .find_map(|field| field.strip_prefix("branch refs/heads/"))
        .unwrap_or_default();
    let mut name = PathBuf::new();
    for component in path.components().rev() {
        name = Path::new(component.as_os_str()).join(name);
        if !entries
            .iter()
            .enumerate()
            .any(|(i, (other, _))| i != index && Path::new(other).ends_with(&name))
        {
            break;
        }
    }
    let missing = !path.is_dir();
    Some(Values::from([
        ("Name".into(), name.to_string_lossy().into_owned().into()),
        ("Path".into(), selected.into()),
        (
            "IsMain".into(),
            (index == 0 && !fields.split('\0').any(|field| field == "bare")).into(),
        ),
        ("IsCurrent".into(), (root == path).into()),
        ("IsPathMissing".into(), missing.into()),
        ("Branch".into(), branch.into()),
        (
            "GitDir".into(),
            (if missing {
                String::new()
            } else {
                git::git_dir(path)
                    .map(|dir| dir.to_string_lossy().into_owned())
                    .unwrap_or_default()
            })
            .into(),
        ),
    ]))
}

struct Choice {
    label: String,
    value: String,
    key: Option<KeyEvent>,
}

enum Prompt {
    Input(String, Vec<String>),
    Confirm(String),
    Menu(Vec<Choice>),
    Group(Vec<Choice>),
    Run,
}

pub struct Form {
    config: Rc<Config>,
    index: usize,
    values: Values,
    answers: Values,
    responses: Vec<Value>,
    next: usize,
    prompt: Prompt,
    title: String,
    nav: Navigation,
    /// Where the last frame drew a menu prompt's list, for the mouse.
    list_area: Option<Rect>,
}

pub enum Action {
    Stay,
    Close,
    Run(Box<Invocation>),
}

pub struct Invocation {
    pub command: Command,
    pub script: String,
    pub output: String,
    pub title: String,
    pub popup_title: Option<PopupTitle>,
    pub loading_text: String,
    pub check_for_conflicts: bool,
    /// The message shown when the command succeeds.
    pub success: Option<String>,
}

pub struct PopupTitle {
    root: PathBuf,
    template: String,
    values: Values,
}

impl PopupTitle {
    pub fn resolve(self) -> io::Result<String> {
        render(&self.root, &self.template, &self.values)
    }
}

impl Form {
    pub fn new(
        config: Rc<Config>,
        index: usize,
        root: &Path,
        view: Option<View>,
        item: Option<&Item>,
        values: Values,
    ) -> io::Result<Self> {
        let mut form = Self {
            config,
            index,
            values,
            answers: Values::new(),
            responses: Vec::new(),
            next: 0,
            prompt: Prompt::Run,
            title: String::new(),
            nav: Navigation::default(),
            list_area: None,
        };
        let members = &form.command().members;
        if members.is_empty() {
            form.advance(root)?;
        } else {
            let choices: Vec<_> = members
                .iter()
                .copied()
                .filter(|&member| form.config.custom_matches(member, view, item))
                .map(|member| {
                    let command = &form.config.custom_commands[member];
                    Choice {
                        label: command.name.clone(),
                        value: member.to_string(),
                        key: command.imported.as_ref().and_then(|command| command.key),
                    }
                })
                .collect();
            if choices.is_empty() {
                return Err(io::Error::other("No commands are available in this panel"));
            }
            form.nav.select(0, choices.len());
            form.title = form.config.custom_commands[index].name.clone();
            form.prompt = Prompt::Group(choices);
        }
        Ok(form)
    }

    fn command(&self) -> &Imported {
        self.config.custom_commands[self.index]
            .imported
            .as_ref()
            .expect("form created only for imported commands")
    }

    fn advance(&mut self, root: &Path) -> io::Result<()> {
        self.responses
            .resize(self.command().prompts.len(), "".into());
        self.values.insert(
            "PromptResponses".into(),
            Value::Array(self.responses.clone()),
        );
        self.values
            .insert("Form".into(), self.answers.clone().into());
        while let Some(prompt) = self.command().prompts.get(self.next) {
            let key = prompt["key"].as_str().unwrap_or_default();
            if let Some(condition) = prompt["condition"].as_str() {
                let result = render(root, condition, &self.values)?;
                if matches!(result.trim(), "" | "false" | "<no value>") {
                    if !key.is_empty() {
                        self.answers
                            .entry(key.to_owned())
                            .or_insert_with(|| "".into());
                        self.values
                            .insert("Form".into(), self.answers.clone().into());
                    }
                    self.next += 1;
                    continue;
                }
            }
            self.title = render(
                root,
                prompt["title"].as_str().unwrap_or("Custom command"),
                &self.values,
            )?;
            let prompt = &self.command().prompts[self.next];
            self.prompt = match prompt["type"].as_str() {
                Some("input") => Prompt::Input(
                    render(
                        root,
                        prompt["initialValue"].as_str().unwrap_or_default(),
                        &self.values,
                    )?,
                    suggestions(root, &prompt["suggestions"], &self.values)?,
                ),
                Some("confirm") => Prompt::Confirm(render(
                    root,
                    prompt["body"].as_str().unwrap_or_default(),
                    &self.values,
                )?),
                Some("menu") => Prompt::Menu(
                    prompt["options"]
                        .as_sequence()
                        .into_iter()
                        .flatten()
                        .map(|option| {
                            let value = option["value"].as_str().ok_or_else(|| {
                                io::Error::other("Custom menu option needs a value")
                            })?;
                            let value = render(root, value, &self.values)?;
                            let mut label = render(
                                root,
                                option["name"].as_str().unwrap_or(&value),
                                &self.values,
                            )?;
                            if let Some(description) = option["description"].as_str() {
                                label.push_str(&format!(
                                    " — {}",
                                    render(root, description, &self.values)?
                                ));
                            }
                            Ok(Choice {
                                label,
                                value,
                                key: option["key"].as_str().and_then(parse_key),
                            })
                        })
                        .collect::<io::Result<_>>()?,
                ),
                Some("menuFromCommand") => {
                    Prompt::Menu(command_choices(root, prompt, &self.values)?)
                }
                _ => return Err(io::Error::other("Unsupported custom prompt type")),
            };
            if let Prompt::Menu(options) = &self.prompt {
                if options.is_empty() {
                    return Err(io::Error::other("Custom prompt returned no choices"));
                }
                self.nav.select(0, options.len());
            }
            return Ok(());
        }
        self.prompt = Prompt::Run;
        Ok(())
    }

    pub fn paste(&mut self, text: &str) {
        if let Prompt::Input(value, _) = &mut self.prompt {
            crate::append_paste(value, text);
        }
    }

    pub fn editing(&self) -> bool {
        matches!(self.prompt, Prompt::Input(..))
    }

    pub fn handle(&mut self, root: &Path, key: KeyEvent) -> io::Result<Action> {
        if key.code == KeyCode::Esc {
            return Ok(Action::Close);
        }
        let answer = match &mut self.prompt {
            Prompt::Input(value, suggestions) => match key.code {
                KeyCode::Enter => Some(value.clone()),
                KeyCode::Tab => {
                    if let Some(suggestion) = suggestions.iter().find(|candidate| {
                        candidate.starts_with(value.as_str()) && *candidate != value
                    }) {
                        value.clone_from(suggestion);
                    }
                    None
                }
                KeyCode::Backspace => {
                    value.pop();
                    None
                }
                _ => {
                    if let Some(ch) = typed_character(key) {
                        value.push(ch);
                    }
                    None
                }
            },
            Prompt::Menu(options) | Prompt::Group(options) => options
                .iter()
                .find(|item| {
                    item.key.is_some_and(|binding| {
                        binding.code == key.code && binding.modifiers == key.modifiers
                    })
                })
                .or_else(|| {
                    if key.code == KeyCode::Enter {
                        options.get(self.nav.state.selected()?)
                    } else {
                        None
                    }
                })
                .map(|option| option.value.clone())
                .or_else(|| {
                    self.nav.handle(key, options.len());
                    None
                }),
            Prompt::Confirm(_) => {
                if typed_character(key) == Some('n') {
                    return Ok(Action::Close);
                }
                matches!(key.code, KeyCode::Enter)
                    .then(|| "true".into())
                    .or_else(|| (typed_character(key) == Some('y')).then(|| "true".into()))
            }
            Prompt::Run => {
                return match typed_character(key) {
                    Some('y') => {
                        let imported = self.command();
                        let script = render(root, &imported.script, &self.values)?;
                        let popup_title = if imported.output == "popup" {
                            imported
                                .output_title
                                .as_deref()
                                .filter(|title| !title.is_empty())
                                .map(|template| PopupTitle {
                                    root: root.to_owned(),
                                    template: template.to_owned(),
                                    values: self.values.clone(),
                                })
                        } else {
                            None
                        };
                        Ok(Action::Run(Box::new(Invocation {
                            command: shell(root, &script),
                            script,
                            title: self.config.custom_commands[self.index].name.clone(),
                            popup_title,
                            loading_text: imported
                                .loading_text
                                .clone()
                                .unwrap_or_else(|| "Running custom command".into()),
                            output: imported.output.clone(),
                            check_for_conflicts: imported.check_for_conflicts,
                            success: None,
                        })))
                    }
                    Some('n') => Ok(Action::Close),
                    _ => Ok(Action::Stay),
                };
            }
        };
        if let Some(answer) = answer {
            if matches!(self.prompt, Prompt::Group(_)) {
                self.index = answer.parse().map_err(io::Error::other)?;
                self.advance(root)?;
                return Ok(Action::Stay);
            }
            if !matches!(self.prompt, Prompt::Confirm(_)) {
                self.responses[self.next] = answer.clone().into();
                if let Some(name) = self.command().prompts[self.next]["key"]
                    .as_str()
                    .map(str::to_owned)
                {
                    self.answers.insert(name, answer.into());
                }
            }
            self.next += 1;
            self.advance(root)?;
        }
        Ok(Action::Stay)
    }

    /// A mouse event on the form: in a menu prompt the wheel moves, a click
    /// selects, and clicking the selection chooses it. Returns the key to
    /// handle, if any.
    pub fn mouse(&mut self, event: crossterm::event::MouseEvent) -> Option<KeyEvent> {
        let (Prompt::Menu(options) | Prompt::Group(options)) = &self.prompt else {
            return None;
        };
        let area = self.list_area?;
        (crate::list_mouse(&mut self.nav, area, options.len(), event) == crate::ListMouse::Chosen)
            .then(|| KeyEvent::new(KeyCode::Enter, crossterm::event::KeyModifiers::NONE))
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.list_area = None;
        let [body, footer] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
        let title = git::label(&self.title);
        let block = Block::bordered().title(title.as_str());
        let guide = match &self.prompt {
            Prompt::Input(value, suggestions) => {
                let matches = suggestions
                    .iter()
                    .filter(|item| item.starts_with(value))
                    .take(8)
                    .map(|item| git::label(item))
                    .collect::<Vec<_>>()
                    .join("\n");
                frame.render_widget(
                    Paragraph::new(format!("{}\n\n{matches}", git::label(value))).block(block),
                    body,
                );
                "Enter continue · Tab complete · Esc cancel"
            }
            Prompt::Confirm(text) => {
                frame.render_widget(
                    Paragraph::new(text.lines().map(git::label).collect::<Vec<_>>().join("\n"))
                        .block(block)
                        .wrap(Wrap { trim: false }),
                    body,
                );
                "Enter or y confirm · Esc cancel"
            }
            Prompt::Menu(options) | Prompt::Group(options) => {
                let list = List::new(options.iter().map(|item| git::label(&item.label)))
                    .block(block)
                    .highlight_symbol("› ")
                    .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
                self.nav.set_page(body.height);
                self.list_area = Some(body);
                frame.render_stateful_widget(list, body, &mut self.nav.state);
                "j/k move · Enter choose · Esc cancel"
            }
            Prompt::Run => {
                frame.render_widget(
                    Paragraph::new(self.config.custom_commands[self.index].name.as_str())
                        .block(Block::bordered().title("Confirm custom command")),
                    body,
                );
                "y confirm · Esc cancel"
            }
        };
        frame.render_widget(Paragraph::new(guide).style(Color::Cyan), footer);
    }
}

pub fn shell(root: &Path, script: &str) -> Command {
    let mut command = Command::new("sh");
    command.current_dir(root).args(["-c", script]);
    git::shell_context(&mut command, root);
    command
}

fn suggestions(root: &Path, spec: &Yaml, values: &Values) -> io::Result<Vec<String>> {
    let result = if let Some(command) = spec["command"].as_str() {
        let output = shell(root, &render(root, command, values)?).output()?;
        String::from_utf8_lossy(&git::checked(output)?).into_owned()
    } else {
        let args: &[&str] = match spec["preset"].as_str() {
            Some("branches") => &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
            Some("remoteBranches") => {
                &["for-each-ref", "--format=%(refname:short)", "refs/remotes"]
            }
            Some("tags") => &["tag", "--list"],
            Some("remotes") => &["remote"],
            Some("files") => &["ls-files"],
            Some("authors") => &["log", "-200", "--format=%an <%ae>"],
            Some("refs") => &["for-each-ref", "--format=%(refname:short)"],
            _ => return Ok(Vec::new()),
        };
        git::text(root, args)?
    };
    let mut items: Vec<_> = result
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    items.sort();
    items.dedup();
    Ok(items)
}

fn command_choices(root: &Path, prompt: &Yaml, values: &Values) -> io::Result<Vec<Choice>> {
    let command = prompt["command"]
        .as_str()
        .ok_or_else(|| io::Error::other("Custom menu needs a command"))?;
    let output = git::checked(shell(root, &render(root, command, values)?).output()?)?;
    let filter = prompt["filter"]
        .as_str()
        .map(|filter| -> io::Result<_> {
            regex::Regex::new(&render(root, filter, values)?).map_err(io::Error::other)
        })
        .transpose()?;
    let mut options = Vec::new();
    for line in String::from_utf8_lossy(&output)
        .lines()
        .filter(|line| !line.is_empty())
    {
        let mut row = values.clone();
        if let Some(filter) = &filter {
            let Some(captures) = filter.captures(line) else {
                continue;
            };
            for (index, name) in filter.capture_names().enumerate() {
                let value = captures.get(index).map_or("", |capture| capture.as_str());
                row.insert(format!("group_{index}"), value.into());
                if let Some(name) = name {
                    row.insert(name.to_owned(), value.into());
                }
            }
        }
        let value = prompt["valueFormat"]
            .as_str()
            .map_or_else(|| Ok(line.into()), |format| render(root, format, &row))?;
        let label = prompt["labelFormat"]
            .as_str()
            .map_or_else(|| Ok(value.clone()), |format| render(root, format, &row))?;
        options.push(Choice {
            label,
            value,
            key: None,
        });
    }
    Ok(options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn renders_selected_fields_and_quotes_shell_values() {
        let values = HashMap::from([(
            "SelectedFile".into(),
            Value::from(HashMap::from([
                ("Name".into(), Value::from("a' b; $(false)")),
                ("HasUnstagedChanges".into(), true.into()),
            ])),
        )]);
        let command = render(
            Path::new("."),
            "git {{if .SelectedFile.HasUnstagedChanges}}add{{else}}reset{{end}} -- {{.SelectedFile.Name | quote}}",
            &values,
        ).unwrap();
        assert_eq!(
            shell_words::split(&command).unwrap(),
            ["git", "add", "--", "a' b; $(false)"]
        );
    }

    #[test]
    fn run_command_uses_the_selected_directory_and_rejects_multiline_output() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::write(repo.path().join("input"), "current repo\n").unwrap();
        assert_eq!(
            render(
                repo.path(),
                r#"{{ runCommand "cat input" }}"#,
                &Values::new()
            )
            .unwrap(),
            "current repo"
        );
        assert!(
            render(
                repo.path(),
                r#"{{ runCommand "printf 'one\ntwo\n'" }}"#,
                &Values::new()
            )
            .unwrap_err()
            .to_string()
            .contains("one line")
        );
    }

    #[test]
    fn grouped_shortcuts_choose_only_commands_for_the_active_panel() {
        let repo = tempfile::tempdir().unwrap();
        let yaml = repo.path().join("config.yml");
        std::fs::write(
            &yaml,
            r#"
customCommands:
  - key: X
    description: Branch helpers
    commandMenu:
      - key: f
        context: files
        command: 'printf file'
        description: File helper
      - key: b
        context: localBranches
        command: 'printf branch'
        description: Branch helper
"#,
        )
        .unwrap();
        let config = Rc::new(Config::load(Some(&yaml)).unwrap());
        assert!(config.custom_commands[0].grouped);
        assert!(config.custom_commands[1].grouped);
        assert!(!config.custom_commands[2].grouped);
        assert!(!config.custom_matches(2, Some(View::Stash), None));
        let mut menu = Form::new(
            config,
            2,
            repo.path(),
            Some(View::Branches),
            None,
            Values::new(),
        )
        .unwrap();
        assert!(matches!(
            menu.handle(repo.path(), key(KeyCode::Char('f'))).unwrap(),
            Action::Stay
        ));
        assert!(matches!(&menu.prompt, Prompt::Group(items) if items.len() == 1));
        assert!(matches!(
            menu.handle(repo.path(), key(KeyCode::Char('b'))).unwrap(),
            Action::Stay
        ));
        let Action::Run(mut invocation) =
            menu.handle(repo.path(), key(KeyCode::Char('y'))).unwrap()
        else {
            panic!("expected configured branch command");
        };
        assert_eq!(
            git::checked(invocation.command.output().unwrap()).unwrap(),
            b"branch"
        );
    }

    #[test]
    fn runs_multi_step_form_with_dynamic_choices_and_skips_false_conditions() {
        let root = tempfile::tempdir().unwrap();
        let config_path = root.path().join("config.yml");
        std::fs::write(
            &config_path,
            r#"
customCommands:
  - context: global
    description: Test command
    command: "printf '%s' {{.Form.Branch | quote}}"
    output: popup
    prompts:
      - type: menuFromCommand
        key: Prefix
        command: "printf '%s\n' 'origin/feature-1'"
        filter: '^origin/(?P<branch>.*)$'
        valueFormat: '{{ .branch }}'
      - type: input
        key: Skipped
        condition: '{{ eq .Form.Prefix "other" }}'
      - type: input
        key: Branch
        initialValue: '{{ .Form.Prefix }}'
      - type: confirm
        title: Confirm
"#,
        )
        .unwrap();
        let config = Rc::new(Config::load(Some(&config_path)).unwrap());
        let mut form = Form::new(config, 0, root.path(), None, None, Values::new()).unwrap();
        assert!(matches!(
            form.handle(root.path(), key(KeyCode::Enter)).unwrap(),
            Action::Stay
        ));
        assert!(form.editing());
        form.paste(" '$(false)'");
        assert!(matches!(
            form.handle(root.path(), key(KeyCode::Enter)).unwrap(),
            Action::Stay
        ));
        assert!(matches!(
            form.handle(root.path(), key(KeyCode::Enter)).unwrap(),
            Action::Stay
        ));
        let Action::Run(mut invocation) =
            form.handle(root.path(), key(KeyCode::Char('y'))).unwrap()
        else {
            panic!("expected command");
        };
        let output = git::checked(invocation.command.output().unwrap()).unwrap();
        assert_eq!(output, b"feature-1'$(false)'");
    }
}
