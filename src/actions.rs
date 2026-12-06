use std::{
    process::Command,
    rc::Rc,
    time::{Duration, Instant},
};

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Block, BorderType, Clear, List, ListItem, Paragraph},
};

use crate::{
    Navigation,
    config::Config,
    git,
    git_ui::{Item, View},
    typed_character,
};

#[derive(Clone, Copy)]
pub enum Operation {
    Git(&'static [&'static str]),
    InteractiveRebase,
    SimpleRebase,
    SplitStack,
    RebaseEdit(&'static str),
    CreateFixup,
    DropCommits,
    RevertCommits,
    ResetAuthor,
    SetAuthor,
    Discard {
        unstaged_only: bool,
    },
    AddCoAuthorToCommits,
    Push,
    PushSetUpstream,
    PullSetUpstream,
    SyncMainBranch,
    SquashMergeCommit,
    AbortMergeToUpstream,
    RestoreHead,
    RedoHead,
    GithubPr,
    CreatePullRequest {
        targeted: bool,
    },
    OpenCommitInBrowser,
    BranchDivergence {
        upstream: bool,
    },
    CommitEditor,
    CommitWithoutHooks,
    AddCoAuthor,
    PasteCommitMessage,
    CopyCommit(&'static str),
    Copy,
    Shell,
    Custom(usize),
    RenameStash,
    ApplyHistorical {
        reverse: bool,
    },
    RewriteHistorical {
        split: bool,
    },
    MovePatchToIndex,
    MovePatchToCommit,
    CherryQueue,
    RebaseFromMark,
    FilterHistory,
    FilterAuthor {
        selected: bool,
    },
    FilterMessage,
    FilterDate,
    EditRebasePlan,
    ClearHistoryFilter,
    ContinueAfterConflicts(git::Operation),
    Squash {
        fixup: bool,
    },
    MoveCommits {
        down: bool,
    },
    ApplyFixups,
    EditCommit,
    RewordEditor,
    HardResetAutostash,
    StageAllAndCommit {
        skip_hooks: bool,
    },
    NukeWorkingTree,
    FilterFiles(crate::files::FileFilter),
    Quit,
    UndoResolution,
    /// Delete the branch on its remote (`git push <remote> --delete`),
    /// and with `local` the local branch first.
    DeleteRemoteBranch {
        local: bool,
    },
}

/// How long a destructive confirmation ignores y and Enter after it
/// opens, so it is read before it is confirmed.
pub const DESTRUCTIVE_DELAY: Duration = Duration::from_secs(2);

impl Operation {
    /// Operations whose confirmation is red and locked for
    /// `DESTRUCTIVE_DELAY`: they change a server for everyone.
    pub fn destructive(self) -> bool {
        matches!(self, Self::DeleteRemoteBranch { .. })
    }

    /// Operations that rewrite the selected commits. LazyGit disables them
    /// while history is filtered, where a selection can hide commits.
    pub fn rewrites_history(self) -> bool {
        matches!(
            self,
            Self::DropCommits
                | Self::Squash { .. }
                | Self::MoveCommits { .. }
                | Self::ApplyFixups
                | Self::EditCommit
                | Self::RewordEditor
                | Self::RebaseEdit(_)
                | Self::CreateFixup
                | Self::ResetAuthor
                | Self::SetAuthor
                | Self::AddCoAuthorToCommits
                | Self::InteractiveRebase
                | Self::RewriteHistorical { .. }
                | Self::MovePatchToIndex
                | Self::MovePatchToCommit
        )
    }
}

/// What the files selected for a discard hold, which decides the choices
/// the discard menu offers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DiscardKind {
    /// Only untracked files: discarding deletes them.
    Untracked { several: bool },
    /// Changes in one area only (staged or unstaged): one way to discard.
    Single,
    /// Staged and unstaged changes: discard both, or the unstaged only.
    Both,
}

impl DiscardKind {
    pub fn of(changes: &[&crate::git::Change]) -> Self {
        if !changes.is_empty() && changes.iter().all(|change| change.untracked()) {
            return Self::Untracked {
                several: changes.len() > 1,
            };
        }
        let staged = changes.iter().any(|change| change.has_staged());
        let unstaged = changes
            .iter()
            .any(|change| !change.conflicted() && (change.untracked() || change.working != '.'));
        if staged && unstaged {
            Self::Both
        } else {
            Self::Single
        }
    }
}

#[derive(Clone, Copy)]
struct Spec {
    label: &'static str,
    operation: Operation,
    input: Option<&'static str>,
    confirm: bool,
}

struct Menu {
    specs: Vec<Spec>,
    nav: Navigation,
    search: Option<String>,
}

pub struct Actions {
    target: Option<Item>,
    commits: Vec<String>,
    config: Rc<Config>,
    menu: Menu,
    pending: Option<(Spec, String)>,
    confirming: bool,
    force_push: Option<Box<Command>>,
    /// A prompt opened on its own, not from the menu: Esc closes it.
    standalone: bool,
    /// The menu's title in place of "Git actions".
    title: Option<String>,
    /// Explanations of the menu's choices, shown by `?`, and whether
    /// they are showing.
    help: Option<&'static [(&'static str, &'static str)]>,
    showing_help: bool,
    /// Where the last frame drew the popup, for the mouse.
    popup: Rect,
    /// Known authors for author prompts, loaded on first need, and the
    /// highlighted suggestion.
    authors: Option<Vec<String>>,
    suggestion: usize,
    /// When the current confirmation opened, for the destructive delay.
    confirm_opened: Option<Instant>,
    /// Shown in red above a destructive confirmation, and what it names in
    /// place of the selection (such as `origin/feature`).
    warning: Option<String>,
    subject: Option<String>,
}

pub struct Request {
    pub operation: Operation,
    pub label: String,
    pub target: Option<Item>,
    pub value: String,
    pub commits: Vec<String>,
}

pub enum Action {
    Stay,
    Close,
    Run(Box<Request>),
    ForcePush(Box<Command>),
}

const fn git_op(
    label: &'static str,
    args: &'static [&'static str],
    input: Option<&'static str>,
    confirm: bool,
) -> Spec {
    Spec {
        label,
        operation: Operation::Git(args),
        input,
        confirm,
    }
}

const fn special(
    label: &'static str,
    operation: Operation,
    input: Option<&'static str>,
    confirm: bool,
) -> Spec {
    Spec {
        label,
        operation,
        input,
        confirm,
    }
}

