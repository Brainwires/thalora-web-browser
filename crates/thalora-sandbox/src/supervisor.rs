use std::ffi::{OsStr, OsString};
use std::io::{self, BufReader};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::thread;
use std::time::Duration;

use crate::ipc::{IpcError, WorkerRequest, WorkerResponse, read_frame, write_frame};
use crate::os::wrap_command;
use crate::policy::SandboxPolicy;

/// Errors returned by [`WorkerSupervisor`] when managing or talking to a worker process.
#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    /// Failed to spawn the worker subprocess.
    #[error("failed to spawn worker process: {0}")]
    Spawn(#[source] io::Error),
    /// A required stdio pipe was unavailable on the spawned child.
    #[error("worker process missing stdio pipe: {0}")]
    MissingPipe(&'static str),
    /// The worker terminated abnormally (non-zero exit code or fatal signal).
    #[error("worker process crashed (exit_code={exit_code:?}, signal={signal:?})")]
    Crashed {
        exit_code: Option<i32>,
        signal: Option<i32>,
    },
    /// The worker exited with status 0 before completing the IPC exchange.
    #[error("worker process exited cleanly before responding")]
    ExitedCleanly,
    /// Framed IPC failed while the worker remained alive (or protocol error occurred).
    #[error("worker IPC failed: {0}")]
    Ipc(#[from] IpcError),
    /// Inspecting, waiting on, or terminating the child process failed.
    #[error("failed to inspect or stop worker process: {0}")]
    Process(#[source] io::Error),
}

/// Supervises a crash-isolated worker subprocess communicating over framed stdio IPC.
///
/// Dropping a [`WorkerSupervisor`] closes its stdin pipe, kills the child if still running,
/// and reaps the process so no zombie processes are leaked.
#[derive(Debug)]
pub struct WorkerSupervisor {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    policy: SandboxPolicy,
}

impl WorkerSupervisor {
    /// Spawn `program` with `args` wrapped according to `policy` and piped stdin/stdout.
    pub fn spawn<P, I, S>(program: P, args: I, policy: SandboxPolicy) -> Result<Self, WorkerError>
    where
        P: AsRef<OsStr>,
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let args_vec: Vec<OsString> = args
            .into_iter()
            .map(|arg| arg.as_ref().to_os_string())
            .collect();
        let command = wrap_command(program.as_ref(), &args_vec, &policy);
        Self::spawn_command(command, policy)
    }

    /// Spawn a pre-configured [`Command`] with piped stdin/stdout under crash supervision.
    pub fn spawn_command(mut command: Command, policy: SandboxPolicy) -> Result<Self, WorkerError> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = command.spawn().map_err(WorkerError::Spawn)?;
        let stdin = child
            .stdin
            .take()
            .ok_or(WorkerError::MissingPipe("stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or(WorkerError::MissingPipe("stdout"))?;

        Ok(Self {
            child,
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            policy,
        })
    }

    /// Return the [`SandboxPolicy`] associated with this worker.
    #[must_use]
    pub fn policy(&self) -> &SandboxPolicy {
        &self.policy
    }

    /// Return the OS process ID of the supervised child.
    #[must_use]
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Send a single framed [`WorkerRequest`] to the worker's stdin.
    pub fn send(&mut self, request: &WorkerRequest) -> Result<(), WorkerError> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(self.classify_exit_or_err(IpcError::Eof));
        };

        match write_frame(stdin, request) {
            Ok(()) => Ok(()),
            Err(err @ IpcError::Io(_)) => Err(self.classify_exit_or_err(err)),
            Err(err) => Err(WorkerError::Ipc(err)),
        }
    }

    /// Receive a single framed [`WorkerResponse`] from the worker's stdout.
    ///
    /// If the stream closes because the worker exited or crashed, returns
    /// [`WorkerError::Crashed`] or [`WorkerError::ExitedCleanly`] instead of a raw EOF error.
    pub fn recv(&mut self) -> Result<WorkerResponse, WorkerError> {
        match read_frame(&mut self.stdout) {
            Ok(response) => Ok(response),
            Err(err @ (IpcError::Eof | IpcError::UnexpectedEof | IpcError::Io(_))) => {
                Err(self.classify_exit_or_err(err))
            }
            Err(err) => Err(WorkerError::Ipc(err)),
        }
    }

    /// Send `request` and wait for the corresponding [`WorkerResponse`].
    pub fn request(&mut self, request: &WorkerRequest) -> Result<WorkerResponse, WorkerError> {
        self.send(request)?;
        self.recv()
    }

    /// Non-blocking check for whether the worker has exited.
    pub fn try_wait(&mut self) -> Result<Option<ExitStatus>, WorkerError> {
        self.child.try_wait().map_err(WorkerError::Process)
    }

    /// Block until the worker exits and return its [`ExitStatus`].
    pub fn wait(&mut self) -> Result<ExitStatus, WorkerError> {
        self.child.wait().map_err(WorkerError::Process)
    }

    /// Request graceful shutdown via [`WorkerRequest::Shutdown`], close stdin, and wait for exit.
    pub fn shutdown(mut self) -> Result<ExitStatus, WorkerError> {
        if let Some(mut stdin) = self.stdin.take() {
            let _ = write_frame(&mut stdin, &WorkerRequest::Shutdown);
        }
        self.child.wait().map_err(WorkerError::Process)
    }

    /// Forcefully terminate and reap the worker if it is still running.
    pub fn kill(&mut self) -> Result<(), WorkerError> {
        let _ = self.stdin.take();
        if self
            .child
            .try_wait()
            .map_err(WorkerError::Process)?
            .is_none()
        {
            let _ = self.child.kill();
            let _ = self.child.wait().map_err(WorkerError::Process)?;
        }
        Ok(())
    }

    fn classify_exit_or_err(&mut self, ipc_err: IpcError) -> WorkerError {
        // When a child exits, the OS closes its stdio pipes slightly before the child
        // becomes reapable by `waitpid(WNOHANG)`. Poll briefly so we classify crashes
        // deterministically without hanging if the child is still alive.
        const MAX_POLLS: usize = 50;
        const POLL_INTERVAL: Duration = Duration::from_millis(10);

        for attempt in 0..MAX_POLLS {
            match self.child.try_wait() {
                Ok(Some(status)) => return classify_status(status),
                Ok(None) => {
                    if attempt + 1 < MAX_POLLS {
                        thread::sleep(POLL_INTERVAL);
                    }
                }
                Err(_) => break,
            }
        }

        WorkerError::Ipc(ipc_err)
    }
}

impl Drop for WorkerSupervisor {
    fn drop(&mut self) {
        let _ = self.stdin.take();
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn classify_status(status: ExitStatus) -> WorkerError {
    if status.success() {
        return WorkerError::ExitedCleanly;
    }

    let exit_code = status.code();
    #[cfg(unix)]
    let signal = {
        use std::os::unix::process::ExitStatusExt;
        status.signal()
    };
    #[cfg(not(unix))]
    let signal = None;

    WorkerError::Crashed { exit_code, signal }
}
