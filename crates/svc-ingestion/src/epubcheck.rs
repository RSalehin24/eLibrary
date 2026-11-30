//! Runs epubcheck on a finished EPUB (builder README, "Validation gate" 5, REQ-ING-026): the last
//! check before a package may be published, run inside the worker with its own Java (D-47). A
//! package with an error is `Failed` and never published; epubcheck itself being unavailable is an
//! error of the run, not a verdict on the book. Epubcheck 5.4.0 accepts a compressed `mimetype`
//! entry (S-04), which the in-process audit and the package writer cover.
//!
//! The process is bounded: a heap limit, a time limit after which it is killed, and its output
//! goes to files of the work directory (never an unbounded pipe) and is read back truncated.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// Largest part of epubcheck's report kept (bytes).
pub const MAX_REPORT_BYTES: u64 = 16 * 1024;
const POLL: Duration = Duration::from_millis(50);

/// How to run epubcheck.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checker {
    /// The `java` executable.
    pub java: PathBuf,
    pub jar: PathBuf,
    /// `-Xmx` in megabytes (S-04: 256 holds a 29 MB book).
    pub heap_mb: u32,
    pub timeout: Duration,
}

/// What epubcheck said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Passed,
    /// Exit status other than 0, with the start of its report.
    Failed {
        exit: Option<i32>,
        report: String,
    },
    /// Killed after the time limit.
    TimedOut,
}

/// Why epubcheck could not be run at all.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("cannot start `{0}`")]
    Start(String),
    #[error("the work directory or the report could not be used")]
    Files,
}

impl Checker {
    /// Runs epubcheck on `epub`; `work` is a directory this run may write its report into.
    ///
    /// # Errors
    /// [`RunError`] when Java cannot be started or the report files cannot be used.
    pub fn check(&self, epub: &Path, work: &Path) -> Result<Verdict, RunError> {
        let out_path = work.join("epubcheck.out");
        let mut child = self.start(epub, &out_path)?;
        let finished = wait_until(&mut child, Instant::now() + self.timeout)?;
        match finished {
            Some(status) => verdict_of(status, &out_path),
            None => Ok(kill(&mut child)),
        }
    }

    /// Starts the process with its output going to `out_path`.
    fn start(&self, epub: &Path, out_path: &Path) -> Result<Child, RunError> {
        let output = File::create(out_path).map_err(|_| RunError::Files)?;
        let errors = output.try_clone().map_err(|_| RunError::Files)?;
        Command::new(&self.java)
            .arg(format!("-Xmx{}m", self.heap_mb))
            .arg("-jar")
            .arg(&self.jar)
            .arg(epub)
            .stdin(Stdio::null())
            .stdout(Stdio::from(output))
            .stderr(Stdio::from(errors))
            .spawn()
            .map_err(|_| RunError::Start(self.java.display().to_string()))
    }
}

/// Waits for the process; `None` when `deadline` came first.
fn wait_until(child: &mut Child, deadline: Instant) -> Result<Option<ExitStatus>, RunError> {
    let mut status = None;
    while status.is_none() && Instant::now() < deadline {
        status = child.try_wait().map_err(|_| RunError::Files)?;
        std::thread::sleep(POLL * u32::from(status.is_none()));
    }
    Ok(status)
}

fn kill(child: &mut Child) -> Verdict {
    let _ = child.kill();
    let _ = child.wait();
    Verdict::TimedOut
}

fn verdict_of(status: ExitStatus, out_path: &Path) -> Result<Verdict, RunError> {
    let report = read_head(out_path)?;
    Ok(if status.success() {
        Verdict::Passed
    } else {
        Verdict::Failed {
            exit: status.code(),
            report,
        }
    })
}

/// The first [`MAX_REPORT_BYTES`] of the report, lossily as text.
fn read_head(path: &Path) -> Result<String, RunError> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_REPORT_BYTES).read_to_end(&mut bytes))
        .map_err(|_| RunError::Files)?;
    let _ = fs::remove_file(path);
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
