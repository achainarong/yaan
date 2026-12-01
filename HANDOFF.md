# Yaan: LazyGit parity handoff

## Goal and authorization

Port the observable Git workflows of **LazyGit 0.61.1** to native Rust in `yaan`, alongside the Repowatch workspace dashboard. The user approved continuing through parity work without approval at each slice, and asks for LazyGit behavior wherever yaan differs, plus Vim navigation. Use system Git and keep Git's recovery paths. Test writes, history, and network operations only in disposable repos with local remotes; never touch the user's real branches or publish test PRs. Commit or push only when the user asks.

## State at handoff (2026-12-01)

- Version **0.6.0**, installed at `~/.local/bin/yaan` from the current working tree. On macOS: `cargo fmt --check`, Clippy (`-D warnings`), 21 Rust tests, `make`, and all **13** tmux fixtures pass. Linux was not run for 0.6.0.
- Git: `main` = `origin/main` = `a047873` ("test commit with some ui improvements", made by the user, authored with the old `c-apisegc@fpt.com` address). It contains most of 0.6.0. **Uncommitted** in the working tree: background push/pull with spinner, the shell popup, diff file separators, per-remote branch tabs, detached checkout, stash keys, macOS Option keys, context footers, and this handoff (`HANDOFF.md`, `README.md`, `src/actions.rs`, `command_log.rs`, `custom.rs`, `git.rs`, `git_ui.rs`, `repository.rs`).
- This repo's **local** git config (set at the user's request; global config untouched): `core.sshCommand = ssh -F /dev/null -i ~/.ssh/id_ed25519_github_local_dev_setup -o IdentitiesOnly=yes` (authenticates as GitHub `achainarong`; the global `github-uniqbit` key is a different account) and `user.name/email = Apiseg Chainarong <apiseg.chainarong@outlook.com>`.

## User preferences learned this session

- LazyGit behavior first; when LazyGit and Vim conflict, the user chose **plain digits as Vim counts everywhere** (`12j`, `12k`, `12G`, `12gg`), so window jumps are **Alt+1–5**. On macOS, Option often types characters instead of Alt, so `¡ ™ £ ¢ ∞` (US) and `¡ “ ¶ ¢` (German) also jump; German Option+5 is `[` (tab switching).
- Long operations must stay inside the TUI with visible progress (no dropping to the terminal). Popups (commit form, shell prompt) are centered modals, not the bottom strip.
- Navigate the overview freely; zoom (`+`) or drill (Enter) only on purpose.
- Clear visual separation (padding, full-width rules) in the right pane.

## What 0.6.0 does (code map)

