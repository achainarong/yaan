mod actions;
mod background;
mod blame;
mod command_log;
mod commit_form;
mod config;
mod conflicts;
mod custom;
mod dashboard;
mod diagnostics;
mod files;
mod git;
mod git_ui;
mod group_dialog;
mod groups;
mod hosting;
mod identity;
mod keys;
mod log_colors;
mod patch;
mod profiles;
mod profiling;
mod rebase;
mod repository;
mod settings;
mod state;
mod syntax;
mod theme;
mod undo;

use std::{
    error::Error,
    ffi::OsString,
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use clap::{CommandFactory, Parser, ValueEnum};
use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
        EnableFocusChange, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers,
    },
    execute,
    terminal::{EnterAlternateScreen, enable_raw_mode},
};
use ratatui::widgets::ListState;

#[derive(Parser)]
#[command(version, about, disable_version_flag = true)]
struct Args {
    /// Print version
    #[arg(short = 'v', long, action = clap::ArgAction::Version)]
    version: Option<bool>,

    /// Directory to inspect
    #[arg(default_value = ".")]
    directory: PathBuf,

    /// Open a specific Git worktree (alternative to DIRECTORY)
    #[arg(
        short = 'p',
        visible_short_alias = 'w',
        long,
        visible_alias = "work-tree",
        value_name = "DIRECTORY"
    )]
    path: Option<PathBuf>,

    /// Use a Git directory separate from the worktree
    #[arg(short = 'g', long, value_name = "DIRECTORY", conflicts_with_all = ["overview", "dirty", "recursive"])]
    git_dir: Option<PathBuf>,

    /// Show only repositories with local changes or upstream divergence
    #[arg(short, long)]
    dirty: bool,

    /// Scan recursively (default depth: 3; depth counts the .git entry)
    #[arg(short, long, value_name = "DEPTH", num_args = 0..=1, require_equals = true)]
    recursive: Option<Option<usize>>,

    /// Open the workspace dashboard even inside a Git worktree
    #[arg(short, long)]
    overview: bool,

    /// Open the identity profiles view: every repository in the home folder
    /// (also `yaan profiles`)
    #[arg(long, conflicts_with_all = ["git_dir", "session"])]
    profiles: bool,

    /// Open a repository group from the profiles view (Alt+P) as the
    /// workspace, by name
    #[arg(long, value_name = "NAME", conflicts_with_all = ["git_dir", "profiles", "session"])]
    group: Option<String>,

    /// Open the selected repository as a terminal multiplexer session
    #[arg(short, long)]
    session: bool,

    /// Write a starter yaan configuration without overwriting an existing file
    #[arg(short = 'i', long)]
    init_config: bool,

    /// Print the default configuration, or read a specific file when supplied
    #[arg(
        long,
        value_name = "FILE",
        num_args = 0..=1,
        conflicts_with_all = ["use_config_dir", "use_config_file"]
    )]
    config: Option<Option<PathBuf>>,

    /// Read comma-separated YAML config files in order
    #[arg(long, value_name = "FILE", value_delimiter = ',', conflicts_with_all = ["use_config_dir", "init_config"])]
    use_config_file: Vec<PathBuf>,

    /// Read the yaan config from this directory
    #[arg(long, value_name = "DIRECTORY")]
    use_config_dir: Option<PathBuf>,

    /// Print the default configuration
    #[arg(short = 'c', long)]
    print_config: bool,

    /// Print the yaan configuration directory
    #[arg(long)]
    print_config_dir: bool,

    /// Record local diagnostics (subprocess exit status and lifecycle)
    #[arg(long)]
    debug: bool,

    /// Serve CPU and sampled heap profiles on 127.0.0.1:6060 while yaan is running
    #[arg(long)]
    profile: bool,

    /// Follow the debug log in this terminal
    #[arg(short = 'l', long)]
    logs: bool,

    /// Print the path to the debug log
    #[arg(long)]
    print_log_path: bool,

    /// Print a completion script for the given shell
    #[arg(long, value_enum)]
    completion: Option<clap_complete::Shell>,

    /// Open a specific repository panel
    #[arg(long, value_enum)]
    panel: Option<git_ui::View>,

    /// Initial width of the repository detail pane
    #[arg(long, value_enum)]
    screen_mode: Option<repository::ScreenMode>,

    /// Filter repository history, reflog, and stash to this path
    #[arg(short = 'f', long, value_name = "PATH")]
    filter: Option<PathBuf>,

    #[arg(long, hide = true)]
    internal_rebase_todo: Option<PathBuf>,

    #[arg(long, hide = true, num_args = 2)]
    internal_rebase_refs: Vec<PathBuf>,

    #[arg(long, hide = true)]
    internal_git_message: Option<PathBuf>,

    /// Recreate a merge during a rebase: the merge, then its labels.
    #[arg(long, hide = true, num_args = 2..)]
    internal_replay_merge: Vec<String>,
}