const GENERAL: &[Spec] = &[
    git_op("Fetch and prune", &["fetch", "--prune"], None, false),
    special(
        "Commit staged changes without hooks",
        Operation::CommitWithoutHooks,
        None,
        false,
    ),
    git_op(
        "Pull (fast-forward only)",
        &["pull", "--ff-only"],
        None,
        true,
    ),
    special(
        "Sync main/master from origin (autostash)",
        Operation::SyncMainBranch,
        None,
        true,
    ),
    git_op("Pull using Git config", &["pull", "--no-edit"], None, true),
    git_op(
        "Pull with merge",
        &["pull", "--no-rebase", "--ff", "--no-edit"],
        None,
        true,
    ),
    git_op(
        "Pull with rebase",
        &["pull", "--rebase", "--ff", "--no-edit"],
        None,
        true,
    ),
    special(
        "Pull and set upstream",
        Operation::PullSetUpstream,
        Some("Remote and branch, e.g. origin main"),
        true,
    ),
    git_op("Push using Git config", &["push", "--no-force"], None, true),
    special(
        "Push current branch to upstream",
        Operation::Push,
        None,
        true,
    ),
    special(
        "Push and set upstream",
        Operation::PushSetUpstream,
        Some("Remote and branch, e.g. origin main"),
        true,
    ),
    git_op(
        "Create and switch to branch",
        &["switch", "-c", "$value"],
        Some("New branch name"),
        false,
    ),
    git_op(
        "Create a lightweight tag at HEAD",
        &["tag", "--", "$value", "HEAD"],
        Some("Tag name"),
        false,
    ),
    git_op(
        "Create a stash including untracked files",
        &["stash", "push", "--include-untracked", "-m", "$value"],
        Some("Stash message"),
        true,
    ),
    git_op(
        "Amend HEAD with staged changes",
        &["commit", "--amend", "--no-edit"],
        None,
        true,
    ),
    git_op(
        "Amend HEAD and change the message",
        &["commit", "--amend", "-m", "$value"],
        Some("New commit message"),
        true,
    ),
    git_op(
        "Sign off a commit",
        &["commit", "--signoff", "-m", "$value"],
        Some("Commit message"),
        false,
    ),
    special(
        "Commit staged changes with Git editor",
        Operation::CommitEditor,
        None,
        false,
    ),
    git_op(
        "Commit staged changes without verification hooks",
        &["commit", "--no-verify", "-m", "$value"],
        Some("Commit message"),
        true,
    ),
    git_op("Stage all changes", &["add", "--all"], None, true),
    git_op(
        "Unstage all changes",
        &["reset", "--quiet", "--", "."],
        None,
        true,
    ),
    git_op(
        "Add remote",
        &["remote", "add", "--", "$word", "$rest"],
        Some("Remote name followed by its URL"),
        false,
    ),
    git_op(
        "Add worktree with a new branch",
        &["worktree", "add", "-b", "$word", "--", "$rest"],
        Some("New branch name followed by the worktree directory"),
        false,
    ),
    special(
        "Interactive rebase onto a revision",
        Operation::InteractiveRebase,
        Some("Base revision, e.g. HEAD~3"),
        true,
    ),
    git_op("Continue rebase", &["rebase", "--continue"], None, false),
    git_op(
        "Skip current rebase commit",
        &["rebase", "--skip"],
        None,
        true,
    ),
    git_op("Abort rebase", &["rebase", "--abort"], None, true),
    special(
        "Edit the remaining rebase steps",
        Operation::EditRebasePlan,
        None,
        false,
    ),
    git_op("Continue git am", &["am", "--continue"], None, false),
    git_op("Skip current git am patch", &["am", "--skip"], None, true),
    git_op("Abort git am", &["am", "--abort"], None, true),
    git_op("Continue merge", &["merge", "--continue"], None, false),
    git_op("Abort merge", &["merge", "--abort"], None, true),
    git_op(
        "Continue cherry-pick",
        &["cherry-pick", "--continue"],
        None,
        false,
    ),
    git_op(
        "Skip current cherry-pick",
        &["cherry-pick", "--skip"],
        None,
        true,
    ),
    git_op("Abort cherry-pick", &["cherry-pick", "--abort"], None, true),
    git_op("Continue revert", &["revert", "--continue"], None, false),
    git_op("Skip current revert", &["revert", "--skip"], None, true),
    git_op("Abort revert", &["revert", "--abort"], None, true),
    git_op("Start bisect", &["bisect", "start"], None, true),
    git_op(
        "Mark current bisect commit good",
        &["bisect", "good"],
        None,
        false,
    ),
    git_op(
        "Mark current bisect commit bad",
        &["bisect", "bad"],
        None,
        false,
    ),
    git_op(
        "Skip current bisect commit",
        &["bisect", "skip"],
        None,
        false,
    ),
    git_op("End bisect", &["bisect", "reset"], None, true),
    special(
        "Undo last HEAD change (reflog, keep local changes)",
        Operation::RestoreHead,
        None,
        true,
    ),
    special(
        "Redo last yaan undo (keep local changes)",
        Operation::RedoHead,
        None,
        true,
    ),
    git_op(
        "Discard all tracked worktree and index changes",
        &[
            "restore",
            "--source=HEAD",
            "--staged",
            "--worktree",
            "--",
            ".",
        ],
        None,
        true,
    ),
    git_op(
        "Preview untracked files that clean would remove",
        &["clean", "-nd"],
        None,
        false,
    ),
    git_op(
        "Remove untracked files and directories (Git clean)",
        &["clean", "-fd"],
        None,
        true,
    ),
    git_op("Prune stale worktrees", &["worktree", "prune"], None, true),
    special(
        "Run shell command here",
        Operation::Shell,
        Some("Shell command"),
        true,
    ),
];

/// LazyGit's `n`: a new branch starting at the selection, checked out.
pub const NEW_BRANCH: &str = "New branch from here and switch to it";

/// The local-branch entries `d` offers.
const DELETE_BRANCH: [&str; 2] = ["Delete branch (merged only)", "Force-delete branch"];

const LOCAL_BRANCH: &[Spec] = &[
    git_op("Switch to branch", &["switch", "--", "$name"], None, false),
    git_op(
        NEW_BRANCH,
        &["switch", "--create", "$value", "$ref"],
        Some("New branch name"),
        false,
    ),
    git_op(
        "Create a branch from this branch",
        &["branch", "--", "$value", "$ref"],
        Some("New branch name"),
        false,
    ),
    git_op(
        "Rename branch",
        &["branch", "-m", "--", "$name", "$value"],
        Some("New branch name"),
        true,
    ),
    git_op(
        "Delete branch (merged only)",
        &["branch", "-d", "--", "$name"],
        None,
        true,
    ),
    git_op(
        "Force-delete branch",
        &["branch", "-D", "--", "$name"],
        None,
        true,
    ),
    git_op(
        "Merge branch into current branch",
        &["merge", "--no-edit", "--", "$ref"],
        None,
        true,
    ),
    special(
        "Rebase current branch onto this branch",
        Operation::SimpleRebase,
        None,
        true,
    ),
    special(
        "Interactively rebase onto this branch",
        Operation::InteractiveRebase,
        None,
        true,
    ),
    git_op(
        "Create worktree for branch",
        &["worktree", "add", "--", "$value", "$name"],
        Some("New worktree directory"),
        false,
    ),
    git_op(
        "Set branch upstream",
        &["branch", "--set-upstream-to", "$value", "--", "$name"],
        Some("Upstream, e.g. origin/main"),
        false,
    ),
    git_op(
        "Unset branch upstream",
        &["branch", "--unset-upstream", "--", "$name"],
        None,
        true,
    ),
    special(
        "View divergence from upstream",
        Operation::BranchDivergence { upstream: true },
        None,
        false,
    ),
    special(
        "View divergence from base branch",
        Operation::BranchDivergence { upstream: false },
        None,
        false,
    ),
    special(
        "Open associated pull request",
        Operation::GithubPr,
        None,
        false,
    ),
    special(
        "Create pull request in browser",
        Operation::CreatePullRequest { targeted: false },
        None,
        true,
    ),
    special(
        "Create pull request for a target branch",
        Operation::CreatePullRequest { targeted: true },
        Some("Target remote and branch, e.g. upstream main"),
        true,
    ),
];

const REMOTE_BRANCH: &[Spec] = &[
    git_op(
        "Switch to a new branch tracking this remote",
        &["switch", "--track", "--", "$name"],
        None,
        false,
    ),
    git_op(
        NEW_BRANCH,
        &["switch", "--create", "$value", "$ref"],
        Some("New branch name"),
        false,
    ),
    git_op(
        "Create a branch from this remote branch",
        &["branch", "--", "$value", "$ref"],
        Some("New branch name"),
        false,
    ),
    git_op(
        "Create worktree with a new branch tracking this remote branch",
        &["worktree", "add", "--track", "-b", "$word", "--", "$rest", "$ref"],
        Some("New branch name followed by the worktree directory"),
        false,
    ),
    git_op(
        "Merge remote branch into current branch",
        &["merge", "--no-edit", "--", "$ref"],
        None,
        true,
    ),
    special(
        "Rebase current branch onto this remote branch",
        Operation::SimpleRebase,
        None,
        true,
    ),
    special(
        "Interactively rebase onto this remote branch",
        Operation::InteractiveRebase,
        None,
        true,
    ),
];

