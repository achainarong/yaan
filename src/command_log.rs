use std::{
    io::{self, Read},
    process::{Child, Command, ExitStatus, Output},
    time::{Duration, Instant},
};

use ansi_to_tui::IntoText;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::Rect,
    text::Text,
    widgets::{Block, Paragraph},
};

use crate::custom::{Invocation, PopupTitle};

const LOG_LIMIT: usize = 256 * 1024;
const READ_BUDGET: usize = 64 * 1024;

#[derive(Default)]
pub struct Log {
    pending: Option<Pending>,
    output: Vec<u8>,
    offset: Option<usize>,
    page: usize,
    pub visible: bool,
}

struct Pending {
    process: Process,
    stream: bool,
    capture: Vec<u8>,
    popup: Option<(String, Option<PopupTitle>)>,
    loading_text: String,
    check_for_conflicts: bool,
    success: Option<String>,
    started: Instant,
}

pub struct Completion {
    pub result: io::Result<()>,
    pub popup: Option<(String, String)>,
    pub check_for_conflicts: bool,
    pub success: Option<String>,
}

/// Braille spinner frames for running commands.
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

impl Log {
    /// The loading text with a spinner and animated dots, such as
    /// `⠹ Pushing main..`, while a command runs.
    pub fn animated_loading_text(&self) -> Option<String> {
        let pending = self.pending.as_ref()?;
        let elapsed = pending.started.elapsed().as_millis();
        let spinner = SPINNER[(elapsed / 80) as usize % SPINNER.len()];
        let dots = 1 + (elapsed / 400) as usize % 3;
        Some(format!(
            "{spinner} {}{:<3}",
            crate::git::label(&pending.loading_text),
            ".".repeat(dots)
        ))
    }

    pub fn running(&self) -> bool {
        self.pending.is_some()
    }

    pub fn start(&mut self, invocation: Invocation, show_log: bool) -> io::Result<()> {
        let stream = matches!(invocation.output.as_str(), "log" | "logWithPty");
        let process = Process::spawn(invocation.command, invocation.output == "logWithPty")?;
        if stream {
            if !self.output.is_empty() {
                self.append(b"\n");
            }
            self.append(format!("$ {}\n", crate::git::label(&invocation.script)).as_bytes());
            self.visible = show_log;
            self.offset = None;
        }
        self.pending = Some(Pending {
            process,
            stream,
            capture: Vec::new(),
            popup: (invocation.output == "popup")
                .then_some((invocation.script, invocation.popup_title)),
            loading_text: invocation.loading_text,
            check_for_conflicts: invocation.check_for_conflicts,
            success: invocation.success,
            started: Instant::now(),
        });
        Ok(())
    }

    pub fn tick(&mut self) -> Option<Completion> {
        let mut pending = self.pending.take()?;
        let result = pending.process.read(|bytes| {
            if pending.stream {
                self.append(bytes);
            } else {
                pending.capture.extend_from_slice(bytes);
                let excess = pending.capture.len().saturating_sub(LOG_LIMIT);
                pending.capture.drain(..excess);
            }
        });
        let mut result = match result {
            Ok(None) => {
                self.pending = Some(pending);
                return None;
            }
            Ok(Some(status)) => {
                crate::diagnostics::record(format_args!("custom command: {status}"));
                if pending.stream {
                    self.append(format!("\n[{status}]\n").as_bytes());
                }
                if status.success() {
                    Ok(())
                } else {
                    let output = String::from_utf8_lossy(&pending.capture);
                    let output = output.trim();
                    Err(io::Error::other(if output.is_empty() {
                        format!("Custom command: {status}")
                    } else {
                        output.to_owned()
                    }))
                }
            }
            Err(error) => Err(error),
        };
        let check_for_conflicts = pending.check_for_conflicts && result.is_err();
        let mut popup = None;
        if result.is_ok()
            && let Some((script, template)) = pending.popup
        {
            match template.map_or(Ok(script), PopupTitle::resolve) {
                Ok(title) => {
                    let output = String::from_utf8_lossy(&pending.capture);
                    let text = if output.trim().is_empty() {
                        "(No output)".to_owned()
                    } else {
                        output.into_owned()
                    };
                    popup = Some((title, text));
                }
                Err(error) => result = Err(error),
            }
        }
        Some(Completion {
            result,
            popup,
            check_for_conflicts,
            success: pending.success,
        })
    }