fn main() -> ExitCode {
    match run(Args::parse_from(legacy_args(std::env::args_os()))) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("yaan: {error}");
            ExitCode::FAILURE
        }
    }
}

// Preserve `-r 4` and `-r <directory>` as well as `--recursive=4`.
// Clap's optional value would otherwise consume a directory as the depth.
fn legacy_args(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    let mut args = args.into_iter().peekable();
    let mut parsed = Vec::new();
    parsed.extend(args.next());
    if args.peek().is_some_and(|arg| arg == "completion") {
        let command = args.next().unwrap_or_default();
        if args.peek().is_some_and(|arg| {
            arg.to_str()
                .and_then(|shell| clap_complete::Shell::from_str(shell, true).ok())
                .is_some()
        }) {
            parsed.push("--completion".into());
        } else {
            parsed.push(command);
        }
    }
    while let Some(mut arg) = args.next() {
        if arg == "--" {
            parsed.push(arg);
            parsed.extend(args);
            break;
        }
        for (alias, canonical) in [
            ("-cd", "--print-config-dir"),
            ("-ucd", "--use-config-dir"),
            ("-ucf", "--use-config-file"),
            ("-sm", "--screen-mode"),
        ] {
            if arg == alias {
                arg = canonical.into();
                break;
            }
            if let Some(value) = arg
                .to_str()
                .and_then(|arg| arg.strip_prefix(alias))
                .and_then(|arg| arg.strip_prefix('='))
            {
                arg = format!("{canonical}={value}").into();
                break;
            }
        }
        if (arg == "-r" || arg == "--recursive")
            && args
                .peek()
                .and_then(|next| next.to_str())
                .is_some_and(|next| {
                    !next.is_empty() && next.bytes().all(|byte| byte.is_ascii_digit())
                })
            && let Some(depth) = args.next()
        {
            arg.push("=");
            arg.push(depth);
        }
        parsed.push(arg);
    }
    parsed
}