const COMMIT: &[Spec] = &[
    git_op(
        "Check out commit (detached HEAD)",
        &["checkout", "--detach", "$ref"],
        None,
        true,
    ),
    git_op(
        "Create worktree at this commit (detached HEAD)",
        &["worktree", "add", "--detach", "--", "$value", "$ref"],
        Some("New worktree directory"),
        false,
    ),
    special(
        "Copy commit subject",
        Operation::CopyCommit("%s"),
        None,
        false,
    ),
    special(
        "Copy commit message (subject and body)",
        Operation::CopyCommit("%B"),
        None,
        false,
    ),
    special(
        "Copy commit author",
        Operation::CopyCommit("%an <%ae>"),
        None,
        false,
    ),
    special(
        "Reset author of selected commits to you",
        Operation::ResetAuthor,
        None,
        false,
    ),
    special(
        "Change author of selected commits",
        Operation::SetAuthor,
        Some("Author (Name <email>)"),
        false,
    ),
    special(
        "Add co-author to selected commits",
        Operation::AddCoAuthorToCommits,
        Some("Co-author (Name <email>)"),
        false,
    ),
    special(
        "Open commit in browser",
        Operation::OpenCommitInBrowser,
        None,
        false,
    ),
    git_op(
        NEW_BRANCH,
        &["switch", "--create", "$value", "$ref"],
        Some("New branch name"),
        false,
    ),
    git_op(
        "Create branch at commit",
        &["branch", "--", "$value", "$ref"],
        Some("Branch name"),
        false,
    ),
    git_op(
        "Create tag at commit",
        &["tag", "--", "$value", "$ref"],
        Some("Tag name"),
        false,
    ),
    git_op(
        "Detach HEAD at commit",
        &["switch", "--detach", "--", "$ref"],
        None,
        true,
    ),
    git_op(
        "Cherry-pick commit",
        &["cherry-pick", "--", "$ref"],
        None,
        true,
    ),
    special(
        "Revert selected commits",
        Operation::RevertCommits,
        None,
        true,
    ),
    special(
        "Create a fixup commit from staged changes",
        Operation::CreateFixup,
        None,
        true,
    ),
    special(
        "Reword commit",
        Operation::RebaseEdit("reword"),
        None,
        false,
    ),
    special(
        "Reword commit with editor",
        Operation::RewordEditor,
        None,
        false,
    ),
    special(
        "Squash selected commits into the commit below",
        Operation::Squash { fixup: false },
        None,
        true,
    ),
    special(
        "Fixup selected commits into the commit below (keep its message)",
        Operation::Squash { fixup: true },
        None,
        true,
    ),
    special(
        "Move selected commits down",
        Operation::MoveCommits { down: true },
        None,
        false,
    ),
    special(
        "Move selected commits up",
        Operation::MoveCommits { down: false },
        None,
        false,
    ),
    special(
        "Apply fixup commits above this commit (autosquash)",
        Operation::ApplyFixups,
        None,
        true,
    ),
    special(
        "Edit commit (stop the rebase here)",
        Operation::EditCommit,
        None,
        true,
    ),
    special(
        "Amend an older commit with staged changes",
        Operation::RebaseEdit("amend"),
        None,
        true,
    ),
    special(
        "Interactively rebase commits after this commit",
        Operation::InteractiveRebase,
        None,
        true,
    ),
    git_op(
        "Mark commit good for bisect",
        &["bisect", "good", "$ref"],
        None,
        true,
    ),
    git_op(
        "Mark commit bad for bisect",
        &["bisect", "bad", "$ref"],
        None,
        true,
    ),
    git_op(
        "Skip commit in bisect",
        &["bisect", "skip", "$ref"],
        None,
        true,
    ),
    git_op(
        "Soft reset to commit (keep index and worktree)",
        &["reset", "--soft", "$ref"],
        None,
        true,
    ),
    git_op(
        "Mixed reset to commit (keep worktree)",
        &["reset", "--mixed", "$ref"],
        None,
        true,
    ),
    git_op(
        "Hard reset to commit (discard tracked changes)",
        &["reset", "--hard", "$ref"],
        None,
        true,
    ),
    special(
        "Hard reset to commit, keeping local changes (autostash)",
        Operation::HardResetAutostash,
        None,
        true,
    ),
];

const TAG: &[Spec] = &[
    git_op(
        "Check out tag (detached HEAD)",
        &["checkout", "--detach", "$ref"],
        None,
        true,
    ),
    git_op(
        "Detach HEAD at tag",
        &["switch", "--detach", "--", "$ref"],
        None,
        true,
    ),
    git_op(
        NEW_BRANCH,
        &["switch", "--create", "$value", "$ref"],
        Some("New branch name"),
        false,
    ),
    git_op(
        "Create branch from tag",
        &["branch", "--", "$value", "$ref"],
        Some("Branch name"),
        false,
    ),
    git_op(
        "Delete local tag",
        &["tag", "-d", "--", "$name"],
        None,
        true,
    ),
];

const STASH: &[Spec] = &[
    git_op(
        "Apply stash (keep stash)",
        &["stash", "apply", "--index", "$ref"],
        None,
        true,
    ),
    git_op(
        "Pop stash",
        &["stash", "pop", "--index", "$ref"],
        None,
        true,
    ),
    git_op("Drop stash", &["stash", "drop", "$ref"], None, true),
    git_op(
        "Create branch from stash",
        &["stash", "branch", "$value", "$ref"],
        Some("New branch name"),
        true,
    ),
];

const WORKTREE: &[Spec] = &[
    git_op(
        "Lock worktree",
        &["worktree", "lock", "--", "$ref"],
        None,
        false,
    ),
    git_op(
        "Unlock worktree",
        &["worktree", "unlock", "--", "$ref"],
        None,
        false,
    ),
    git_op(
        "Move worktree",
        &["worktree", "move", "--", "$ref", "$value"],
        Some("New directory"),
        true,
    ),
    git_op(
        "Remove worktree (Git refuses if dirty)",
        &["worktree", "remove", "--", "$ref"],
        None,
        true,
    ),
    git_op(
        "Force remove worktree (discards its uncommitted changes)",
        &["worktree", "remove", "--force", "--", "$ref"],
        None,
        true,
    ),
    git_op(
        "Prune records of worktrees whose directory is gone",
        &["worktree", "prune", "--verbose"],
        None,
        false,
    ),
];

/// LazyGit's `M` on a branch: ways to bring it into the current branch.
/// Each flag comes before `--no-edit`, so `git.merging.args` is not added.
const MERGE: &[Spec] = &[
    git_op("Merge", &["merge", "--no-edit", "--", "$ref"], None, false),
    git_op(
        "Merge with a merge commit (--no-ff)",
        &["merge", "--no-ff", "--no-edit", "--", "$ref"],
        None,
        false,
    ),
    git_op(
        "Fast-forward only (--ff-only)",
        &["merge", "--ff-only", "--no-edit", "--", "$ref"],
        None,
        false,
    ),
    git_op(
        "Squash merge, leave changes staged",
        &["merge", "--squash", "--", "$ref"],
        None,
        false,
    ),
    special(
        "Squash merge and commit",
        Operation::SquashMergeCommit,
        None,
        false,
    ),
    special(
        "Rebase current branch onto this branch",
        Operation::SimpleRebase,
        None,
        false,
    ),
];

/// What each `M` choice does, for `?` in that menu: (label, explanation).
const MERGE_HELP: &[(&str, &str)] = &[
    (
        "Merge",
        "Brings the branch's commits into yours. If yours has no new commits, Git just moves it forward (fast-forward); otherwise it adds a merge commit that joins the two histories. git.merging.args from your config applies here.",
    ),
    (
        "Merge with a merge commit (--no-ff)",
        "Always adds a merge commit, even when a fast-forward would do. History then shows the branch was merged as one unit, and it can be undone by reverting that one commit.",
    ),
    (
        "Fast-forward only (--ff-only)",
        "Only moves your branch forward to the other branch's tip. Git refuses if your branch has commits the other lacks, so nothing is ever merged or rewritten.",
    ),
    (
        "Squash merge, leave changes staged",
        "Takes all of the branch's changes and stages them as if you made them yourself, without committing. You review them and write the commit. The branch's individual commits are not kept in your history.",
    ),
    (
        "Squash merge and commit",
        "Same as the squash above, then commits right away as one commit whose message lists the squashed commits.",
    ),
    (
        "Rebase current branch onto this branch",
        "Replays your branch's commits on top of the other branch, one by one, so history stays a straight line with no merge commit. It rewrites your commits: if you already pushed them, you will need to force-push.",
    ),
];

