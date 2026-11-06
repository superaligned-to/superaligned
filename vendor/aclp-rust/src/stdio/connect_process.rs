use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStderr, Command};
use tokio::sync::watch;

use super::serve_streams::{
    ClosureReason, MessageTransport, Shared, TransportClosure, serve_streams,
};
use super::stream_options::{StdioError, StreamOptions};

pub const DEFAULT_KILL_TIMEOUT: Duration = Duration::from_millis(1000);
pub const MAX_KILL_TIMEOUT: Duration = Duration::from_millis(60_000);
pub const DEFAULT_MAX_STDERR_BYTES: usize = 8192;

pub type Diagnostics = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone)]
pub struct ProcessOptions {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub kill_timeout: Duration,
    pub max_stderr_bytes: usize,
    pub stream: StreamOptions,
    pub diagnostics: Option<Diagnostics>,
}

impl ProcessOptions {
    pub fn new(command: impl Into<String>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            command: command.into(),
            args: Vec::new(),
            cwd: cwd.into(),
            env: BTreeMap::new(),
            kill_timeout: DEFAULT_KILL_TIMEOUT,
            max_stderr_bytes: DEFAULT_MAX_STDERR_BYTES,
            stream: StreamOptions::default(),
            diagnostics: None,
        }
    }
}

impl fmt::Debug for ProcessOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProcessOptions")
            .field("command", &self.command)
            .field("args", &self.args)
            .field("cwd", &self.cwd)
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .field("kill_timeout", &self.kill_timeout)
            .field("max_stderr_bytes", &self.max_stderr_bytes)
            .field("stream", &self.stream)
            .field("diagnostics", &self.diagnostics.is_some())
            .finish()
    }
}

pub fn connect_process(opts: ProcessOptions) -> Result<MessageTransport, StdioError> {
    if opts.command.is_empty() || !opts.cwd.is_absolute() {
        return Err(StdioError::InvalidProcessOptions);
    }

    opts.stream.validate()?;

    if opts.kill_timeout > MAX_KILL_TIMEOUT {
        return Err(StdioError::InvalidLimits);
    }

    let invalid_env = opts
        .env
        .iter()
        .any(|(k, v)| k.contains('=') || k.contains('\0') || v.contains('\0'));

    if invalid_env {
        return Err(StdioError::InvalidEnvironment);
    }

    let mut child = Command::new(&opts.command)
        .args(&opts.args)
        .current_dir(&opts.cwd)
        .env_clear()
        .envs(&opts.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(StdioError::ProcessStart)?;

    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(StdioError::ProcessStart(io::Error::other(
            "child stdio is not piped",
        )));
    };

    let mut transport = serve_streams(stdout, stdin, opts.stream)?;
    let shared = transport.shared();
    let closed = shared.subscribe();
    transport.attach(tokio::spawn(drain_stderr(
        stderr,
        opts.max_stderr_bytes,
        opts.diagnostics,
        closed,
    )));
    transport.attach(tokio::spawn(supervise(child, shared, opts.kill_timeout)));

    Ok(transport)
}

async fn drain_stderr(
    mut stderr: ChildStderr,
    limit: usize,
    diagnostics: Option<Diagnostics>,
    mut closed: watch::Receiver<Option<TransportClosure>>,
) {
    let mut buf = [0u8; 4096];
    let mut seen = 0usize;

    loop {
        let read = tokio::select! {
            r = stderr.read(&mut buf) => r,
            _ = closed.wait_for(Option::is_some) => return,
        };
        let n = match read {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        let before = seen;
        seen = limit.min(seen.saturating_add(n));

        if before < limit
            && seen == limit
            && let Some(f) = &diagnostics
        {
            f("stderr_limit_reached");
        }
    }
}

async fn supervise(mut child: Child, shared: Arc<Shared>, kill_timeout: Duration) {
    let mut closed = shared.subscribe();
    let exited = tokio::select! {
        _ = child.wait() => true,
        _ = closed.wait_for(Option::is_some) => false,
    };

    if exited {
        let _ = tokio::time::timeout(kill_timeout, closed.wait_for(Option::is_some)).await;
        shared.finish(TransportClosure::new(ClosureReason::ProcessExit));
        return;
    }

    if tokio::time::timeout(kill_timeout, child.wait())
        .await
        .is_err()
    {
        let _ = child.kill().await;
    }
}