- **Overview** (`src/repository.rs`): left column stacks [2] files, [3] branches, [4] recent commits, [5] stash; the focused window grows (accordion), the right pane previews its selection. `Repository::overview: [Option<Panel>; 3]` holds live panels; `focus` is the window (0 = files); `zoom`/`unzoom` move a slot panel into `panel` (full screen) and back; `drilled` makes Esc from a drilled child list return straight to the overview. `window_tabs` builds tabs: window 3 = Local (`View::Branches`, `refs/heads` only), one `RemoteBranches` tab per `git remote` (scoped `Panel::set_scope`), Remotes, Tags; window 4 = Recent commits, Reflog. Tabs are `(View, Option<scope>)` (`type Tab`); box titles list them (`[3] Local · origin · Remotes · Tags`). Actions chosen from an overview window run zoomed, then return (`run_action`). Custom-command context also reads overview panels.
- **Keys:** `h`/`l` or ←/→ windows, Alt+1–5 jump (again or `[`/`]` = next tab), Enter drills (commit/stash → files, branch → its commits, remote → branches, changed file → line staging), `+` full screen, Esc back, Space checks out a branch / detached commit, reflog entry or tag (confirmed), stash window Space apply · `g` pop · `d` drop · `s` create, `p` pull and `P` push anywhere (except `p` in commit files = historical patch), `O` diff in pager, `J`/`K` scroll the right pane, `:` shell popup. Letters `b t z w r S L` still open full-screen panels; `l` no longer opens commits. One-key actions go through `Actions::choose(label)` (`src/actions.rs`) so menu prompts and confirmations still apply; `panel_shortcut`/`quick_action` in `repository.rs`.
- **Vim counts:** `Navigation::count` in `src/main.rs` (used by files, panels, dashboard, menus, line staging, rebase editor, conflicts). The commit list loads 250 more commits at its end.
- **Mouse** (`gui.mouseEvents` / `mouse_events`, default on): `Repository::mouse`/`Dashboard::mouse` use hit areas recorded during draw (`Hits`); click focuses/selects, clicking a selected row opens it, wheel scrolls lists and the right pane. Capture is released around foreground commands (`MOUSE` flag, `run_foreground`).
- **Background Git:** `Repository::run_in_background` starts a command through `command_log::Log::start` with `GIT_TERMINAL_PROMPT=0`; `animated_loading_text` draws `⠹ Pushing main..` in the title and footer; Ctrl+C cancels; `Invocation::success` sets the finish message. Push (`Operation::Push`, still offering force-with-lease via the menu when diverged) and `p` pull use it.
- **Diff search:** in the files window `/` searches the diff (`Repository::diff_search`, `handle_diff_search`, `jump_to_match`, `highlight`); Enter jumps to the first match with it a third down the pane, `n`/`N` wrap, Esc clears; matches are highlighted yellow and the footer message shows `match i/n`.
- **Right pane:** `git::diff_lines` colors diffs, dims metadata, bolds file headers, and inserts blank line + full-width `─` rule + blank line between files; used by the files diff (`diff_rows` keeps scrolling exact) and `Panel::draw_preview`.
- **Files:** tree by default, starting on the `▼ /` root like upstream; Space on a directory stages its subtree; LazyGit colors (green index column, red worktree column, green name only when fully staged, yellow mixed directories, magenta conflicts). After resolving a conflict whose file leaves the list, the next conflict is selected.
- **Commit form** (`src/commit_form.rs`): centered popup with subject count and scrolling description. **Reword** (`Form::reword`, `rebase::reword`) loads the full message, undoes auto-wrap breaks (`remove_hard_line_breaks`, upstream `TryRemoveHardLineBreaks`), never touches the new-commit draft; HEAD uses `commit --amend --only`, older commits (root too) an autostashing rebase; Ctrl+E edits via Git's editor (`YAAN_REBASE_EDITOR`).
- **Author ranges:** "Change author / Reset author … to you / Add co-author to selected commits" (`rebase::amend_author`): HEAD amends in place; ranges insert `exec git commit --amend …` after each target. Range selections clear after commit actions.
- **Workspace** (`src/dashboard.rs`): starts in normal mode (`/`/`i` search; Enter/Esc keep the filter); a directory with exactly one repository opens it directly unless `--overview`/`--dirty`.

## Validation

1. `cargo fmt --check && cargo test --locked && cargo clippy --locked --all-targets -- -D warnings && make`.
2. tmux fixtures (local only, not in the repo) in `$TMPDIR/opencode/`: `yaan-{parity,output,conflicts,history,config,files,stack,sync,hosting,commit,commit-config,reword,author}-check.py`. Run each as `YAAN_TEST_BINARY=$PWD/target/release/yaan env -u GIT_EDITOR python3 …` — the workstation exports `GIT_EDITOR=true`, which breaks editor checks regardless of yaan. Fixtures now use `M-1`/`M-4 +` for windows, Space for checkout, and wait for "Pushed <branch>" after pushes. The pinned LazyGit checkout is `$TMPDIR/opencode/lazygit-0.61.1.*` (integration tests under `pkg/integration/tests`).
3. Don't run `make` while fixtures run (they use `target/release/yaan`). Install verified builds with `make install`.

## Next priorities