/// `X` during a merge: ways out of it.
const ABORT_MERGE: &[Spec] = &[
    git_op(
        "Abort merge, back to your last commit",
        &["merge", "--abort"],
        None,
        false,
    ),
    special(
        "Abort merge and reset to the remote branch (drops unpushed commits)",
        Operation::AbortMergeToUpstream,
        None,
        true,
    ),
];

const ABORT_MERGE_HELP: &[(&str, &str)] = &[
    (
        "Abort merge, back to your last commit",
        "Cancels the merge (git merge --abort): conflict markers and the merged-in changes go away, and your branch is back where it was before you merged. Your own commits, pushed or not, stay.",
    ),
    (
        "Abort merge and reset to the remote branch (drops unpushed commits)",
        "Cancels the merge, then makes your branch match its upstream, such as origin/main, as last fetched (git reset --hard @{upstream}). Commits you never pushed and uncommitted changes are thrown away; the reflog still has them.",
    ),
];

const REMOTE: &[Spec] = &[
    git_op(
        "Fetch and prune this remote",
        &["fetch", "--prune", "--", "$ref"],
        None,
        false,
    ),
    git_op(
        "Push current branch and set upstream",
        &[
            "push",
            "--no-force",
            "--no-mirror",
            "--no-follow-tags",
            "--set-upstream",
            "--",
            "$ref",
            "HEAD",
        ],
        None,
        true,
    ),
    git_op(
        "Rename remote",
        &["remote", "rename", "--", "$name", "$value"],
        Some("New remote name"),
        true,
    ),
    git_op(
        "Change remote URL",
        &["remote", "set-url", "--", "$name", "$value"],
        Some("New remote URL"),
        true,
    ),
    git_op(
        "Remove remote",
        &["remote", "remove", "--", "$name"],
        None,
        true,
    ),
];

const FILE: &[Spec] = &[
    git_op(
        "Resolve selected file with configured mergetool",
        &["mergetool", "--", "$ref"],
        None,
        true,
    ),
    git_op(
        "Use ours for conflicted file (stage separately)",
        &["checkout", "--ours", "--", "$ref"],
        None,
        true,
    ),
    git_op(
        "Use theirs for conflicted file (stage separately)",
        &["checkout", "--theirs", "--", "$ref"],
        None,
        true,
    ),
    git_op(
        "Discard unstaged changes to selected tracked file",
        &["restore", "--worktree", "--", "$ref"],
        None,
        true,
    ),
    git_op(
        "Preview clean for selected untracked path",
        &["clean", "-nd", "--", "$ref"],
        None,
        false,
    ),
    git_op(
        "Remove selected untracked path (Git clean)",
        &["clean", "-fd", "--", "$ref"],
        None,
        true,
    ),
];

const SUBMODULE: &[Spec] = &[
    git_op(
        "Initialize submodule",
        &["submodule", "init", "--", "$ref"],
        None,
        true,
    ),
    git_op(
        "Update submodule (recursive)",
        &["submodule", "update", "--init", "--recursive", "--", "$ref"],
        None,
        true,
    ),
    git_op(
        "Sync submodule URLs from .gitmodules",
        &["submodule", "sync", "--recursive", "--", "$ref"],
        None,
        true,
    ),
    git_op(
        "Deinitialize submodule (unless modified)",
        &["submodule", "deinit", "--", "$ref"],
        None,
        true,
    ),
];

const COMMIT_FILE: &[Spec] = &[git_op(
    "Restore this version of file to worktree",
    &[
        "restore",
        "--source",
        "$revision",
        "--worktree",
        "--",
        "$ref",
    ],
    None,
    true,
)];

impl Actions {
    /// LazyGit's `d` in the files window: discard the selected files'
    /// changes. Offers only the choices that differ for what is selected:
    /// untracked files can only be deleted, and "unstaged only" is offered
    /// only when the selection has both staged and unstaged changes.
    pub fn discard(
        config: Rc<Config>,
        target: Option<Item>,
        kind: DiscardKind,
        subject: Option<String>,
    ) -> Self {
        let confirm = !config.skip_discard_warning;
        let all = |label| {
            special(
                label,
                Operation::Discard {
                    unstaged_only: false,
                },
                None,
                confirm,
            )
        };
        let mut menu = Self::new(None, target, config);
        menu.subject = subject;
        menu.menu.specs = match kind {
            DiscardKind::Untracked { several: false } => vec![all("Delete untracked file")],
            DiscardKind::Untracked { several: true } => vec![all("Delete untracked files")],
            DiscardKind::Single => vec![all("Discard changes")],
            DiscardKind::Both => vec![
                all("Discard staged and unstaged changes"),
                special(
                    "Discard unstaged changes only",
                    Operation::Discard {
                        unstaged_only: true,
                    },
                    None,
                    confirm,
                ),
            ],
        };
        menu.reset_selection();
        menu
    }

    /// LazyGit's `d` on a local branch: delete it locally, merged only or
    /// forced. Never on a remote (see `no_action_deletes_a_remote_branch`).
    pub fn delete_branch(config: Rc<Config>, target: Item) -> Self {
        let mut menu = Self::new(None, Some(target), config);
        menu.menu.specs = LOCAL_BRANCH
            .iter()
            .filter(|spec| DELETE_BRANCH.contains(&spec.label))
            .copied()
            .collect();
        menu.reset_selection();
        menu
    }

    /// LazyGit's prompt when committing with nothing staged.
    pub fn stage_all_and_commit(config: Rc<Config>, skip_hooks: bool) -> Self {
        let spec = special(
            "No files staged. Stage all files and commit",
            Operation::StageAllAndCommit { skip_hooks },
            None,
            true,
        );
        let mut menu = Self::new(None, None, config);
        menu.menu.specs = vec![spec];
        menu.pending = Some((spec, String::new()));
        menu.confirming = true;
        menu
    }

    /// Offer to put the file's just-saved conflict resolution back.
    pub fn add_undo_resolution(&mut self) {
        self.menu.specs.insert(
            0,
            special(
                "Undo the last saved conflict resolution (restore the conflict)",
                Operation::UndoResolution,
                None,
                false,
            ),
        );
        self.reset_selection();
    }

    /// `confirmOnQuit`: ask before leaving yaan.
    pub fn confirm_quit(config: Rc<Config>) -> Self {
        let spec = special("Quit yaan", Operation::Quit, None, true);
        let mut menu = Self::new(None, None, config);
        menu.menu.specs = vec![spec];
        menu.pending = Some((spec, String::new()));
        menu.confirming = true;
        menu
    }

    /// LazyGit's `D` in the files window: ways to throw away local work.
    pub fn reset_worktree(config: Rc<Config>) -> Self {
        let confirm = !config.skip_discard_warning;
        let mut menu = Self::new(None, None, config);
        menu.menu.specs = vec![
            special(
                "Nuke working tree (discard all changes and untracked files)",
                Operation::NukeWorkingTree,
                None,
                true,
            ),
            git_op(
                "Discard unstaged changes",
                &["restore", "--worktree", "--", "."],
                None,
                confirm,
            ),
            git_op("Discard untracked files", &["clean", "-fd"], None, confirm),
            git_op(
                "Mixed reset (unstage everything)",
                &["reset", "--quiet"],
                None,
                false,
            ),
            git_op(
                "Hard reset (discard staged and unstaged changes)",
                &["reset", "--hard"],
                None,
                true,
            ),
        ];
        menu.reset_selection();
        menu
    }