fn run(args: Args) -> Result<(), Box<dyn Error>> {
    if args.print_log_path {
        println!("{}", diagnostics::path()?.display());
        return Ok(());
    }
    if args.logs {
        let path = diagnostics::path()?;
        if !path.is_file() {
            return Err(format!(
                "No debug log at {}; start yaan with --debug first",
                path.display()
            )
            .into());
        }
        let mut command = Command::new("tail");
        command.args(["-n", "100", "-F", "--"]).arg(path);
        return run_command(command).map_err(Into::into);
    }
    if args.debug {
        diagnostics::start()?;
    }
    if let Some(path) = args.internal_rebase_todo {
        return rebase::edit_todo(path).map_err(Into::into);
    }
    if let [state, record] = args.internal_rebase_refs.as_slice() {
        return undo::record_stack(state, record).map_err(Into::into);
    }
    if let [merge, labels @ ..] = args.internal_replay_merge.as_slice() {
        return rebase::replay_merge(merge, labels).map_err(Into::into);
    }
    if let Some(path) = args.internal_git_message {
        return rebase::replace_message(&path).map_err(Into::into);
    }
    if let Some(shell) = args.completion {
        clap_complete::generate(shell, &mut Args::command(), "yaan", &mut io::stdout());
        return Ok(());
    }
    if args.print_config || matches!(args.config, Some(None)) {
        print!("{}", config::Config::template());
        return Ok(());
    }
    let env_config_dir = config::env_directory;
    if args.print_config_dir {
        let path = match args.use_config_dir.or_else(env_config_dir) {
            Some(dir) => dir,
            None => config::Config::directory()?,
        };
        println!("{}", path.display());
        return Ok(());
    }
    let config_file = args.config.flatten();
    if args.init_config {
        let target = config_file.or_else(|| {
            args.use_config_dir
                .or_else(env_config_dir)
                .map(|dir| dir.join("config"))
        });
        println!(
            "Created {}",
            config::Config::init(target.as_deref())?.display()
        );
        return Ok(());
    }
    let config_source = if let Some(file) = config_file {
        config::Source::File(file)
    } else if !args.use_config_file.is_empty() {
        config::Source::Layers(args.use_config_file)
    } else if let Some(dir) = args.use_config_dir {
        config::Source::Directory(dir)
    } else {
        config::Source::from_environment()
    };
    let mut config = Rc::new(config_source.load()?);
    let panel_alias = args
        .directory
        .to_str()
        .and_then(|value| match value {
            "status" => Some(None),
            "branch" => Some(Some(git_ui::View::Branches)),
            "log" => Some(Some(git_ui::View::Commits)),
            "stash" => Some(Some(git_ui::View::Stash)),
            _ => None,
        })
        .filter(|_| args.path.is_some() || !args.directory.exists());
    // `yaan profiles` opens the profiles view of the current folder, as
    // `yaan status` opens a panel.
    let profiles_alias = args.directory == Path::new("profiles")
        && (args.path.is_some() || !args.directory.exists());
    let profiles_view = args.profiles || profiles_alias;
    let target = args.path.as_deref().unwrap_or_else(|| {
        if panel_alias.is_some() || profiles_alias {
            Path::new(".")
        } else {
            &args.directory
        }
    });
    let panel = args
        .panel
        .or_else(|| args.filter.as_ref().map(|_| git_ui::View::Commits))
        .or_else(|| panel_alias.flatten());
    let directory = match target.canonicalize() {
        Ok(directory) => directory,
        // The shell's folder was deleted (and maybe made again) while it
        // stood in it: `.` is gone, but the path it had may exist again.
        Err(error) if target == Path::new(".") && error.kind() == io::ErrorKind::NotFound => {
            std::env::var_os("PWD")
                .map(PathBuf::from)
                .and_then(|pwd| pwd.canonicalize().ok())
                .ok_or_else(|| {
                    io::Error::other(
                        "the current folder was deleted; cd into a folder that exists and try again",
                    )
                })?
        }
        Err(error) => {
            return Err(io::Error::new(error.kind(), format!("{}: {error}", target.display())).into());
        }
    };
    if !directory.is_dir() {
        return Err(format!("{} is not a directory", directory.display()).into());
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("an interactive terminal is required".into());
    }

    // `git --version` only proves Git runs; check it alongside the first
    // repository lookup instead of before it.
    let git_check = std::thread::spawn(git::check);
    let checked_git = move || -> Result<(), Box<dyn Error>> {
        git_check
            .join()
            .map_err(|_| "cannot run git")?
            .map_err(Into::into)
    };
    if let Some(git_dir) = &args.git_dir {
        git::use_explicit_repo(directory.clone(), git_dir.canonicalize()?)?;
    }
    let recursive = args
        .recursive
        .or_else(|| (config.recursive && args.git_dir.is_none()).then_some(None))
        .map(|depth| depth.unwrap_or(config.max_depth));
    let dirty = args.dirty || (config.dirty && args.git_dir.is_none());
    let group = args
        .group
        .as_deref()
        .map(profiles::find_group)
        .transpose()?;
    let lookup =
        (!(args.overview || profiles_view || group.is_some() || dirty || recursive.is_some()))
            .then(|| git::worktree(&directory));
    // A missing Git explains a failed lookup better than the lookup does.
    checked_git()?;
    let mut root = lookup.transpose()?.flatten();
    // A workspace holding a single repository opens it directly; the
    // overview only helps when there is something to choose between.
    if root.is_none()
        && !args.overview
        && !profiles_view
        && group.is_none()
        && !args.dirty
        && args.git_dir.is_none()
    {
        let scan = git::Scan {
            recursive,
            max_depth: config.max_depth,
            jobs: config.jobs,
        };
        if let (repos, _) = git::scan(&directory, scan)
            && let [repo] = repos.as_slice()
        {
            root = Some(repo.path.clone());
        }
    }
    if args.git_dir.is_some() && root.is_none() {
        return Err("the specified Git directory could not be opened as a worktree".into());
    }
    if let Some(root) = &root {
        if args.session {
            return run_command(config.session(root)).map_err(Into::into);
        }
        if let Some(command) = viewer(&config, root) {
            return run_command(command).map_err(Into::into);
        }
    }
    if args.profile {
        profiling::start()?;
    }
    let (mut dashboard, mut repository) = match root {
        Some(root) => (
            None,
            Some(repository::Repository::new(
                root,
                panel,
                args.filter,
                Rc::clone(&config),
                args.screen_mode,
            )),
        ),
        None => (
            Some(match group {
                Some((name, repos)) => dashboard::Dashboard::group(name, repos, Rc::clone(&config)),
                None => dashboard::Dashboard::new(
                    directory,
                    recursive,
                    dirty,
                    Rc::clone(&config),
                    args.session,
                ),
            }),
            None,
        ),
    };
    if let Some(repository) = &mut repository {
        repository.standalone = true;
    }
    let mut terminal = match ratatui::try_init() {
        Ok(terminal) => terminal,
        Err(error) => {
            let _ = ratatui::try_restore();
            return Err(error.into());
        }
    };
    let result = (|| -> io::Result<()> {
        let _event_modes = EventModes;
        execute!(io::stdout(), EnableBracketedPaste, EnableFocusChange)?;
        if config.mouse_events {
            MOUSE.store(true, Ordering::Relaxed);
            execute!(io::stdout(), EnableMouseCapture)?;
        }
        settings::apply_saved();
        // The settings modal (Alt+S), over whatever screen is open.
        let mut settings: Option<settings::Settings> = None;
        // The profiles view (Alt+P), in place of whatever screen is open.
        let mut profile_view = profiles_view.then(|| open_profiles(repository.as_ref(), &config));
        let mut fetch = None;
        let mut fetch_interval = 0;
        let mut refresh_interval = Duration::ZERO;
        let mut next_refresh = Instant::now();
        let mut last_draw: Option<Instant> = None;
        loop {
            let active_config = repository
                .as_ref()
                .map_or(config.as_ref(), |repo| repo.config());
            if active_config.fetch_interval != fetch_interval {
                fetch_interval = active_config.fetch_interval;
                fetch = background::Fetch::new(fetch_interval);
            }
            let refresh = Duration::from_secs(active_config.refresh_interval.min(86_400));
            if refresh_interval != refresh {
                refresh_interval = refresh;
                next_refresh = Instant::now() + refresh;
            }
            if let Some(repository) = &mut repository {
                repository.tick_command_log();
                repository.tick_previews();
            }
            if let Some(dashboard) = &mut dashboard {
                dashboard.tick();
            }
            if let Some(view) = &mut profile_view {
                view.tick();
            }
            if let Some(fetch) = &mut fetch {
                let result = fetch.tick(repository.as_ref().map(repository::Repository::root));
                if let Some(repo) = &mut repository {
                    match result {
                        Ok(Some(path)) if repo.root() == path => repo.finish_background_fetch(),
                        Err(error) => repo.background_error(error),
                        _ => {}
                    }
                }
            }
            if !refresh_interval.is_zero() && Instant::now() >= next_refresh {
                next_refresh = Instant::now() + refresh_interval;
                if let Some(view) = &mut profile_view {
                    view.refresh_if_idle();
                } else if let Some(repository) = &mut repository {
                    repository.refresh_if_idle();
                } else if let Some(dashboard) = &mut dashboard {
                    dashboard.refresh_if_idle();
                }
            }
            // With more input already queued (a held key, a wheel burst),
            // handle it before drawing, so the screen keeps up and stops
            // when the keys stop. A frame still goes out every 50 ms.
            let behind = event::poll(Duration::ZERO)?
                && last_draw.is_some_and(|at| at.elapsed() < Duration::from_millis(50));
            if !behind {
                terminal.draw(|frame| {
                    if let Some(view) = &mut profile_view {
                        view.draw(frame);
                    } else if let Some(repository) = &mut repository {
                        repository.draw(frame);
                    } else if let Some(dashboard) = &mut dashboard {
                        dashboard.draw(frame);
                    }
                    if let Some(settings) = &mut settings {
                        settings.draw(frame);
                    }
                })?;
                last_draw = Some(Instant::now());
            }

            let busy = dashboard.as_ref().is_some_and(dashboard::Dashboard::busy)
                || profile_view
                    .as_ref()
                    .is_some_and(profiles::ProfilesView::busy);
            let scanning = (repository.is_none()
                && dashboard
                    .as_ref()
                    .is_some_and(dashboard::Dashboard::scanning))
                || profile_view
                    .as_ref()
                    .is_some_and(profiles::ProfilesView::scanning);
            let logging = repository
                .as_ref()
                .is_some_and(repository::Repository::running_command);
            let interval = [
                (busy || scanning).then_some(Duration::from_millis(100)),
                (repository.is_none()
                    && dashboard
                        .as_ref()
                        .is_some_and(dashboard::Dashboard::preview_pending))
                .then_some(Duration::from_millis(20)),
                logging.then_some(Duration::from_millis(40)),
                repository
                    .as_ref()
                    .is_some_and(repository::Repository::countdown)
                    .then_some(Duration::from_millis(100)),
                repository
                    .as_ref()
                    .is_some_and(repository::Repository::preview_pending)
                    .then_some(Duration::from_millis(20)),
                (!refresh_interval.is_zero())
                    .then(|| next_refresh.saturating_duration_since(Instant::now())),
                fetch.as_ref().map(background::Fetch::wait),
            ]
            .into_iter()
            .flatten()
            .min();
            if let Some(interval) = interval
                && !event::poll(interval)?
            {
                continue;
            }
            let event = event::read()?;
            if matches!(event, Event::FocusGained)
                || matches!(event, Event::Key(key) if key.kind != KeyEventKind::Release && control(key, 'r'))
            {
                match config_source.load() {
                    Ok(next) if next != *config => {
                        config = Rc::new(next);
                        if let Some(dashboard) = &mut dashboard {
                            dashboard.set_config(Rc::clone(&config));
                        }
                    }
                    Err(error) => {
                        if let Some(repository) = &mut repository {
                            repository.config_error(error);
                        } else if let Some(dashboard) = &mut dashboard {
                            dashboard.config_error(error);
                        }
                        continue;
                    }
                    Ok(_) => {}
                }
                if let Some(repository) = &mut repository
                    && !repository.reload_config(&config, false)
                {
                    continue;
                }
                if matches!(event, Event::FocusGained) {
                    if let Some(view) = &mut profile_view {
                        view.refresh_if_idle();
                    } else if let Some(repository) = &mut repository {
                        repository.refresh_if_idle();
                    } else if let Some(dashboard) = &mut dashboard {
                        dashboard.refresh_if_idle();
                    }
                    continue;
                }
            }
            if let Some(open) = &mut settings {
                let outcome = match event {
                    Event::Key(key) if key.kind != KeyEventKind::Release => open.handle(key),
                    Event::Mouse(mouse) => open.mouse(mouse),
                    _ => settings::Outcome::Stay,
                };
                if outcome == settings::Outcome::Close {
                    settings = None;
                }
                continue;
            }
            if let Event::Key(key) = event
                && key.kind != KeyEventKind::Release
                && settings::is_open_key(key)
            {
                settings = Some(settings::Settings::open());
                continue;
            }
            if let Event::Key(key) = event
                && key.kind != KeyEventKind::Release
                && profile_view.is_none()
            {
                let typing = repository.as_ref().map_or_else(
                    || {
                        dashboard
                            .as_ref()
                            .is_some_and(dashboard::Dashboard::editing)
                    },
                    repository::Repository::editing,
                );
                if profiles::is_open_key(key) || (!typing && profiles::is_option_key(key)) {
                    profile_view = Some(open_profiles(repository.as_ref(), &config));
                    continue;
                }
            }
            if let Some(view) = &mut profile_view {
                let outcome = match event {
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        if control(key, 'c') && !view.busy() {
                            break;
                        }
                        view.handle(key)
                    }
                    Event::Paste(text) => {
                        view.paste(&text);
                        profiles::Outcome::Stay
                    }
                    _ => profiles::Outcome::Stay,
                };
                match outcome {
                    profiles::Outcome::Stay => {}
                    profiles::Outcome::Quit => break,
                    profiles::Outcome::OpenGroup(name, repos) => {
                        profile_view = None;
                        repository = None;
                        dashboard =
                            Some(dashboard::Dashboard::group(name, repos, Rc::clone(&config)));
                    }
                    profiles::Outcome::Close => {
                        profile_view = None;
                        if let Some(repository) = &mut repository {
                            repository.refresh_if_idle();
                        } else if let Some(dashboard) = &mut dashboard {
                            dashboard.refresh_if_idle();
                        }
                    }
                }
                continue;
            }
            let key = match event {
                Event::Key(key) => key,
                Event::Mouse(mouse) => {
                    let key = if let Some(repository) = &mut repository {
                        repository.mouse(mouse)
                    } else {
                        dashboard
                            .as_mut()
                            .and_then(|dashboard| dashboard.mouse(mouse))
                    };
                    match key {
                        Some(key) => key,
                        None => continue,
                    }
                }
                Event::Paste(text) => {
                    if let Some(repository) = &mut repository {
                        repository.paste(&text);
                    } else if let Some(dashboard) = &mut dashboard {
                        dashboard.paste(&text);
                    }
                    continue;
                }
                _ => continue,
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            if control(key, 'c') {
                if logging && let Some(repository) = &mut repository {
                    repository.cancel_command();
                    continue;
                }
                if !busy {
                    break;
                }
            }
            let editing = repository.as_ref().map_or_else(
                || {
                    dashboard
                        .as_ref()
                        .is_some_and(dashboard::Dashboard::editing)
                },
                repository::Repository::editing,
            );
            let active_config = repository
                .as_ref()
                .map_or(config.as_ref(), |repo| repo.config());
            let Some(key) = active_config.binding(repository.is_none(), editing, key) else {
                continue;
            };
            if let Some(current) = &mut repository {
                let previous_root = current.root().to_owned();
                if current.handle(key) {
                    let root = current.root().to_owned();
                    repository = None;
                    if let Some(dashboard) = &mut dashboard {
                        dashboard.return_from(&root);
                    } else {
                        break;
                    }
                } else if current.root() != previous_root {
                    current.reload_config(&config, true);
                } else if current.take_settings_request() {
                    settings = Some(settings::Settings::open());
                } else if let Some((command, success)) = current.take_foreground() {
                    let result = run_foreground(&mut terminal, command)?;
                    current.finish_foreground(result, &success);
                }
            } else if let Some(dashboard) = &mut dashboard {
                if !editing && settings::is_option_key(key) {
                    settings = Some(settings::Settings::open());
                    continue;
                }
                match dashboard.handle(key) {
                    dashboard::Action::Open(path) => {
                        repository = Some(repository::Repository::new(
                            path,
                            panel,
                            None,
                            Rc::clone(&config),
                            args.screen_mode,
                        ));
                    }
                    dashboard::Action::Run(command) => {
                        let result = run_foreground(&mut terminal, command)?;
                        dashboard.return_from_tool(result);
                    }
                    dashboard::Action::Quit => break,
                    dashboard::Action::Stay => {}
                }
            }
        }
        Ok(())
    })();
    let restore = ratatui::try_restore();
    diagnostics::record(format_args!(
        "yaan exited; event loop success={}",
        result.is_ok()
    ));
    result?;
    restore?;
    Ok(())
}

