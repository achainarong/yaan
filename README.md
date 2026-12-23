# yaan

`yaan` is a Rust terminal Git client with a multi-repository workspace
dashboard. It uses system Git. `fzf` and LazyGit are optional external tools,
and the native views do not depend on them.

Build with Rust 1.88+ and install to `~/.local/bin`:

```sh
make install
```

`make` builds `target/release/yaan`. Override `PREFIX` or `BINDIR` to install
elsewhere. `yaan completion zsh` and `yaan completion bash` print shell
completion scripts.

```sh
yaan                       # Open the current Git worktree
yaan ~/Projects            # Find repositories in a workspace (opens it if only one)
yaan --recursive=4 ~/Code   # Scan through depth 4 (counting the .git entry)
yaan --overview --dirty    # Start on the dashboard with the dirty filter
yaan --panel commits       # Go straight to the commit graph
yaan --filter src          # Filter history to a path
```

## Workspace

A directory that holds exactly one repository opens that repository
directly; pass `--overview` (or `--dirty`) to see the workspace anyway.

The **workspace** starts in normal mode: `j`/`k` or ↑/↓ select a repository,
`gg`/`G` jump, Enter opens it, and `q` quits. Press `/` (or `i`) to search.
While searching, type to filter, move with ↑/↓, Ctrl+N/P, or Ctrl+J/K, and
clear the query with Ctrl+W. Enter or Esc returns to normal mode with the
filter kept, so `j`/`k` move through the matches; Esc in normal mode clears
the filter. Page Up/Down scrolls the selected repo preview.

Press `l`, →, or Tab to move into the preview: it lists the repository's
changed files as if it were open, with the selected file's diff below. `j`/`k`
pick a file, `J`/`K` or Page Up/Down scroll the diff, `+`/`_` make the
diff bigger or smaller (as in a repository), and `h`, ←, or Tab go back to the list. The changes stay on
the right while you move through the list, following the selected repository,
until Esc closes them. Enter opens the repository. Clicking the preview
focuses it; the wheel scrolls it.

The workspace never waits for Git: previews load on a background thread
(the last one read shows at once, then refreshes), and the periodic,
focus, and return-from-repository rescans run in the background too.
Leaving a repository with Esc shows the workspace immediately; that
repository's row updates first, then the rest.