    /// LazyGit's `Ctrl+B` in the files window: show only some changes.
    pub fn file_filter(config: Rc<Config>, current: crate::files::FileFilter) -> Self {
        use crate::files::FileFilter;
        let mut menu = Self::new(None, None, config);
        menu.menu.specs = [
            ("Show only staged files", FileFilter::Staged),
            ("Show only unstaged files", FileFilter::Unstaged),
            ("Show only tracked files", FileFilter::Tracked),
            ("Show only untracked files", FileFilter::Untracked),
            ("Show only conflicted files", FileFilter::Conflicted),
            ("Show all files (no filter)", FileFilter::All),
        ]
        .into_iter()
        .filter(|(_, filter)| *filter != current)
        .map(|(label, filter)| special(label, Operation::FilterFiles(filter), None, false))
        .collect();
        menu.reset_selection();
        menu
    }

    /// LazyGit's `a` in the commits window: change the selected commits'
    /// author or add a co-author.
    pub fn author(config: Rc<Config>, target: Option<Item>, commits: Vec<String>) -> Self {
        let mut menu = Self::new(Some(View::Commits), target, config).with_commits(commits);
        menu.menu.specs.retain(|spec| {
            matches!(
                spec.operation,
                Operation::ResetAuthor | Operation::SetAuthor | Operation::AddCoAuthorToCommits
            )
        });
        menu.reset_selection();
        menu
    }

    pub fn commit_message(config: Rc<Config>, has_text: bool) -> Self {
        let mut menu = Self::new(None, None, config);
        menu.menu.specs = vec![
            special(
                "Add co-author",
                Operation::AddCoAuthor,
                Some("Co-author (Name <email>)"),
                false,
            ),
            special(
                "Paste commit message from clipboard",
                Operation::PasteCommitMessage,
                None,
                has_text,
            ),
        ];
        menu.reset_selection();
        menu
    }

    pub fn force_push(destination: String, command: Command, config: Rc<Config>) -> Self {
        let spec = special("Force push with lease", Operation::Push, None, true);
        let mut menu = Self::new(None, None, config);
        menu.menu.specs = vec![spec];
        menu.pending = Some((spec, destination));
        menu.confirming = true;
        menu.force_push = Some(Box::new(command));
        menu
    }

    /// `M` on a branch: merge it into `current` or rebase onto it.
    pub fn merge(target: Item, current: &str, config: Rc<Config>) -> Self {
        let title = format!("Merge {} into {}", target.name, current);
        let mut menu = Self::new(None, Some(target), config);
        menu.menu.specs = MERGE.to_vec();
        menu.title = Some(git::label(&title));
        menu.help = Some(MERGE_HELP);
        menu.reset_selection();
        menu
    }

    /// `X` during a merge: abort it, optionally resetting to `upstream`.
    pub fn abort_merge(upstream: Option<&str>, config: Rc<Config>) -> Self {
        let mut menu = Self::new(None, None, config);
        menu.menu.specs = ABORT_MERGE.to_vec();
        if upstream.is_none() {
            menu.menu.specs.truncate(1);
        }
        menu.title = Some(match upstream {
            Some(upstream) => format!("Merge in progress · upstream {}", git::label(upstream)),
            None => "Merge in progress · no upstream".into(),
        });
        menu.help = Some(ABORT_MERGE_HELP);
        menu.reset_selection();
        menu
    }

    /// `P` on a branch without an upstream: ask where to push it, prefilled
    /// with `remote branch`, then push and set the upstream, like LazyGit.
    pub fn push_set_upstream(suggestion: String, config: Rc<Config>) -> Self {
        let spec = special(
            "Push and set upstream",
            Operation::PushSetUpstream,
            Some("No upstream yet. Push to remote and branch, e.g. origin main"),
            false,
        );
        let mut menu = Self::new(None, None, config);
        menu.menu.specs = vec![spec];
        menu.pending = Some((spec, suggestion));
        menu.standalone = true;
        menu
    }

    pub fn continue_after_conflicts(operation: git::Operation, config: Rc<Config>) -> Option<Self> {
        let (_, label) = operation.continuation()?;
        let spec = special(
            label,
            Operation::ContinueAfterConflicts(operation),
            None,
            true,
        );
        let mut menu = Self::new(None, None, config);
        menu.menu.specs = vec![spec];
        menu.pending = Some((spec, String::new()));
        menu.confirming = true;
        menu.subject = Some("Continue now (Esc to review the staged result first)".into());
        Some(menu)
    }

    pub fn cherry_queue(config: Rc<Config>) -> Self {
        let mut menu = Self::new(None, None, config);
        let spec = special(
            "Cherry-pick queued commits in queue order",
            Operation::CherryQueue,
            None,
            true,
        );
        menu.menu.specs.insert(0, spec);
        menu.pending = Some((spec, String::new()));
        menu.confirming = true;
        menu
    }

    pub fn rebase_from_mark(target: Item, config: Rc<Config>) -> Self {
        let mut menu = Self::new(Some(View::Branches), Some(target), config);
        let spec = special(
            "Rebase current branch onto selection from marked base",
            Operation::RebaseFromMark,
            None,
            true,
        );
        menu.menu.specs.insert(0, spec);
        menu.pending = Some((spec, String::new()));
        menu.confirming = true;
        menu
    }

    pub fn historical(config: Rc<Config>) -> Self {
        let mut menu = Self::new(None, None, config);
        menu.menu.specs = vec![
            special(
                "Apply historical patch to index",
                Operation::ApplyHistorical { reverse: false },
                None,
                true,
            ),
            special(
                "Reverse historical patch in index",
                Operation::ApplyHistorical { reverse: true },
                None,
                true,
            ),
            special(
                "Remove patch from original commit (rewrite history)",
                Operation::RewriteHistorical { split: false },
                None,
                true,
            ),
            special(
                "Split patch into a new commit (rewrite history)",
                Operation::RewriteHistorical { split: true },
                Some("New commit subject"),
                true,
            ),
            special(
                "Move patch out into index (rewrite history)",
                Operation::MovePatchToIndex,
                None,
                true,
            ),
            special(
                "Move patch to another commit (rewrite history)",
                Operation::MovePatchToCommit,
                Some("Target commit (hash or ref, e.g. HEAD~2)"),
                true,
            ),
        ];
        menu.reset_selection();
        menu
    }

    pub fn history_filter(
        target: Option<Item>,
        selected_author: bool,
        active: bool,
        config: Rc<Config>,
    ) -> Self {
        let mut menu = Self::new(None, target, config);
        menu.menu.specs.clear();
        if selected_author {
            menu.menu.specs.push(special(
                "Filter history by selected author",
                Operation::FilterAuthor { selected: true },
                None,
                false,
            ));
        } else if menu.target.is_some() {
            menu.menu.specs.push(special(
                "Filter history by selected path",
                Operation::FilterHistory,
                None,
                false,
            ));
        }
        menu.menu.specs.push(special(
            "Enter path to filter history",
            Operation::FilterHistory,
            Some("Repository-relative path"),
            false,
        ));
        menu.menu.specs.push(special(
            "Enter author to filter history",
            Operation::FilterAuthor { selected: false },
            Some("Author name, email, or Git pattern"),
            false,
        ));
        menu.menu.specs.push(special(
            "Enter text to filter history by message",
            Operation::FilterMessage,
            Some("Text or Git pattern in the message (case ignored)"),
            false,
        ));
        menu.menu.specs.push(special(
            "Enter dates to filter history",
            Operation::FilterDate,
            Some("since..until, since.., or ..until (e.g. 2026-01-01.., 2 weeks ago..)"),
            false,
        ));
        if active {
            menu.menu.specs.push(special(
                "Clear history filter",
                Operation::ClearHistoryFilter,
                None,
                false,
            ));
        }
        menu.reset_selection();
        menu
    }