/// The profiles view: every repository under the home folder, with the
/// open repository selected.
fn open_profiles(
    repository: Option<&repository::Repository>,
    config: &config::Config,
) -> profiles::ProfilesView {
    profiles::ProfilesView::new(
        repository.map(|repository| repository.root().to_owned()),
        config.jobs,
    )
}

fn viewer(config: &config::Config, path: &Path) -> Option<Command> {
    match config.view.as_slice() {
        [] => None,
        [program] if program == "yaan" => None,
        _ => config::tool(&config.view, path),
    }
}

fn run_command(mut command: Command) -> io::Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let status = command
        .status()
        .map_err(|error| io::Error::other(format!("{program}: {error}")))?;
    diagnostics::record(format_args!("foreground command: {status}"));
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{program} exited with {status}")))
    }
}

fn run_foreground(
    terminal: &mut ratatui::DefaultTerminal,
    command: Command,
) -> io::Result<io::Result<()>> {
    execute!(
        io::stdout(),
        DisableFocusChange,
        DisableBracketedPaste,
        DisableMouseCapture
    )?;
    ratatui::try_restore()?;
    let result = run_command(command);
    enable_raw_mode()?;
    execute!(
        io::stdout(),
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableFocusChange
    )?;
    if MOUSE.load(Ordering::Relaxed) {
        execute!(io::stdout(), EnableMouseCapture)?;
    }
    terminal.clear()?;
    Ok(result)
}