    pub fn cancel(&mut self) {
        if let Some(pending) = &mut self.pending {
            pending.process.interrupt();
        }
    }

    pub fn run_git(&mut self, command: &mut Command, label: &str) -> io::Result<Vec<u8>> {
        let output = command.output();
        self.record(label, output)
    }

    /// Log a Git command that ran elsewhere, such as on a background
    /// thread, and check its result.
    pub fn record(&mut self, label: &str, output: io::Result<Output>) -> io::Result<Vec<u8>> {
        self.append(format!("\n$ {}\n", crate::git::label(label)).as_bytes());
        match output {
            Ok(output) => {
                for bytes in [&output.stdout, &output.stderr] {
                    if !bytes.is_empty() {
                        self.append(bytes);
                        if !bytes.ends_with(b"\n") {
                            self.append(b"\n");
                        }
                    }
                }
                self.append(format!("[{}]\n", output.status).as_bytes());
                crate::git::checked(output)
            }
            Err(error) => {
                self.append(format!("[{error}]\n").as_bytes());
                Err(error)
            }
        }
    }

    fn append(&mut self, bytes: &[u8]) {
        self.output.extend_from_slice(bytes);
        let excess = self.output.len().saturating_sub(LOG_LIMIT);
        if excess != 0 {
            let boundary = self.output[excess..excess + 1024]
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(excess, |index| excess + index + 1);
            if let Some(offset) = &mut self.offset {
                let removed = self.output[..boundary]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count();
                *offset = offset.saturating_sub(removed);
            }
            self.output.drain(..boundary);
        }
    }

