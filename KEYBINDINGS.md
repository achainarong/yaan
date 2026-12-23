# Keyboard shortcuts

Press `?` in yaan for the keys of the view you are in; there `a` shows them all and `/` searches.
Digits before a key are Vim counts (`12j`), so windows use Alt+1–5.

<!-- Generated from src/keys.rs: run `UPDATE_KEYBINDINGS=1 cargo test` after changing it. -->

## Everywhere in a repository

Any window, unless a popup or a text field has the keys.

| Key | Action |
|---|---|
| `?` | This list |
| `Alt+P, Option+P` | Identity profiles: switch any repository on this computer between Git identities |
| `Alt+1 … Alt+5` | Jump to window 1 status, 2 files, 3 branches, 4 commits, 5 stash (Option+digit on macOS) |
| `← / →` | Previous / next window |
| `Tab / Shift+Tab` | Next / previous list or right pane (full screen: list ⇄ right pane) |
| `[ / ]` | Previous / next tab of the window |
| `Ctrl+W h/l/j/k` | Vim window moves: list, right pane, next or previous window |
| `Ctrl+W w / W / p` | Cycle forward / backward, return to the last window |
| `+ / _` | Bigger / smaller diff or preview: normal → half → full, shown in the title bar; Esc returns to normal first |
| `j / k, ] / [ (full size)` | At full size (list hidden): scroll it / show the next or previous file (or commit, branch); gg/G top or bottom; in the branches window, ]/[ switch tabs instead |
| `m` | Actions menu for the selection (type / to search it) |
| `p / P` | Pull / push the current branch |
| `f` | Fetch without merging, pushing, or pruning; branches gone on the remote are marked, not removed |
| `X` | During a merge: abort it, or abort and reset to the remote branch (? explains) |
| `:` | Run a shell command (↑/↓ recall earlier ones) |
| `Ctrl+S` | Filter history by path, author, message, or date |
| `Alt+W` | Show or ignore whitespace changes in diffs |
| `F` | Show the whole file around the changes in diffs (Alt+F in the commits window) |
| `W` | Wrap long diff lines (off at start) |
| `{ / }` | Less / more diff context |
| `Ctrl+R` | Refresh |
| `Alt+S, Option+S` | Settings: app and syntax themes, shown as you move over them |
| `Esc` | Back, clear, or close |
| `q` | Quit or leave the repository |
| `Ctrl+C` | Cancel a running command, or quit |

## Lists

Every list: files, branches, commits, menus.

| Key | Action |
|---|---|
| `j / k, ↓ / ↑` | Move |
| `12j / 12k` | Move 12 rows (digits are Vim counts) |
| `gg / G, < / >` | Top / bottom (also Home / End) |
| `12G, 12gg` | Go to row 12 |
| `, / .` | Page up / down |
| `J / K` | Scroll the right pane |
| `Ctrl+D / Ctrl+U` | Scroll the right pane further |
| `PgDn / PgUp` | Scroll the right pane a page |
| `Mouse` | Click focuses and selects, click again opens, right-click shows every action for it, wheel scrolls; click a tab name to show it; drag the list/right-pane border to resize; drag over a diff or details to copy those lines |

## Status window

Window 1 (Alt+1).

| Key | Action |
|---|---|
| `Enter` | Recent repositories |
| `a` | Next all-branches log graph |
| `e / o` | Edit / open the config file |

## Files window

Window 2 (Alt+2).

| Key | Action |
|---|---|
| `Space` | Stage or unstage the file, directory, or range |
| `s / u` | Stage / unstage |
| `a` | Stage everything (unstage when all is staged) |
| `Enter` | Stage lines of the file (a conflict opens the resolver); folds a directory |
| `c` | Commit the staged changes (offers to stage all when nothing is) |
| `d` | Discard menu (also undoes the last saved conflict resolution) |
| `D` | Reset menu: nuke, discard unstaged or untracked, mixed or hard reset |
| `Ctrl+B` | Show only staged, unstaged, tracked, untracked, or conflicted files |
| `v` | Select a range |
| `` ` `` | Tree or flat list |
| `- / =` | Collapse / expand the whole tree |
| `/` | Search the diff; n / N next / previous match |
| `] / [` | On a folder or /: scroll its diff to the next / previous file; on a file with F (whole file) on: next / previous changed block |
| `Tab` | Move into the diff: j/k scroll, ]/[ next / previous file or (F on) changed block, Esc back; Tab again goes to window 3 |
| `e` | Open the file in the editor |
| `B` | Blame the file |
| `O / \|` | Open the diff in the pager / switch to the next pager |

## Line staging

Enter on a changed file.

| Key | Action |
|---|---|
| `j / k` | Move by line |
| `← / →, h / l` | Previous / next hunk (also [ / ] and { / }) |
| `v` | Select a range of lines |
| `Space` | Stage or unstage the selected lines |
| `a` | Stage or unstage the whole hunk |
| `Tab` | Switch between unstaged and staged changes |
| `/` | Search; n / N next / previous match |
| `Esc` | Back to the files |

## Merge conflicts

Enter on a conflicted file: a small Vim-like editor (? or :help shows this).

| Key | Action |
|---|---|
| `] / [` | Next / previous conflict |
| `co / ct` | Keep ours (current) / theirs (incoming) for the conflict under the cursor |
| `cb / c0 / cB` | Keep both / neither / the base (zdiff3 markers) |
| `h j k l, w b, 0 ^ $` | Move (counts work: 12j) |
| `gg / G / 42G, :42` | Top / bottom / line 42 |
| `Ctrl+D/U, Ctrl+F/B` | Half / full page down and up |
| `H M L, zz zt zb` | Top / middle / bottom of the screen; scroll the cursor line |
| `/ n N *` | Search, next / previous match, the word under the cursor |
| `i a I A o O` | Insert mode (Esc back to normal mode) |
| `x, D, dd, cc` | Delete a character / to the end of the line / the line; change the line |
| `V then d / y` | Select lines, then delete or yank them |
| `yy / p / P` | Yank lines / put them below / above |
| `u / Ctrl+R` | Undo / redo |
| `:w, Ctrl+S` | Write; with no conflict left it is staged and the next conflicted file opens |
| `:wq, :x, ZZ` | Write and close |
| `:q, :q!, Esc` | Close (:q! discards unwritten changes) |
| `} / {` | Next / previous conflicted file (after :w; also :next / :prev) |
| `:noh` | Hide search highlights |
| `:edit / :mergetool` | Open the file in your editor / git mergetool |

## Branches window

Window 3 (Alt+3): Local, one tab per remote, Remotes, Tags.

| Key | Action |
|---|---|
| `[ / ]` | Switch tab: Local, each remote's branches (origin …), Remotes, Tags |
| `Alt+3` | Again: next tab |
| `/` | Filter the tab's list as you type; Enter keeps it, Esc clears it |
| `Space` | Check out the branch (a remote branch you have locally switches to yours; a tag as detached HEAD); on a remote in Remotes, show or hide its branches under it |
| `n` | New branch from the selected one, and switch to it |
| `d` | Delete the local branch: merged only or forced (never on a remote) |
| `D` | Delete the branch on its remote (or local and remote); never main, master, or the remote's default; confirmed in red after 2 s |
| `Enter` | The branch's commits, or a remote's branches |
| `o` | The branch's commits |
| `M` | Merge into the current branch: merge, --no-ff, fast-forward only, squash, or rebase onto it; ? in that menu explains each |
| `R` | Rebase onto the base marked with B in the commits |

## Commits window

Window 4 (Alt+4): Commits and Reflog tabs.

| Key | Action |
|---|---|
| `[ / ]` | Switch tab: Commits or Reflog (Alt+4 again does too) |
| `Enter` | The commit's files |
| `v` | Select a range of commits |
| `s / u` | Squash / fix up into the commit below |
| `Ctrl+J / Ctrl+K` | Move the commits down / up |
| `s u d e p, Ctrl+J/K` | On a pending rebase step: squash, fixup, drop, edit, pick, or move it |
| `S` | Apply the fixup commits above (autosquash) |
| `r / R` | Reword / reword in the editor |
| `d` | Drop |
| `e` | Edit (stop a rebase at this commit) |
| `F` | Create a fixup commit from the staged changes |
| `A` | Amend this commit with the staged changes |
| `a` | Change the author |
| `t / T` | Revert / tag |
| `Space` | Check out the commit (detached HEAD) |
| `n` | New branch at the commit, and switch to it |
| `D` | Mark for comparison |
| `/` | Search; n / N next / previous match |
| `C / V` | Queue for cherry-pick / cherry-pick the queue |
| `B` | Mark as the rebase base for R in branches |

## Commit files

Enter on a commit or a stash.

| Key | Action |
|---|---|
| `p` | Patch actions: apply, reverse, remove, split out, move to the index or another commit |
| `B` | Blame the file at this commit |

## Stash window

Window 5 (Alt+5).

| Key | Action |
|---|---|
| `Space` | Apply (keep the stash) |
| `g` | Pop |
| `d` | Drop |
| `s` | Stash the changes, including untracked files |
| `Enter` | The stash's files |

## Full-screen panels

Enter on a window's selection, or w worktrees, r remotes, S submodules (b, t, z, L focus their window).

| Key | Action |
|---|---|
| `/` | Filter (search in commit lists) |
| `Enter` | Keep the filter, or open the selection |
| `Tab` | Move into the right pane: j/k J/K scroll, ]/[ next / previous file (then item), / search, Esc back |
| `+ / _` | Bigger / smaller detail pane |
| `Esc` | Clear, or back to the overview |

## Commit message

c in the files window.

| Key | Action |
|---|---|
| `Tab` | Switch between subject and description |
| `Enter / Ctrl+S` | Commit |
| `Ctrl+E` | Continue in Git's editor |
| `Ctrl+G` | Co-author and clipboard menu |
| `Esc` | Close and keep the draft |

## Interactive rebase plan

Rebase actions from the m menu.

| Key | Action |
|---|---|
| `j / k` | Move |
| `J / K` | Reorder |
| `p r e s f d` | Pick, reword, edit, squash, fixup, drop |

## Blame

B on a file.

| Key | Action |
|---|---|
| `Enter` | Blame the version before that line's commit |
| `Esc` | Step forward again, then close |
| `/` | Search |

## Popups and menus

Actions menu, prompts, confirmations.

| Key | Action |
|---|---|
| `y / Enter` | Confirm or choose |
| `/` | Search the actions menu |
| `Esc` | Close |
| `Mouse` | Wheel moves, click selects, click again chooses, click outside closes |

## Workspace

The overview of several repositories.

| Key | Action |
|---|---|
| `?` | These keys (a shows all) |
| `Enter` | Open the repository |
| `/ or i` | Search; Ctrl+N/P or Ctrl+J/K move, Ctrl+W clears |
| `Esc` | Clear the filter |
| `l, →, Tab` | Its changed files: j/k pick, J/K scroll, +/_ bigger or smaller; Tab again moves into the diff (j/k scroll it) |
| `h, ←` | Back to the list (Ctrl+W c closes the changes) |
| `Shift+Tab` | Step back: diff → files → the list |
| `Ctrl+D` | Only dirty repositories |
| `a` | Put every listed repository in a group (new or existing), for identity profiles |
| `c` | Only repositories with conflicts or a stopped merge or rebase (they sort first, marked red) |
| `W` | Wrap long diff lines in the changes view |
| `Alt+P, Option+P` | Identity profiles: switch the name, email and SSH key of repositories |
| `Ctrl+R` | Rescan |
| `Ctrl+E` | Open in the editor |
| `Ctrl+G` | Open the remote in the browser |
| `Ctrl+O` | Open a shell there |
| `Ctrl+T` | Open in tea or tmux |
| `f` | Fetch and prune the selected repository |
| `Ctrl+U` | Fetch and prune every repository |
| `Ctrl+S` | Sync every repository |
| `Ctrl+B` | Fast-forward main/master from origin in every repository, stashing local changes |
| `Alt+S, Option+S` | Settings: app and syntax themes, shown as you move over them |
| `q` | Quit |

## Profiles

Alt+P (Option+P) anywhere, or yaan profiles: every repository in your home folder.

| Key | Action |
|---|---|
| `?` | These keys (a shows all) |
| `Tab, h / l, ←/→` | Switch between the profiles and the repositories |
| `Ctrl+W h / l / w` | Switch panes as in Vim |
| `n` | New profile: name, email, SSH key, signing key |
| `e or Enter` | Edit the selected profile (in the profiles list) |
| `d` | Delete the selected profile; repositories keep their settings |
| `Enter` | Pick a profile for the selected repository, the marked ones, or a group (None removes it) |
| `Space` | Mark a repository (on a group: all its repositories) |
| `Esc` | Unmark all, then clear the search, then back |
| `g` | Put the marked repositories (or the selected one) in a group, or a new group |
| `x` | Take the marked repositories (or the selected one) out of their group |
| `N` | Show or hide repositories inside another repository, such as plugins (grouped ones always show) |
| `Ctrl+J / Ctrl+K` | Move the selected group (or the selected repository's group) down / up; the order is saved |
| `+ / _` | Give the repositories more room (profiles pane narrower, then hidden) / less |
| `o` | Open the selected group (or the selected repository's group) as a workspace |
| `z` | Fold or unfold the selected group, "No group" too (or the selected repository's group) |
| `- / =` | Fold every group / unfold every group |
| `r / d` | On a group: rename it / delete it (its repositories keep their settings) |
| `a, then y` | In the picker: apply to every repository the list shows |
| `/ or i` | Search repositories by path, profile, email or name |
| `f` | Show each repository's path instead of its folder name, and back |
| `Ctrl+O` | In the form's SSH key: choose a key file from ~/.ssh |
| `Ctrl+R` | Reload profiles.yml and search the home folder again |
| `q` | Quit |
