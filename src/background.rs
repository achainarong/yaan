use std::{
    io,
    path::{Path, PathBuf},
    process::{Child, Stdio},
    time::{Duration, Instant},
};

pub struct Fetch {
    interval: Duration,
    next: Instant,
    child: Option<(Child, PathBuf)>,
}

impl Fetch {
    pub fn new(interval: u64) -> Option<Self> {
        if interval == 0 {
            return None;
        }
        let interval = Duration::from_secs(interval.min(86_400));
        Some(Self {
            interval,
            next: Instant::now() + interval,
            child: None,
        })
    }

    pub fn tick(&mut self, root: Option<&Path>) -> io::Result<Option<PathBuf>> {
        let now = Instant::now();
        if let Some((child, path)) = &mut self.child {
            if let Some(status) = child.try_wait()? {
                let path = path.clone();
                self.child = None;
                self.next = now + self.interval;
                crate::diagnostics::record(format_args!("background fetch: {status}"));
                return if status.success() {
                    Ok(Some(path))
                } else {
                    Err(io::Error::other(format!(
                        "Background fetch failed ({status}); use Fetch in the actions menu for details"
                    )))
                };
            }
            return Ok(None);
        }
        if now < self.next {
            return Ok(None);
        }
        self.next = now + self.interval;
        if let Some(root) = root
            && !crate::git::text(root, ["remote"])?.is_empty()
        {
            let child = crate::git::command(root)
                .args(["fetch", "--all", "--quiet", "--no-write-fetch-head"])
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GCM_INTERACTIVE", "never")
                .env("GIT_ASKPASS", "")
                .env("SSH_ASKPASS_REQUIRE", "never")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            self.child = Some((child, root.to_owned()));
        }
        Ok(None)
    }

    pub fn wait(&self) -> Duration {
        if self.child.is_some() {
            Duration::from_millis(100)
        } else {
            self.next.saturating_duration_since(Instant::now())
        }
    }
}

impl Drop for Fetch {
    fn drop(&mut self) {
        if let Some((child, _)) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