    pub fn new(view: Option<View>, target: Option<Item>, config: Rc<Config>) -> Self {
        let context = match (view, target.as_ref()) {
            (Some(View::Branches), Some(item)) if item.id.starts_with("refs/heads/") => {
                LOCAL_BRANCH
            }
            (Some(View::Branches | View::RemoteBranches), Some(_)) => REMOTE_BRANCH,
            (Some(View::Commits | View::SubCommits | View::Reflog), Some(_)) => COMMIT,
            (Some(View::Tags), Some(_)) => TAG,
            (Some(View::Stash), Some(_)) => STASH,
            (Some(View::Worktrees), Some(_)) => WORKTREE,
            (Some(View::Remotes), Some(_)) => REMOTE,
            (Some(View::Submodules), Some(_)) => SUBMODULE,
            (Some(View::CommitFiles), Some(_)) => COMMIT_FILE,
            (None, Some(_)) => FILE,
            _ => &[],
        };
        let mut specs: Vec<_> = context.iter().chain(GENERAL).copied().collect();
        if view == Some(View::Branches) && target.as_ref().is_some_and(|item| item.head) {
            specs.push(special(
                "Move unpushed commits to a new stacked branch",
                Operation::SplitStack,
                Some("New branch name"),
                true,
            ));
        }
        if view == Some(View::Commits) && target.is_some() {
            specs.insert(
                0,
                special(
                    "Drop selected commits (rewrite history)",
                    Operation::DropCommits,
                    None,
                    true,
                ),
            );
        }
        if view == Some(View::Stash) && config.skip_stash_warning {
            // `gui.skipStashWarning`: apply and pop without asking.
            for spec in &mut specs {
                if let Operation::Git(["stash", "apply" | "pop", ..]) = spec.operation {
                    spec.confirm = false;
                }
            }
        }
        if view == Some(View::Stash) && target.is_some() {
            specs.push(special(
                "Rename stash",
                Operation::RenameStash,
                Some("New stash message"),
                true,
            ));
        }
        if target.is_some() {
            specs.push(special(
                "Copy selection to clipboard",
                Operation::Copy,
                None,
                false,
            ));
        }
        specs.extend(
            config
                .custom_commands
                .iter()
                .enumerate()
                .filter(|(index, command)| {
                    !command.grouped && config.custom_matches(*index, view, target.as_ref())
                })
                .map(|(index, command)| {
                    special(
                        "Run configured command",
                        Operation::Custom(index),
                        None,
                        command.imported.is_none(),
                    )
                }),
        );
        let mut nav = Navigation::default();
        nav.select(0, specs.len());
        Self {
            target,
            commits: Vec::new(),
            config,
            menu: Menu {
                specs,
                nav,
                search: None,
            },
            pending: None,
            confirming: false,
            force_push: None,
            standalone: false,
            title: None,
            help: None,
            showing_help: false,
            popup: Rect::default(),
            authors: None,
            suggestion: 0,
            confirm_opened: None,
            warning: None,
            subject: None,
        }
    }

    /// `D` on a branch: delete it on its remote, or the local branch and
    /// the remote one. The caller has refused protected branches.
    pub fn delete_remote_branch(
        config: Rc<Config>,
        target: Item,
        remote: &str,
        branch: &str,
        local: bool,
    ) -> Self {
        let mut menu = Self::new(None, Some(target), config);
        menu.title = Some(format!("Delete {remote}/{branch}"));
        menu.menu.specs = vec![special(
            "Delete remote branch",
            Operation::DeleteRemoteBranch { local: false },
            None,
            true,
        )];
        if local {
            menu.menu.specs.push(special(
                "Delete local and remote branch",
                Operation::DeleteRemoteBranch { local: true },
                None,
                true,
            ));
        }
        menu.subject = Some(format!("{remote}/{branch}"));
        menu.warning = Some(format!(
            "This deletes the branch {branch} on {remote} for everyone who uses it. \
             Open pull requests from it close. yaan can't undo it."
        ));
        menu.reset_selection();
        menu
    }

    /// Whether a destructive confirmation is still in its delay, so y and
    /// Enter do nothing yet (and the loop should redraw its countdown).
    pub fn locked(&self) -> bool {
        self.remaining_lock().is_some()
    }

    fn remaining_lock(&self) -> Option<Duration> {
        let (spec, _) = self.pending.as_ref()?;
        if !self.confirming || !spec.operation.destructive() {
            return None;
        }
        let elapsed = self.confirm_opened?.elapsed();
        DESTRUCTIVE_DELAY
            .checked_sub(elapsed)
            .filter(|left| !left.is_zero())
    }

    /// Start the delay when a confirmation opens; forget it when it closes.
    fn sync_confirm_clock(&mut self) {
        if !self.confirming {
            self.confirm_opened = None;
        } else if self.confirm_opened.is_none() {
            self.confirm_opened = Some(Instant::now());
        }
    }

    pub fn with_commits(mut self, commits: Vec<String>) -> Self {
        self.commits = commits;
        self
    }