1. Ask whether to commit the uncommitted 0.6.0 work (and whether to rewrite `a047873`'s author).
2. Remaining navigation/UI gaps the user may notice: the status window (1), mouse in popups/menus, Page Up/Down for list paging (offered, not requested yet), persistent app state (last window/tab/layout), themes.
3. Parity: rewording non-HEAD merge commits; squash/fixup/move on commit ranges; hard-reset autostash; blame; author suggestions; fuzzy search; credential prompts for background push/pull (currently fail fast with `GIT_TERMINAL_PROMPT=0`).

## Earlier history (condensed)

0.5.0–0.5.17 (published at `f69b7f3`) added: streaming/PTY custom commands and popups, profiling (CPU and heap pprof), remote branch and branch history panels, stash file browsing, layered YAML config with reload and per-repo layers, diff controls, path/author filters, inline conflict resolution with auto-stage, the changed-file tree and batch staging, `rebase.updateRefs` stack handling (markers, copied-branch preservation, stack fixup placement, stacked split), pull strategies and upstream setup, fetch auto-forward, force-with-lease, range revert/drop, repeated and cross-branch undo/redo including stack rebase undo, browser PR forms and commit links for seven providers, divergence views, and the multiline commit form with drafts, prefixes, wrapping, clipboard actions, and co-author trailers. Linux/aarch64 (Git 2.39.5) last passed at 0.5.17. Live PR lookup still needs `gh` and is unverified.

## Pinned 0.61.1 inventory

Reference: [LazyGit 0.61.1](https://github.com/jesseduffield/lazygit/tree/v0.61.1), `lazygit --help`, `lazygit --config`, `pkg/integration/tests`. A source audit of remaining gaps, not a run of upstream's suite.

| Upstream workflow | Yaan | Remaining |
|---|---|---|
| Custom commands and shell | Groups, prompts, helpers, cross-panel and overview selections, commit status, live pipe/PTY logs, popups, foreground commands, shell popup with session history | Retaining scoped selections after closing child panels; exact sequencer status, branch recency, missing values; key collisions; shell functions config; persistent shell history; full Git command log coverage |
| Diagnostics and CLI | CPU and heap pprof, debug log, panel/worktree flags, global and per-repo config discovery/reload, completion | Cumulative allocations profile, broader flags/env |
| Files, diffs, staging | Tree by default, file/hunk/line staging (Enter), batch staging, diff context/whitespace, separated multi-file diffs, historical patches, inline conflicts and mergetool | Conflict undo after save, upstream's extra staging prompt, file-tree discard/filter actions, patch move/reverse edge cases, pager selection, diff navigation |
| Commits and history | Commit form popup with drafts/prefix/wrap/clipboard/co-authors, multiline reword with reflow, author change/reset and co-author on ranges, detached checkout, rebase plan editing, range revert/drop, cherry-pick queue, undo/redo incl. stacks, bisect, divergence | Rewording non-HEAD merges, squash/fixup/move ranges, hard-reset autostash, partial/external rebase edge cases, blame |
| Search and filters | Panel filtering, path and author filters, rename-aware previews, workspace search | Author suggestions, graph in followed history, fuzzy modes, restrictions on filtered mutations |
| Refs and sync | Local/per-remote/remotes/tags tabs, branch/tag/stash/worktree operations, stash create/apply/pop/drop keys, stack handling, pull strategies, upstream setup, tag following, auto-forward, force-with-lease, background push/pull with progress | Moving unpushed commits to another base, more force-push destinations, credential flows, worktree/stash/submodule edge cases |
| Status, UI, configuration | LazyGit-style overview (focus, tabs, drill-in, zoom), Vim counts, Alt/Option window keys, mouse, LazyGit file colors, centered popups, Repowatch dashboard, PR forms and commit links | Status window (1), themes, mouse in popups/menus, persistent state, rest of the config schema, provider-specific cross-fork and existing-PR workflows |