    pub fn handle(&mut self, key: KeyEvent) {
        let end = self
            .output
            .split(|&byte| byte == b'\n')
            .count()
            .saturating_sub(self.page);
        let offset = self.offset.unwrap_or(end);
        self.offset = match key.code {
            KeyCode::Esc | KeyCode::Char('@' | 'q') => {
                self.visible = false;
                return;
            }
            KeyCode::Up | KeyCode::Char('k') => Some(offset.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => (offset + 1 < end).then_some(offset + 1),
            KeyCode::PageUp => Some(offset.saturating_sub(self.page)),
            KeyCode::PageDown => (offset + self.page < end).then_some(offset + self.page),
            KeyCode::Home | KeyCode::Char('g') => Some(0),
            KeyCode::End | KeyCode::Char('G') => None,
            _ => return,
        };
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.page = usize::from(area.height.saturating_sub(2)).max(1);
        let output = String::from_utf8_lossy(&self.output);
        // PTY output uses CRLF. A lone CR redraws the current progress line.
        let output = output
            .lines()
            .map(|line| {
                line.trim_end_matches('\r')
                    .rsplit('\r')
                    .next()
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join("\n");
        let text = output.as_bytes().into_text().unwrap_or_else(|_| {
            Text::from(
                output
                    .lines()
                    .map(crate::git::label)
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        });
        let end = text.lines.len().saturating_sub(self.page);
        let first = self.offset.unwrap_or(end).min(end);
        let title = if self.running() {
            " Command log · running · Ctrl+C cancel · Esc hide "
        } else {
            " Command log · Esc hide "
        };
        frame.render_widget(
            Paragraph::new(Text::from(
                text.lines
                    .into_iter()
                    .skip(first)
                    .take(self.page)
                    .collect::<Vec<_>>(),
            ))
            .block(Block::bordered().title(title)),
            area,
        );
    }
}

struct Process {
    child: Child,
    reader: Box<dyn Read>,
    pty: bool,
    eof: bool,
    status: Option<ExitStatus>,
    interrupted: Option<Instant>,
}

impl Process {
    #[cfg(unix)]
    fn spawn(mut command: Command, pty: bool) -> io::Result<Self> {
        use std::{
            fs::File,
            os::fd::{AsRawFd, FromRawFd},
            os::unix::process::CommandExt,
            process::Stdio,
        };

        let reader: Box<dyn Read> = if pty {
            let (mut master, mut slave) = (-1, -1);
            let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
            let mut size = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // openpty initializes both descriptors on success.
            if unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &raw mut size,
                )
            } == -1
            {
                return Err(io::Error::last_os_error());
            }
            // These newly opened descriptors are owned by this process.
            let (master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
            for fd in [master.as_raw_fd(), slave.as_raw_fd()] {
                if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
                    return Err(io::Error::last_os_error());
                }
            }
            nonblocking(master.as_raw_fd())?;
            command
                .stdin(slave.try_clone()?)
                .stdout(slave.try_clone()?)
                .stderr(slave);
            // The child has its own session and a controlling terminal, without
            // taking over yaan's terminal. Only async-signal-safe calls run here.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            Box::new(master)
        } else {
            let (reader, writer) = io::pipe()?;
            nonblocking(reader.as_raw_fd())?;
            command
                .stdin(Stdio::null())
                .stdout(writer.try_clone()?)
                .stderr(writer)
                .process_group(0);
            Box::new(reader)
        };
        let child = command.spawn()?;
        Ok(Self {
            child,
            reader,
            pty,
            eof: false,
            status: None,
            interrupted: None,
        })
    }

    #[cfg(not(unix))]
    fn spawn(_command: Command, _pty: bool) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Streaming custom commands require Unix",
        ))
    }

    fn read(&mut self, mut append: impl FnMut(&[u8])) -> io::Result<Option<ExitStatus>> {
        if self.status.is_none() {
            self.status = self.child.try_wait()?;
        }
        if self
            .interrupted
            .is_some_and(|time| time.elapsed() >= Duration::from_secs(1))
        {
            self.kill();
        }
        let mut buffer = [0; 8192];
        let mut remaining = READ_BUDGET;
        while !self.eof && remaining > 0 {
            match self.reader.read(&mut buffer) {
                Ok(0) => self.eof = true,
                Ok(size) => {
                    append(&buffer[..size]);
                    remaining -= size;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                #[cfg(unix)]
                Err(error) if self.pty && error.raw_os_error() == Some(libc::EIO) => {
                    self.eof = true
                }
                Err(error) => return Err(error),
            }
        }
        // Once the shell exits, drain available output without waiting for
        // background descendants that inherited its output descriptors.
        Ok(self.status)
    }

    fn interrupt(&mut self) {
        if self.interrupted.replace(Instant::now()).is_some() {
            self.kill();
        } else {
            #[cfg(unix)]
            // Both spawn paths make the child's PID its process group ID.
            unsafe {
                libc::kill(-(self.child.id() as libc::pid_t), libc::SIGTERM);
            }
        }
    }

    fn kill(&mut self) {
        if self.status.is_none() {
            #[cfg(unix)]
            // Both spawn paths make the child's PID its process group ID.
            unsafe {
                libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL);
            }
            let _ = self.child.kill();
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill();
        let _ = self.child.wait();
    }
}

#[cfg(unix)]
fn nonblocking(fd: std::os::fd::RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn streams_pipe_and_pty_before_the_command_exits() {
        let directory = tempfile::tempdir().unwrap();
        let script = "if [ -t 0 ] && [ -t 1 ] && [ -t 2 ]; then echo tty; else echo pipe; fi; \
                      while [ ! -f go ]; do sleep 0.02; done; printf 'last line' >&2";
        for (pty, expected) in [(false, "pipe"), (true, "tty")] {
            let mut process = Process::spawn(crate::custom::shell(directory.path(), script), pty)
                .expect("start streaming command");
            let mut observed = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(5);
            while observed.is_empty() {
                assert!(Instant::now() < deadline, "no live output before timeout");
                assert!(
                    process
                        .read(|bytes| observed.extend_from_slice(bytes))
                        .unwrap()
                        .is_none()
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(String::from_utf8_lossy(&observed).trim(), expected);
            let gate = directory.path().join("go");
            std::fs::write(&gate, []).unwrap();
            loop {
                assert!(Instant::now() < deadline, "command did not exit");
                if let Some(status) = process
                    .read(|bytes| observed.extend_from_slice(bytes))
                    .unwrap()
                {
                    assert!(status.success());
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(observed.ends_with(b"last line"));
            std::fs::remove_file(gate).unwrap();
        }
    }
}