    fn filtered(&self) -> impl Iterator<Item = Spec> + '_ {
        let search = self
            .menu
            .search
            .as_deref()
            .unwrap_or_default()
            .to_lowercase();
        self.menu.specs.iter().copied().filter(move |spec| {
            self.config
                .filter_mode
                .score(self.label(*spec), &search)
                .is_some()
        })
    }

    fn label(&self, spec: Spec) -> &str {
        match spec.operation {
            Operation::Custom(index) => &self.config.custom_commands[index].name,
            _ => spec.label,
        }
    }

    /// Whether a prompt for an author is open and its suggestions are not
    /// loaded yet.
    pub fn wants_authors(&self) -> bool {
        self.authors.is_none() && !self.confirming && self.author_prompt()
    }

    pub fn set_authors(&mut self, authors: Vec<String>) {
        self.authors = Some(authors);
    }

    fn author_prompt(&self) -> bool {
        self.pending.as_ref().is_some_and(|(spec, _)| {
            matches!(
                spec.operation,
                Operation::SetAuthor
                    | Operation::AddCoAuthor
                    | Operation::AddCoAuthorToCommits
                    | Operation::FilterAuthor { selected: false }
            )
        })
    }

    /// Authors matching what has been typed, best first.
    fn suggestions(&self) -> Vec<&str> {
        let (Some(authors), Some((_, value))) = (&self.authors, &self.pending) else {
            return Vec::new();
        };
        if !self.author_prompt() {
            return Vec::new();
        }
        self.config
            .filter_mode
            .filter(authors.iter().map(String::as_str).enumerate(), value.trim())
            .into_iter()
            .take(6)
            .map(|index| authors[index].as_str())
            .filter(|author| *author != value.trim())
            .collect()
    }

    pub fn editing(&self) -> bool {
        !self.confirming && (self.pending.is_some() || self.menu.search.is_some())
    }

    /// A repository-wide action run straight from a key, such as LazyGit's
    /// `p` (pull) and `P` (push), without opening the menu.
    pub fn shortcut(label: &str) -> Option<Request> {
        let spec = GENERAL.iter().find(|spec| spec.label == label)?;
        Some(Request {
            operation: spec.operation,
            label: spec.label.to_owned(),
            target: None,
            value: String::new(),
            commits: Vec::new(),
        })
    }

    /// Choose a menu item by label, as if it were selected and Enter
    /// pressed: it prompts or asks for confirmation when the item does.
    /// Returns `None` when the item is not available here.
    pub fn choose(&mut self, label: &str) -> Option<Action> {
        let action = self.choose_spec(label);
        self.sync_confirm_clock();
        action
    }

    fn choose_spec(&mut self, label: &str) -> Option<Action> {
        let spec = self
            .menu
            .specs
            .iter()
            .copied()
            .find(|spec| self.label(*spec) == label)?;
        if spec.input.is_some() || spec.confirm {
            self.pending = Some((spec, String::new()));
            self.confirming = spec.input.is_none();
            Some(Action::Stay)
        } else {
            Some(self.request(spec, String::new()))
        }
    }

    fn request(&mut self, spec: Spec, value: String) -> Action {
        Action::Run(Box::new(Request {
            operation: spec.operation,
            label: self.label(spec).to_owned(),
            target: self.target.clone(),
            value,
            commits: self.commits.clone(),
        }))
    }

    pub fn paste(&mut self, text: &str) {
        if self.confirming {
            return;
        }
        if let Some((_, value)) = &mut self.pending {
            crate::append_paste(value, text);
        } else if let Some(search) = &mut self.menu.search {
            crate::append_paste(search, text);
            self.reset_selection();
        }
    }

    fn reset_selection(&mut self) {
        let count = self.filtered().count();
        self.menu.nav.select(0, count);
    }

    pub fn handle(&mut self, key: KeyEvent) -> Action {
        let action = self.handle_key(key);
        self.sync_confirm_clock();
        action
    }

    fn handle_key(&mut self, key: KeyEvent) -> Action {
        if self.confirming {
            if matches!(key.code, KeyCode::Esc) || typed_character(key) == Some('n') {
                if self.force_push.is_some()
                    || self.pending.as_ref().is_some_and(|(spec, _)| {
                        matches!(
                            spec.operation,
                            Operation::ContinueAfterConflicts(_)
                                | Operation::PasteCommitMessage
                                | Operation::StageAllAndCommit { .. }
                                | Operation::Quit
                        )
                    })
                {
                    return Action::Close;
                }
                self.confirming = false;
                self.pending = None;
            } else if (typed_character(key) == Some('y') || key.code == KeyCode::Enter)
                && !self.locked()
                && let Some((spec, value)) = self.pending.take()
            {
                if let Some(command) = self.force_push.take() {
                    return Action::ForcePush(command);
                }
                return self.request(spec, value);
            }
            return Action::Stay;
        }
        let suggestions: Vec<String> = self.suggestions().into_iter().map(str::to_owned).collect();
        if !suggestions.is_empty() {
            match key.code {
                KeyCode::Down => {
                    self.suggestion = (self.suggestion + 1) % suggestions.len();
                    return Action::Stay;
                }
                KeyCode::Up => {
                    self.suggestion = (self.suggestion + suggestions.len() - 1) % suggestions.len();
                    return Action::Stay;
                }
                KeyCode::Tab => {
                    let choice = suggestions[self.suggestion.min(suggestions.len() - 1)].clone();
                    if let Some((_, value)) = &mut self.pending {
                        *value = choice;
                    }
                    self.suggestion = 0;
                    return Action::Stay;
                }
                _ => {}
            }
        }
        if let Some((spec, value)) = &mut self.pending {
            if matches!(key.code, KeyCode::Backspace | KeyCode::Char(_)) {
                self.suggestion = 0;
            }
            match key.code {
                KeyCode::Esc if self.standalone => return Action::Close,
                KeyCode::Esc => self.pending = None,
                KeyCode::Enter if !value.trim().is_empty() => {
                    if spec.confirm {
                        self.confirming = true;
                    } else {
                        let (spec, value) = (*spec, std::mem::take(value));
                        return self.request(spec, value);
                    }
                }
                KeyCode::Backspace => {
                    value.pop();
                }
                _ => {
                    if let Some(ch) = typed_character(key) {
                        value.push(ch);
                    }
                }
            }
            return Action::Stay;
        }
        let count = self.filtered().count();
        if key.code == KeyCode::Enter {
            let spec = self
                .filtered()
                .nth(self.menu.nav.state.selected().unwrap_or_default());
            if let Some(spec) = spec {
                if spec.input.is_some() || spec.confirm {
                    let value = if matches!(spec.operation, Operation::SplitStack) {
                        self.config.branch_prefix.clone()
                    } else {
                        String::new()
                    };
                    self.pending = Some((spec, value));
                    self.confirming = spec.input.is_none();
                } else {
                    return self.request(spec, String::new());
                }
            }
        } else if let Some(search) = &mut self.menu.search {
            match key.code {
                KeyCode::Esc => self.menu.search = None,
                KeyCode::Up | KeyCode::Down => {
                    self.menu.nav.handle(key, count);
                    return Action::Stay;
                }
                KeyCode::Backspace => {
                    search.pop();
                }
                _ => {
                    if let Some(ch) = typed_character(key) {
                        search.push(ch);
                    }
                }
            }
            self.reset_selection();
        } else if self.showing_help {
            // Any key closes the explanations and returns to the menu.
            self.showing_help = false;
        } else if typed_character(key) == Some('?') && self.help.is_some() {
            self.showing_help = true;
        } else if key.code == KeyCode::Esc || typed_character(key) == Some('q') {
            return Action::Close;
        } else if typed_character(key) == Some('/') {
            self.menu.search = Some(String::new());
        } else {
            self.menu.nav.handle(key, count);
        }
        Action::Stay
    }

    /// A mouse event on the popup. In the menu the wheel moves, a click
    /// selects, and clicking the selection chooses it; a click outside a
    /// menu, prompt, or confirmation cancels it. Returns the key to handle.
    pub fn mouse(&mut self, event: crossterm::event::MouseEvent) -> Option<KeyEvent> {
        let key = |code| KeyEvent::new(code, crossterm::event::KeyModifiers::NONE);
        if self.pending.is_some() {
            let click = matches!(
                event.kind,
                crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left)
            );
            let inside = self.popup.contains(ratatui::layout::Position {
                x: event.column,
                y: event.row,
            });
            return (click && !inside).then(|| key(KeyCode::Esc));
        }
        let count = self.filtered().count();
        match crate::list_mouse(&mut self.menu.nav, self.popup, count, event) {
            crate::ListMouse::Chosen => Some(key(KeyCode::Enter)),
            crate::ListMouse::Outside => Some(key(KeyCode::Esc)),
            _ => None,
        }
    }

    /// Draw the menu, or its prompt or confirmation, as a centered popup
    /// over the current view, like LazyGit.
    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let theme = crate::theme::get();
        let mut border = theme.active_border;
        let lock = self.remaining_lock();
        if let Some((spec, value)) = &self.pending {
            let label = self.label(*spec).to_owned();
            let context = self
                .subject
                .as_deref()
                .or(self.target.as_ref().map(|item| item.name.as_str()))
                .unwrap_or_default();
            let destructive = self.confirming && spec.operation.destructive();
            let red = Style::new().fg(Color::Red).add_modifier(Modifier::BOLD);
            if destructive {
                border = red;
            }
            let countdown;
            let (body, keys) = if self.confirming {
                // The title already names the action: the body names what
                // it acts on.
                let subject = if context.is_empty() {
                    "Are you sure?".to_owned()
                } else {
                    format!("{}?", git::label(context))
                };
                let mut body = vec![Line::styled(
                    subject,
                    if destructive {
                        red
                    } else {
                        Style::new().add_modifier(Modifier::BOLD)
                    },
                )];
                if let Some(warning) = self.warning.as_deref().filter(|_| destructive) {
                    body.push(Line::default());
                    body.push(Line::styled(warning.to_owned(), Color::Red));
                }
                if !value.is_empty() {
                    body.push(Line::styled(git::label(value), Color::Cyan));
                }
                let keys = match lock {
                    Some(left) => {
                        countdown = format!(
                            " read this first · y/Enter in {:.1}s · Esc cancel ",
                            left.as_secs_f32()
                        );
                        countdown.as_str()
                    }
                    None => " y confirm · Enter confirm · Esc cancel ",
                };
                (body, keys)
            } else {
                let mut body = vec![
                    Line::styled(spec.input.unwrap_or_default().to_owned(), Color::DarkGray),
                    Line::from(format!("{}▏", git::label(value))),
                ];
                let suggestions = self.suggestions();
                if !suggestions.is_empty() {
                    body.push(Line::default());
                    for (index, author) in suggestions.iter().enumerate() {
                        let style = if index == self.suggestion.min(suggestions.len() - 1) {
                            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
                        } else {
                            Style::new().fg(Color::DarkGray)
                        };
                        body.push(Line::styled(format!("  {}", git::label(author)), style));
                    }
                }
                let keys = if suggestions.is_empty() {
                    " Enter continue · Esc cancel "
                } else {
                    " Enter continue · Tab complete · ↑/↓ suggestion · Esc cancel "
                };
                (body, keys)
            };
            // Room for the warning to wrap over a few lines.
            // As tall as the wrapped text, inside borders and padding.
            let inner = usize::from(centered(area, 72, 1).width.saturating_sub(4)).max(1);
            let rows: usize = body
                .iter()
                .map(|line| line.width().div_ceil(inner).max(1))
                .sum();
            let popup = centered(
                area,
                72,
                u16::try_from(rows).unwrap_or(u16::MAX).saturating_add(2),
            );
            self.popup = popup;
            frame.render_widget(Clear, popup);
            let (title, footer) = if destructive {
                (red, Style::new().fg(Color::Red))
            } else {
                (
                    Style::new().add_modifier(Modifier::BOLD),
                    Style::new().fg(Color::DarkGray),
                )
            };
            frame.render_widget(
                Paragraph::new(body)
                    .wrap(ratatui::widgets::Wrap { trim: false })
                    .block(
                        Block::bordered()
                            .border_type(BorderType::Rounded)
                            .border_style(border)
                            .title(Line::styled(format!(" {label} "), title))
                            .title_bottom(Line::styled(keys, footer))
                            .padding(ratatui::widgets::Padding::horizontal(1)),
                    ),
                popup,
            );
            return;
        }
        if let (true, Some(help)) = (self.showing_help, self.help) {
            let mut body = Vec::new();
            for (index, (label, text)) in help.iter().enumerate() {
                if index > 0 {
                    body.push(Line::default());
                }
                body.push(Line::styled(
                    *label,
                    Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                ));
                body.push(Line::from(*text));
            }
            let popup = centered(area, 80, area.height.saturating_sub(4).max(10));
            self.popup = popup;
            frame.render_widget(Clear, popup);
            frame.render_widget(
                Paragraph::new(body)
                    .wrap(ratatui::widgets::Wrap { trim: false })
                    .block(
                        Block::bordered()
                            .border_type(BorderType::Rounded)
                            .border_style(border)
                            .title(Line::styled(" What each choice does ", Modifier::BOLD))
                            .title_bottom(Line::styled(" any key back ", Color::DarkGray))
                            .padding(ratatui::widgets::Padding::horizontal(1)),
                    ),
                popup,
            );
            return;
        }
        let items: Vec<_> = self
            .filtered()
            .map(|spec| ListItem::new(self.label(spec).to_owned()))
            .collect();
        let name = self.title.as_deref().unwrap_or("Git actions");
        let title = self.menu.search.as_ref().map_or_else(
            || format!("{name} · / filter"),
            |text| format!("{name} · /{text}"),
        );
        let height = u16::try_from(items.len())
            .unwrap_or(u16::MAX)
            .saturating_add(2);
        let popup = centered(area, 80, height.max(5));
        self.popup = popup;
        let list = List::new(items)
            .block(
                Block::bordered()
                    .border_type(BorderType::Rounded)
                    .border_style(border)
                    .title(title)
                    .title_bottom(Line::styled(
                        if self.help.is_some() {
                            " j/k move · Enter choose · ? explain · Esc back "
                        } else {
                            " j/k move · Enter choose · Esc back "
                        },
                        Color::DarkGray,
                    )),
            )
            .highlight_symbol("› ")
            .highlight_style(theme.selected_line);
        frame.render_widget(Clear, popup);
        self.menu.nav.set_page(popup.height);
        frame.render_stateful_widget(list, popup, &mut self.menu.nav.state);
    }
}