/// Whether mouse capture is on, so it can be restored after a foreground
/// command hands the terminal back.
static MOUSE: AtomicBool = AtomicBool::new(false);

struct EventModes;

impl Drop for EventModes {
    fn drop(&mut self) {
        let _ = execute!(
            io::stdout(),
            DisableFocusChange,
            DisableBracketedPaste,
            DisableMouseCapture
        );
    }
}

fn append_paste(input: &mut String, text: &str) {
    for (index, word) in text.split_whitespace().enumerate() {
        if index > 0 {
            input.push(' ');
        }
        input.extend(word.chars().filter(|ch| !ch.is_control()));
    }
}

fn control(key: KeyEvent, character: char) -> bool {
    key.code == KeyCode::Char(character) && key.modifiers.contains(KeyModifiers::CONTROL)
}

/// A footer of key hints, most important first: as many as fit in `width`
/// columns, always ending with `? help` so the rest stays one key away.
fn fit_keys(keys: &[&str], width: u16) -> String {
    use unicode_width::UnicodeWidthStr;
    const HELP: &str = "? help";
    let width = usize::from(width);
    let mut line = String::new();
    for key in keys {
        let candidate = format!("{line} {key} ·");
        if candidate.width() + HELP.len() + 1 > width {
            break;
        }
        line = candidate;
    }
    format!("{line} {HELP}")
}