Ctrl+W switches windows as in Vim, in the workspace and in a repository:
`Ctrl+W l` focuses the main view on the right (a file's diff viewer in the
files window), `Ctrl+W h` the list, `Ctrl+W j`/`k` the next or previous
window, `Ctrl+W w` (or `Ctrl+W Ctrl+W`) and `Ctrl+W W` cycle through every
list and main view, and `Ctrl+W p` returns to the other one. In the overview,
Tab and Shift+Tab do the same as `Ctrl+W w` and `Ctrl+W W`; in a full-screen
list (a zoomed window, a commit's files) they switch between its list and main
view, and at full size (`+` twice) they keep focus on the main view. In the
workspace, `Ctrl+W c` closes the changes view. While typing a search, Ctrl+W
still clears the query.

| Key | Action |
|---|---|
| Ctrl+D / Ctrl+R | Toggle dirty filtering / rescan |
| `c` | Only repositories with conflicts or a stopped merge/rebase |
| Ctrl+E / Ctrl+G / Ctrl+O | Launch editor / open remote / open a shell |
| Ctrl+T | Open in `tea` or tmux; `--session` makes this the default action |
| Ctrl+U | Fetch and prune across the scan scope |
| Ctrl+S | Confirm workspace sync |
| Ctrl+B | Confirm main branch sync: fast-forward `main`/`master` from `origin` in every repository; where it is checked out, local changes (untracked files too) are stashed and restored |

Repositories with a merge, rebase, cherry-pick, or revert stopped midway, or
with conflicted files, sort first and show in red (`MERGING !3`); the header
counts them. Opening one selects its first conflicted file.

Batch operations include repos hidden by the search or dirty filter. Sync
fast-forwards clean behind-only branches, pushes ahead-only branches to their
upstream without force, skips divergent branches, and reports each result.

### Identity profiles

The profiles view switches repositories between Git identities, such as a work and a personal account, each with
its own SSH key. Alt+P (Option+P on macOS) opens it from any screen, and `yaan profiles` (or `yaan --profiles`)
starts yaan in it. Esc returns to the screen it was opened from; opened from a repository, that repository is
selected.

It lists every repository in your home folder, up to 8 folders deep. The search runs in the background on several
threads and skips what holds no repositories of yours but many files: caches, package and plugin stores, toolchains
and build output (`node_modules`, `target`, `.cache`, `.cargo`, `.npm`, `.nvm`, `.rustup`, …), `~/Library` and
`~/Applications` on macOS, `~/snap`, Flatpak's `~/.var` and Conda installs on Linux, `~/.local/share`, app bundles,
and other filesystems mounted inside your home folder, such as network shares, sshfs and cloud drives. yaan
remembers the repositories it found (`knownRepos` in its state file), so the list shows at once the next time while
the search runs again. Ctrl+R searches again; the periodic refresh only rereads the listed repositories.

Repositories inside another repository, such as plugins a project checks out into an ignored folder, are hidden;
the status line counts them and `N` shows them. Those you put in a group always show. Linked worktrees (`git worktree
add`) are not listed: they share the local configuration of their main repository, which is listed.

The left pane lists your profiles. `n` creates one, `e` or Enter edits the selected one, and `d` deletes it. The form
asks for a profile name, then `user.name`, `user.email`, an SSH key file (Ctrl+O lists the keys in `~/.ssh`), an
optional signing key, and an optional complete SSH command that replaces the one built from the key. A profile needs
a name and at least one setting, and its key file must exist.

The right pane lists the repositories with the identity Git uses in each: the profile applied
(marked `edited` when a setting changed since, `gone` when the profile was deleted), the email, the SSH key and the
name. A value from outside the repository shows its level, such as `(global)`. Enter picks a profile for the
selected repository; in the picker, `a` then `y` applies it to every repository the list shows, so search first to
pick a group. `None` removes the identity again, so the global settings apply.

Space marks repositories (`●`); Enter then sets one profile in all marked ones, and Esc unmarks them.
`+` gives the repositories more room: the profiles pane gets narrower, then hidden; `_` brings it back.

Groups keep repositories that belong together, such as all repositories of one project. `g` puts the marked repositories
(or the selected one) in a group, an existing one or a new one; a repository is in one group at most. In the workspace,
`a` puts every listed repository in a group, after you confirm it. The right pane shows each group as a header row with
its members below, then the repositories in no group. Enter on a group's header sets the group's profile in every
member. A member you set to another profile is an exception: it keeps its own profile when the group's profile changes,
and shows `*` after its profile (a member that differs from its group without being an exception shows `≠`). Setting it
back to the group's profile ends the exception. `z` folds a group, or "No group", to its header row and unfolds it again
(a search shows the matching repositories of folded groups); `-` folds every group and `=` unfolds them all. On a
header, Space marks all members, `r` renames the group and `d` deletes it; `x` takes the marked repositories (or the
selected one) out of their group. Repositories keep their settings when they leave a group or the group is deleted.

`o` opens a group as a workspace: the workspace screen with only the group's repositories, wherever they are, so
fetch, sync and the other workspace keys work on the group. `yaan --group <name>` starts yaan in it (the name
ignores case).

Groups are listed in the order of `groups.yml`. Ctrl+J and Ctrl+K move the selected group (or the selected
repository's group) down and up, and the new order is saved.

Profiles are saved in `profiles.yml` in yaan's config directory (`~/.config/yaan/profiles.yml`):

```yaml
work:
  name: Example User
  email: user@work.example
  sshKey: ~/.ssh/id_ed25519_work
personal:
  email: user@personal.example
  sshKey: ~/.ssh/id_ed25519_personal
```

Groups are saved next to it in `groups.yml`, with paths in your home folder written as `~/…`:

```yaml
project-x:
  profile: work
  repos:
  - ~/code/project-x-api
  - ~/code/project-x-web
  exceptions:
    ~/code/project-x-web: personal
```

You can edit both files by hand; Ctrl+R in the view reloads them. If one cannot be read, the view shows why and saves
nothing to it until it is fixed, so your file is never overwritten.

Applying a profile runs `git config --local`: it sets `user.name`, `user.email`, `user.signingkey`, and
`core.sshCommand` (`ssh -i <key> -o IdentitiesOnly=yes`), unsets those the profile leaves out, and records the
profile name as `yaan.profile`. These settings live in `.git/config`, which Git never commits or pushes; every
worktree of the repository shares them. The global Git configuration is never changed. Editing a profile does not
change repositories that use it until you apply it again. Profiles do not rewrite the author of existing commits,
and environment variables such as `GIT_SSH_COMMAND` still take precedence over them.

## Repository

The repository opens on a LazyGit-style overview. The left column stacks
five windows: **[1] status**, **[2] changed files**, **[3] branches**, **[4]
recent commits**, and **[5] stash**. The focused window grows and the right pane
previews its selection. ←/→ move between windows, Alt+1–5 jump to
one, and `[`/`]` (or the window's Alt+number again) cycle its tabs: branches,
remotes, and tags, or commits and the reflog. `j`/`k` move inside the focused
window, Enter opens the selection's child list (a commit or stash's files, a
branch's commits, a remote's branches), and Esc goes back to the overview.
`+` makes the diff or preview on the right bigger (normal → half → full)
and `_` makes it smaller again, the same in every view. At half size the
list keeps its keys; at full size the list is hidden and you read the diff:
`j`/`k` scroll it, `g`/`G` go to its top or bottom, and
`]`/`[` show the next or previous file (or commit, branch, stash). The title bar shows `⤢ half` or `⤢ full` while it is larger,
and Esc returns to the normal size before it does anything else.
The title bar also shows the views stacked over the overview (`› Branches ›
Commit graph`), and the footer ends with where Esc goes.

The status window shows the branch, its ahead/behind counts, and any
operation in progress (with the rebase step, such as `rebase 2/5`). Focused,
its right pane shows the repository summary; `a` cycles through the
`git.allBranchesLogCmds` graphs, Enter lists recent repositories to switch
to, and `e`/`o` edit or open the config file. yaan remembers the last
window and tabs per repository, the file tree setting, shell history, and
diff options in `$XDG_STATE_HOME/yaan/state.yml` (or `YAAN_STATE_FILE`).

The branches window has a **Local** tab with your branches, one tab per
remote (such as **origin**) with that remote's branches, then **Remotes** and
**Tags**. Space checks out the selected branch; on a commit, reflog entry, or
tag it checks out a detached HEAD after you confirm. In the stash window,
Space applies the selected stash, `g` pops it, `d` drops it (after
confirming), and `s` creates a new stash including untracked files.

On macOS, Alt+1–5 also works when Option types characters instead of acting
as Alt: the US layout's `¡ ™ £ ¢ ∞` and the German layout's `¡ “ ¶ ¢` jump to
windows 1–4 (German Option+5 is `[`). `J`/`K`, Ctrl+D/U, and Page Up/Down scroll the right
pane.

The mouse works as in LazyGit: click a window or the window bar to focus it,
click a row to select it, click the selected row to open it, right-click
anything to open its actions menu (everything you can do with it, each with
its key, so you can work without knowing the keys), and use the
wheel over a list or the right pane to scroll. Click a tab name in a
window's title (`Local · origin · Remotes · Tags`) to show that tab, and
drag the border between the list and the right pane to resize them (for
this session; `gui.sidePanelWidth` sets the starting width). Drag over lines
of a diff or of Details to copy them: they light up and go to the clipboard
when you let go, with the `+`/`-` column dropped inside hunks so code pastes
as code (dragging past the top or bottom scrolls). Copying uses
`copyToClipboardCmd` if set, else `pbcopy`, `wl-copy`, or `xclip`, and
without those asks the terminal to copy (OSC 52, which works over SSH). Set `gui.mouseEvents: false`
(or `mouse_events = false` in native config) to keep the terminal's own text
selection.

Lists take Vim counts everywhere: `12j` and `12k` move twelve rows, and
`12G` or `12gg` go to row 12. Plain digits are always counts, which is why
window jumps use Alt. As in LazyGit, `,`/`.` page up and down and `<`/`>`
(or Home/End) jump to the top and bottom. Popups and menus take the mouse
too: the wheel moves, a click selects, a click on the selected row chooses
it, and a click outside closes the popup.

In the files window, use `j`/`k` or ↑/↓ to select a changed file, `gg`/`G`
to jump; Enter opens line staging, where Tab switches between unstaged and
staged patches. `/` searches
the diff on the right: type a keyword and press Enter to jump to the first
match (matches are highlighted), `n`/`N` go to the next or previous match and
wrap around, and Esc clears the search. `d` discards the selected file, every
file under a selected directory, or a `v` range, then asks to confirm. The menu
offers only the choices that differ for the selection: untracked files can
only be deleted (**Delete untracked file**), changes on one side only have one
**Discard changes**, and a selection with both staged and unstaged changes
offers **Discard staged and unstaged changes** (unstages, restores tracked
files from HEAD, deletes new and untracked files) or **Discard unstaged changes
only** (keeps what is staged). `D`
offers LazyGit's reset options: nuke the working tree, discard unstaged
changes or untracked files, or a mixed or hard reset. `a` stages every file,
or unstages everything when it is all staged. Ctrl+B shows only staged,
unstaged, tracked, untracked, or conflicted files; Esc clears the filter.
`c` with nothing staged asks to stage everything first
(`gui.skipNoStagedFilesWarning: true` skips the question). `B` opens blame.

In the branches, commits, and stash windows (and their full-screen panels),
Tab moves focus into the right pane: `j`/`k` and `J`/`K` scroll (with Vim
counts: `12j`, `5J`, `40G`), `/` searches
with `n`/`N`, and Esc returns to the list. In the overview Tab works like
`Ctrl+W w`: list, then its right pane, then the next window's list; in a
full-screen list it only switches between the list and its right pane. In the files window the
right pane is the diff viewer: `j`/`k` scroll it, `]`/`[` show the next or
previous file, Enter opens line staging, and Esc returns to the list; Shift+Tab goes backward like `Ctrl+W W`. The actions menu, its
prompts, and confirmations open as centered popups over the current view;
`y` or Enter confirms. `s` and `u`
stage and unstage the file; `c` commits the staged changes. `e` opens the
selected file in the editor, and `O` opens its diff in the configured pager.
As in LazyGit, `p` pulls and `P` pushes the current branch from any window
(`P` offers a force push with lease when the branch has diverged). Both run
in the background: the title bar and footer show an animated `⠹ Pushing main..`
while Git works, and Ctrl+C cancels. Credential prompts are disabled there, so
use an SSH agent or a credential helper.

- **File tree and ranges:** Changed files are grouped in a directory tree,
  as in LazyGit; press backtick (`` ` ``) to switch to a flat list and back.
  Space on a directory stages or unstages everything beneath it. Enter
  toggles the selected directory; `-` and `=` collapse
  or expand the whole tree. Press `v` and move with `j`/`k` to select a range;
  press `v` again or Esc to clear it. Space stages the unstaged files in the
  selection, or unstages it if everything is staged. `s` and `u` explicitly
  stage and unstage. Selecting a directory includes its collapsed descendants.
  To start with the flat list, set `show_file_tree = false` in native config
  or `gui.showFileTree: false` in imported LazyGit YAML.
- **Patch staging:** Press Enter (or `p`) on a changed file to move into its
  diff. Move with `j`/`k`, use `v`
  to select a range, then press Space to apply it or `a` to apply the whole hunk.
  ←/→ (or `h`/`l`) jump to the previous or next hunk.
  Tab switches between staging and unstaging. `/` searches the patch: Enter
  moves to the first matching line, `n`/`N` (with counts) to the next or
  previous one, and Esc clears the search.
- **Merge conflicts:** Enter on a conflicted file opens a small Vim-like
  editor built into yaan (in the spirit of git-conflict.nvim). It shows the
  file as it is on disk, markers included, with line numbers: the current
  section tinted green, the base yellow, the incoming section blue, and
  each marker labelled (`(Current change · HEAD · 1/5)`). A status line
  shows the mode, the file (`[+]` when changed), the merge, and the cursor
  position. Move with Vim motions (`hjkl`, `w`/`b`, `gg`/`G`, `42G`,
  Ctrl+D/U, counts), search with `/`, `n`/`N`, and `*`, and jump
  between conflicts with `]`/`[`. `co`, `ct`, `cb`, `c0`, and `cB` keep
  ours, theirs, both, neither, or the base for the conflict under the
  cursor. Edit freely: `i a I A o O` insert, `x`, `D`, `dd`, `cc`, `V` with
  `d`/`y`, `yy`, `p`/`P`, and `u`/Ctrl+R undo and redo. `:w` (or Ctrl+S)
  writes; once no conflict is left the file is staged by default and the
  next conflicted file opens. `:wq`/`ZZ` write and close, `:q!` discards,
  `}`/`{` move between conflicted files, and `?` (or `:help`) lists the keys.
  `:edit` opens your editor and `:mergetool` runs `git mergetool`; when
  you return, conflicted files (both modified or both added) without
  markers are staged. Set `autoStageResolvedConflicts: false` under `git:`
  in imported YAML to leave staging for later. Once the last conflict is
  staged, confirm (or press Esc to review first) to continue the Git
  operation. Changed your mind? `d` in the files window offers **Undo the
  last saved conflict resolution**, which puts the conflict markers and the
  unmerged index entries back (refused if the file changed since).
- **Deleting branches:** In the branches window, `d` deletes the local
  branch (merged only, or forced). `D` deletes the branch on its remote: a
  local branch's upstream, or the selected branch in a remote's tab, with or
  without the local branch. `main`, `master`, `git.mainBranches`, and the
  remote's default branch are refused. The confirmation is red and ignores
  `y`/Enter for 2 seconds so the warning is read first; Esc cancels.
- **Colors:** Changed files use LazyGit's colors: a green index column for staged
  changes, a red worktree column for unstaged ones, and a green name only
  when everything is staged. Directories in the tree turn yellow when mixed.
- **Panels:** `b` branches, `t` tags, `z` stash, `w` worktrees, `r` remotes,
  `S` submodules, and `L` reflog jump to their window (`w`, `r`, and `S`
  open full screen, as they have no window). In commit lists
  (commits, reflog, a branch's commits), `/` searches as in LazyGit: matches
  by hash, subject, or ref are highlighted and selected as you type, Enter
  keeps the search, `n`/`N` (with counts) move between matches, and Esc clears
  it. In other panels `/` filters the list; Enter keeps the filter so keys
  work again, and Esc clears it. `D` marks a revision for comparison (in
  commits, tags, and the reflog; in branch lists `D` deletes on the remote,
  see below), and Enter opens a commit or
  stash's file list, including any files saved with `git stash
  --include-untracked`. The commit list loads more history when you reach its
  end. In diff previews, Alt+W toggles whitespace
  changes (LazyGit uses Ctrl+W, which yaan keeps for Vim window commands) and `{`/`}` decrease or increase context. `W` wraps long diff lines; it is off at start and stays as set until you quit.
- **Actions:** Press `m`, then `/` to find Git actions for the current
  selection. That includes branch switching, merge, stash, fetch/pull/push,
  worktrees, bisect, conflict resolution, commit editing, reset, and undo/redo.
  Pull can use fast-forward-only, merge, rebase, or Git's configured strategy.
  Push and pull also have actions to set an upstream from a remote and branch.
  An upstream push that would rewrite fetched history asks separately for a
  force push with lease. Set `git.disableForcePushing: true` to disallow it.
  Undo and redo also restore lower branch tips recorded by a yaan rebase.
  If a lower tip has moved or is checked out, the stack change is refused.
  From a local branch, view divergence from its upstream or closest configured
  main branch. Select a commit to inspect its changed files.
  `C` queues commits for cherry-pick; `V` applies the queue after confirmation.
- **History editing:** The interactive rebase editor uses `j`/`k` to move,
  `J`/`K` to reorder, and `p`/`r`/`e`/`s`/`f`/`d` to edit the plan. Use `B`
  in commits to mark a base for `R` in branches. In a commit's file list,
  `p` opens historical patch actions for applying, reversing, removing, or
  splitting a selection into a separate commit, moving it out into the index,
  or moving it to another commit (older or newer). History rewrites ask for
  confirmation. A cyan diamond marks another local branch tip in the history.
  With `git config rebase.updateRefs true` (Git 2.38+), interactive edits,
  rewording, and historical patch rewrites can move lower branches with the
  stack. Use `J`/`K` to move an `update-ref` entry in the plan or `d` to drop it.
  Simple and interactive rebase keep branches that share the original tip on
  the old history. A fixup for a commit owned by a lower branch goes at that
  branch's tip when `rebase.updateRefs` is enabled. On the checked-out branch,
  **Move unpushed commits to a new stacked branch** keeps the commits and local
  edits on the new branch and returns the original branch to its upstream tip.
  Use the actions menu to revert the selected range or drop it from the
  current branch's first-parent history. Repeated undo/redo walks the worktree's
  HEAD reflog within the session, including branch switches. Undoing a commit
  leaves its changes staged. Undoing a rewrite moves only the checked-out
  branch and refuses to overwrite conflicting local edits.
- **Commit keys:** In the commits window, `s` squashes and `f` fixes up the
  selected commit or `v` range into the commit below; Ctrl+J/Ctrl+K move them
  down or up; `S` applies the fixup commits above the selection
  (autosquash); `r` rewords in the form and `R` in Git's editor; `d` drops;
  `e` stops a rebase at the commit; `F` creates a fixup commit; `A` amends an
  older commit with the staged changes; `a` changes the author; `t` reverts;
  `T` tags. The selection and the commit below it must not be merges, but
  merges above them may be: squash and move recreate each later merge with
  its original tree, so earlier conflict resolutions are kept (if the trees
  differ, Git merges again). Merge commits can be reworded anywhere in
  the history, keeping their resolution. During a rebase, including one
  started outside yaan, the commits window lists the pending steps on top
  with the next one marked; on a step, `s`/`f`/`d`/`e`/`p` squash, fix up,
  drop, edit, or pick it and Ctrl+J/Ctrl+K move it. The status window says
  why the rebase stopped (conflict, `edit`, `break`, failed `exec`), and the
  actions menu has **Edit the remaining rebase steps** and `git am`
  continue/skip/abort. The actions menu
  also has **Hard reset to commit, keeping local changes (autostash)**.
  History-rewriting actions are disabled while history is filtered.
- **Blame:** `B` on a changed file (or on a file in a commit's file list)
  shows who last changed each line, with the selected line's commit on the
  right. Enter blames the version before that commit, Esc steps forward again
  and then closes, and `/` searches.

Press `c` to compose a commit from staged changes. Tab switches between the
subject and multiline description, Ctrl+S commits, and Ctrl+E hands off to
Git's editor. Esc and failed commits preserve the draft in the worktree's Git
directory. The actions menu also offers an explicit commit without hooks.
Ctrl+G in the form opens co-author and clipboard actions. Commit history
actions can copy the subject, full message, or author. LazyGit YAML settings
`git.commitPrefix`, `git.commitPrefixes`, `git.commit.autoWrapCommitMessage`,
`git.commit.autoWrapWidth`, `os.copyToClipboardCmd`, and `os.readFromClipboardCmd`
are supported.

**Reword commit** in a commit's actions menu opens the same form with that
commit's full message. Lines that auto-wrapping produced are joined again, so
an edited description reflows; deliberate line breaks and trailers stay.
Ctrl+S saves the message and Ctrl+E opens it in Git's editor first. HEAD is
amended with `--only`, leaving the index alone; older commits, including the
root, are reworded through a rebase that autostashes local changes and honors
`rebase.updateRefs`. Rewording never reads or changes the new-commit draft.

The commit actions menu can also change the author of the selected commit or
`v` range (`Name <email>`), reset it to your configured identity, or add a
`Co-authored-by` trailer to each commit. HEAD alone is amended in place;
older commits go through the same autostashing rebase.

`?` lists keys (starting with the current window; `/` filters them, and [KEYBINDINGS.md](KEYBINDINGS.md) has the same list), Ctrl+R refreshes, and Esc returns to the previous view. Use
`:` to open a shell command popup for the repository. ↑/↓ recall commands from this
session; a leading space keeps a command out of that history. Ctrl+S filters
history by a selected or typed path or author, by message text (a Git
pattern, case ignored), or by dates (`2026-01-01..2026-06-30`,
`2 weeks ago..`, `..yesterday`). Commit history follows file
renames and uses the path at each revision in diff previews. Select a commit
range with `v` and `j`/`k` to preview its combined diff.

## Configuration and compatibility

yaan reads only its own configuration, never LazyGit's files or environment variables. It looks for
`$XDG_CONFIG_HOME/yaan/config.yml` (`~/.config/yaan/config.yml` by default), a YAML file with the same keys as a
LazyGit `config.yml`, then the native `~/.config/yaan/config`, then Repowatch's config. `YAAN_CONFIG_DIR` moves
yaan's config directory. Run `yaan --init-config` to create a native `config`; existing files are preserved. A legacy
`view_tool = lazygit` selects the native repository view. Set an explicit `view_tool` in `yaan`'s own config to
delegate to an external viewer.

Native configuration accepts `bind.workspace.KEY` and `bind.repo.KEY`
remaps, `pager`, and `command.NAME` entries in the actions menu. Commands take
quoted arguments and support `$repo`, `$branch`, and `$item` as whole
arguments. `--config path.yml` imports LazyGit log and diff options, refresh
and fetch settings, a pager, selected universal keybindings, and custom commands.
Use `--use-config-dir` (`-ucd`) to read `config.yml` or `config` from a
specific directory, or set `YAAN_CONFIG_DIR`. Use `--use-config-file
base.yml,local.yml` or `YAAN_CONFIG_FILE` to layer YAML files. Later scalar
settings override earlier ones; custom commands accumulate and the later
binding wins when shortcuts overlap. `--config` alone prints yaan defaults.
Repository config layers parent directories' `.yaan.yml` files from
outermost to nearest, then `yaan.yml` in the repository's common Git
directory. Linked worktrees share those settings.
Ctrl+R or regaining terminal focus reloads config. An invalid edit displays
an error and leaves the previous config active. Imported
commands are available in `m` and can use their configured keys in matching
panels. They support Go-template expressions, common selection fields,
`{{.Form.Key}}` answers, `| quote`, and input, confirmation, static menu, and
command-generated menu prompts. On Unix, `log` streams combined stdout and
stderr to the command log, and `logWithPty` uses a pseudo-terminal so
 terminal-aware commands can emit ANSI colors. Press `@` to reopen the log,
Esc to hide it, or Ctrl+C to cancel the running command. `popup` shows the
result after completion; `terminal` hands control to the terminal. `commandMenu`
groups retain their parent shortcut and open a submenu filtered to the active
 panel. Child shortcuts apply inside that submenu. The `runCommand` template
helper runs in the selected repository and accepts at most one line of output.
Press `v` in commits, branch history, or reflog and move the cursor to populate
`SelectedCommitRange.From` and `.To` with the bottom and top selected hashes.
Templates can read files, commits, branches, and other selections while another
panel is focused. `SelectedCommit` follows the active history (including its
child views) and otherwise uses the local commit selection.
The log also records output and exit status from staging, unstaging, committing,
switching branches, and Git actions that run inside the repository view.

Imported LazyGit YAML also sets the look and feel: `gui.theme` colors
(active, inactive, and searching borders, selected lines, options text,
cherry-picked and marked-base commits, unstaged changes, default text),
`gui.border` (rounded, single, double, bold, or hidden), `gui.filterMode`
(`substring` or `fuzzy`, which ranks the best matches first),
`gui.sidePanelWidth`, `gui.expandFocusedSidePanel`, `gui.screenMode`,
`gui.scrollHeight`, `gui.showBottomLine`, `gui.skipDiscardChangeWarning`,
`gui.skipStashWarning`, `gui.skipNoStagedFilesWarning`, `confirmOnQuit`,
`quitOnTopLevelReturn: false` (Esc no longer quits a repository opened on
its own), `git.allBranchesLogCmds`, `git.merging.args`, `git.skipHookPrefix`
(a commit message starting with it, `WIP` by default, skips hooks), and every
`git.pagers` entry (`|` in the files window switches the pager `O` uses).
Paging, top/bottom, and tab/block keys from `keybinding.universal` are
remappable as well.

Set `fetch_interval` to seconds to fetch remotes while a repository view is
open. The default is off; set `git.autoFetch: false` to disable it in imported
YAML. Manual and background fetch also fast-forward configured main branches
that are strictly behind their upstream and aren't checked out in any worktree.
Set `git.autoForwardBranches` to `allBranches` for all eligible branches or
`none` to update tracking refs only.

Use `yaan --debug` to record local process exit statuses and lifecycle events,
`yaan --logs` to follow the log, and `yaan --print-log-path` to locate it.
Debug logs omit command arguments and output.

On macOS and Linux (Arm64 and x86-64), `yaan --profile` serves CPU and sampled
live heap profiles on loopback. Download them while `yaan` is running:

```sh
curl -f -o cpu.pb.gz 'http://127.0.0.1:6060/debug/pprof/profile?seconds=10'
go tool pprof -top cpu.pb.gz
curl -f -o heap.pb.gz 'http://127.0.0.1:6060/debug/pprof/heap'
go tool pprof -top "$(command -v yaan)" heap.pb.gz
```

The branch actions menu can open a pull request form in your browser without
pushing or publishing anything. It supports GitHub, GitLab, Bitbucket,
Bitbucket Server, Azure DevOps, Gitea, and Codeberg. To add a custom host, use
`services: {git.example.org: "gitlab:web.example.org"}` in YAML. Commit actions
also open the selected commit on the configured service. Opening an existing
GitHub PR still requires `gh`. `yaan` was validated on macOS and Linux/aarch64.

The workspace behavior is based on [Repowatch](https://github.com/2kabhishek/repowatch)
by 2KAbhishek and contributors. The repository workflows are inspired by
[LazyGit](https://github.com/jesseduffield/lazygit) by Jesse Duffield and
contributors. See [LICENSE](LICENSE) for GPLv3 terms.