impl Request {
    pub fn args(&self, tokens: &[&str]) -> std::io::Result<Vec<String>> {
        let value = self.value.trim();
        let (word, rest) = value
            .split_once(char::is_whitespace)
            .map_or(("", ""), |(word, rest)| (word, rest.trim()));
        tokens
            .iter()
            .map(|token| {
                Ok(match *token {
                    "$name" => self
                        .target
                        .as_ref()
                        .map(|item| item.name.as_str())
                        .ok_or_else(|| std::io::Error::other("Select an item first"))?,
                    "$ref" => self
                        .target
                        .as_ref()
                        .map(|item| item.id.as_str())
                        .ok_or_else(|| std::io::Error::other("Select an item first"))?,
                    "$revision" => self
                        .target
                        .as_ref()
                        .and_then(|item| item.revision.as_deref())
                        .ok_or_else(|| std::io::Error::other("No revision was selected"))?,
                    "$value" => value,
                    "$word" if !word.is_empty() && !rest.is_empty() => word,
                    "$rest" if !word.is_empty() && !rest.is_empty() => rest,
                    "$word" | "$rest" => {
                        return Err(std::io::Error::other(
                            "Enter both values separated by a space",
                        ));
                    }
                    token => token,
                }
                .to_owned())
            })
            .collect()
    }
}

/// A rectangle of at most `width` by `height`, centered in `area`.
pub fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width
        .min(area.width.saturating_sub(4))
        .max(area.width.min(20));
    let height = height.min(area.height);
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 3,
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The remote-delete confirmation ignores y and Enter for
    /// `DESTRUCTIVE_DELAY`, then runs; ordinary confirmations never wait.
    #[test]
    fn remote_delete_waits_before_it_can_be_confirmed() {
        let key = |code| KeyEvent::from(code);
        let target = Item::file(std::path::Path::new("feature")).unwrap();
        let mut menu = Actions::delete_remote_branch(
            Rc::new(Config::default()),
            target.clone(),
            "origin",
            "feature",
            true,
        );
        assert_eq!(menu.menu.specs.len(), 2);
        assert!(matches!(menu.handle(key(KeyCode::Enter)), Action::Stay));
        assert!(menu.confirming && menu.locked());
        for code in [KeyCode::Enter, KeyCode::Char('y')] {
            assert!(matches!(menu.handle(key(code)), Action::Stay));
            assert!(menu.pending.is_some(), "a locked confirmation stays open");
        }
        menu.confirm_opened = Some(Instant::now() - DESTRUCTIVE_DELAY);
        assert!(!menu.locked());
        let Action::Run(request) = menu.handle(key(KeyCode::Char('y'))) else {
            panic!("the confirmation runs once the delay is over");
        };
        assert!(matches!(
            request.operation,
            Operation::DeleteRemoteBranch { local: false }
        ));
        // Esc during the delay still cancels.
        let mut menu = Actions::delete_remote_branch(
            Rc::new(Config::default()),
            target.clone(),
            "origin",
            "feature",
            false,
        );
        assert_eq!(menu.menu.specs.len(), 1);
        menu.handle(key(KeyCode::Enter));
        menu.handle(key(KeyCode::Esc));
        assert!(menu.pending.is_none());
        // A local delete confirms at once.
        let mut menu = Actions::delete_branch(Rc::new(Config::default()), target);
        menu.handle(key(KeyCode::Enter));
        assert!(!menu.locked());
        assert!(matches!(
            menu.handle(key(KeyCode::Char('y'))),
            Action::Run(_)
        ));
    }

    /// `?` in the `M` menu explains every choice it offers.
    #[test]
    fn every_merge_choice_is_explained() {
        for (help, specs) in [(MERGE_HELP, MERGE), (ABORT_MERGE_HELP, ABORT_MERGE)] {
            let explained: Vec<_> = help.iter().map(|(label, _)| *label).collect();
            let offered: Vec<_> = specs.iter().map(|spec| spec.label).collect();
            assert_eq!(explained, offered);
        }
    }

    /// A remote branch is deleted only by `D` (`DeleteRemoteBranch`), which
    /// refuses protected branches and confirms in red with a delay: no
    /// plain Git action may delete a branch on a remote (`git push
    /// --delete`, `-d`, or a `:branch` refspec).
    #[test]
    fn no_action_deletes_a_remote_branch() {
        let tables = [
            GENERAL,
            MERGE,
            ABORT_MERGE,
            LOCAL_BRANCH,
            REMOTE_BRANCH,
            COMMIT,
            TAG,
            STASH,
            WORKTREE,
            REMOTE,
            FILE,
            SUBMODULE,
            COMMIT_FILE,
        ];
        for spec in tables.into_iter().flatten() {
            let Operation::Git(args) = spec.operation else {
                continue;
            };
            if args.first() == Some(&"push") {
                assert!(
                    !args
                        .iter()
                        .any(|arg| matches!(*arg, "--delete" | "-d") || arg.starts_with(':')),
                    "{} would delete a remote branch",
                    spec.label
                );
            }
            if args.first() == Some(&"branch") {
                assert!(
                    !args.iter().any(|arg| matches!(*arg, "-r" | "--remotes")),
                    "{} would act on remote-tracking branches",
                    spec.label
                );
            }
        }
    }
}