fn typed_character(key: KeyEvent) -> Option<char> {
    if let KeyCode::Char(ch) = key.code
        && !ch.is_control()
        && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return Some(ch);
    }
    None
}

#[derive(Default)]
struct Navigation {
    state: ListState,
    pending_g: bool,
    /// A Vim count typed before a motion, such as the 12 in `12j`.
    count: Option<usize>,
    /// Rows the list showed when last drawn, for paging with `,` and `.`.
    page: usize,
}

impl Navigation {
    fn select(&mut self, index: usize, len: usize) {
        self.state
            .select(len.checked_sub(1).map(|last| index.min(last)));
    }

    /// Record the list's visible height (inside its borders) when drawn.
    fn set_page(&mut self, area_height: u16) {
        self.page = usize::from(area_height.saturating_sub(2)).max(1);
    }

    /// Handle Vim motions with an optional count: `12j`, `5k`, `20G`,
    /// `20gg`, `gg`, and `G`, plus LazyGit's paging keys: `,` and `.` move a
    /// page up or down, `<` and `>` (or Home and End) go to the top or
    /// bottom. Returns whether the key was used.
    fn handle(&mut self, key: KeyEvent, len: usize) -> bool {
        let pending_g = std::mem::take(&mut self.pending_g);
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            self.count = None;
            return false;
        }
        if let KeyCode::Char(digit @ '0'..='9') = key.code
            && (digit != '0' || self.count.is_some())
        {
            let value = digit.to_digit(10).unwrap_or_default() as usize;
            self.count = Some(
                self.count
                    .unwrap_or_default()
                    .saturating_mul(10)
                    .saturating_add(value),
            );
            return true;
        }
        let count = self.count.take();
        let steps = count.unwrap_or(1);
        let current = self.state.selected().unwrap_or_default();
        // With a count, G and gg go to that line (counting from 1).
        let line = count.map(|line| line.saturating_sub(1));
        let page = if self.page == 0 { 10 } else { self.page };
        let next = match key.code {
            KeyCode::Up | KeyCode::Char('k') => current.saturating_sub(steps),
            KeyCode::Down | KeyCode::Char('j') => current.saturating_add(steps),
            KeyCode::Char(',') => current.saturating_sub(page.saturating_mul(steps)),
            KeyCode::Char('.') => current.saturating_add(page.saturating_mul(steps)),
            KeyCode::Home | KeyCode::Char('<') => 0,
            KeyCode::End | KeyCode::Char('>') => len.saturating_sub(1),
            KeyCode::Char('G') => line.unwrap_or(len.saturating_sub(1)),
            KeyCode::Char('g') if pending_g => line.unwrap_or(0),
            KeyCode::Char('g') => {
                self.pending_g = true;
                self.count = count;
                return true;
            }
            _ => return false,
        };
        self.select(next, len);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recursive_switch_keeps_legacy_optional_depth_syntax() {
        for (flags, depth) in [
            (vec!["-r"], None),
            (vec!["-r", "5"], Some(5)),
            (vec!["--recursive"], None),
            (vec!["--recursive=7"], Some(7)),
        ] {
            let args = ["yaan"]
                .into_iter()
                .chain(flags)
                .chain(["workspace"])
                .map(OsString::from);
            let args = Args::try_parse_from(legacy_args(args)).unwrap();
            assert_eq!(args.recursive, Some(depth));
            assert_eq!(args.directory, PathBuf::from("workspace"));
        }
    }

    #[test]
    fn help_and_version_are_available_without_a_terminal() {
        for (flag, kind) in [
            ("--help", clap::error::ErrorKind::DisplayHelp),
            ("-v", clap::error::ErrorKind::DisplayVersion),
            ("--version", clap::error::ErrorKind::DisplayVersion),
        ] {
            let Err(error) = Args::try_parse_from(["yaan", flag]) else {
                panic!("{flag} did not exit after displaying information");
            };
            assert_eq!(error.kind(), kind);
        }
    }
}

/// What a mouse event did to a list drawn with a border in `area`.
#[derive(PartialEq, Eq, Debug)]
enum ListMouse {
    /// Not a click or wheel, or the list is empty.
    Ignored,
    /// The wheel or a click moved the selection.
    Moved,
    /// A click on the row that was already selected: choose it.
    Chosen,
    /// A click outside the list's box.
    Outside,
}

/// Mouse handling shared by menus and popups: the wheel moves the
/// selection three rows, a click selects a row, and clicking the selected
/// row again chooses it.
fn list_mouse(
    nav: &mut Navigation,
    area: ratatui::layout::Rect,
    len: usize,
    event: event::MouseEvent,
) -> ListMouse {
    use crossterm::event::{MouseButton, MouseEventKind};
    let inside = area.contains(ratatui::layout::Position {
        x: event.column,
        y: event.row,
    });
    match event.kind {
        MouseEventKind::ScrollDown | MouseEventKind::ScrollUp if inside => {
            let current = nav.state.selected().unwrap_or_default();
            let next = if event.kind == MouseEventKind::ScrollDown {
                current.saturating_add(3)
            } else {
                current.saturating_sub(3)
            };
            nav.select(next, len);
            ListMouse::Moved
        }
        MouseEventKind::Down(MouseButton::Left) if !inside => ListMouse::Outside,
        MouseEventKind::Down(MouseButton::Left) => {
            let Some(row) = event.row.checked_sub(area.y + 1) else {
                return ListMouse::Ignored;
            };
            if row >= area.height.saturating_sub(2) {
                return ListMouse::Ignored;
            }
            let index = nav.state.offset() + usize::from(row);
            if index >= len {
                return ListMouse::Ignored;
            }
            if nav.state.selected() == Some(index) {
                ListMouse::Chosen
            } else {
                nav.select(index, len);
                ListMouse::Moved
            }
        }
        _ => ListMouse::Ignored,
    }
}
