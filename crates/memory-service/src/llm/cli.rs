//! What the CLI backends share: finding the binary, probing it, the
//! environment it may see, and one bounded subprocess call.
//!
//! The Codex transport predates this module and keeps its own spawner seam;
//! the Claude Code and OpenCode transports run through [`CliRunner`], which
//! clears the inherited environment and pins the working directory, because
//! both CLIs read project files and credentials from wherever they start.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use memory_core::js_text::js_trim;
use tokio::io::AsyncWriteExt;

use super::codex::{LoginStatus, SpawnResult};
use super::{LlmError, TransportFuture};
use crate::config::{default_home, expand_tilde};

/// The only parent variables a CLI backend inherits: enough to find its
/// binary, its home, its login and the network. Every key, token and
/// `BFM_*` or `MEMORY_*` setting the host holds stays behind.
pub const ENV_ALLOWLIST: [&str; 22] = [
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "https_proxy",
    "http_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
];

/// Directories the installers of the supported CLIs write to, searched after
/// `PATH` and the login shell's `PATH`: a service manager starts memory
/// with neither.
pub const KNOWN_DIRS: [&str; 7] = [
    "~/.local/bin",
    "~/.claude/local",
    "~/.opencode/bin",
    "~/.bun/bin",
    "~/.npm-global/bin",
    "/opt/homebrew/bin",
    "/usr/local/bin",
];

const PROBE_TIMEOUT_MS: u64 = 15_000;
const LOGIN_SHELL_TIMEOUT: Duration = Duration::from_secs(3);

#[must_use]
pub fn contained_env<I: IntoIterator<Item = (String, String)>>(
    vars: I,
) -> BTreeMap<String, String> {
    vars.into_iter()
        .filter(|(k, _)| ENV_ALLOWLIST.contains(&k.as_str()))
        .collect()
}

pub struct CliCall<'a> {
    pub executable: &'a str,
    pub args: &'a [String],
    pub input: &'a str,
    pub env: &'a BTreeMap<String, String>,
    pub cwd: Option<&'a Path>,
    pub timeout_ms: u64,
    pub signal: Option<tokio::sync::watch::Receiver<bool>>,
}

pub trait CliRunner: Send + Sync {
    fn run<'a>(&'a self, call: CliCall<'a>) -> TransportFuture<'a, Result<SpawnResult, LlmError>>;
}

/// The default runner: an empty environment plus `call.env`, the given
/// working directory, a deadline and a cancellation signal that both kill.
pub struct ContainedRunner;

impl CliRunner for ContainedRunner {
    fn run<'a>(&'a self, call: CliCall<'a>) -> TransportFuture<'a, Result<SpawnResult, LlmError>> {
        Box::pin(async move {
            let label = call_label(call.executable, call.args);
            run_process(&label, true, &call).await
        })
    }
}

fn call_label(executable: &str, args: &[String]) -> String {
    let name = Path::new(executable).file_name().map_or_else(
        || executable.to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    match args.first() {
        Some(first) => format!("{name} {first}"),
        None => name,
    }
}

pub(crate) async fn run_process(
    label: &str,
    clear_env: bool,
    call: &CliCall<'_>,
) -> Result<SpawnResult, LlmError> {
    let mut cmd = tokio::process::Command::new(call.executable);
    if clear_env {
        cmd.env_clear();
    }
    if let Some(dir) = call.cwd {
        cmd.current_dir(dir);
    }
    cmd.args(call.args)
        .envs(call.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| LlmError::message(format!("could not start {}: {e}", call.executable)))?;
    if let Some(mut stdin) = child.stdin.take() {
        let input = call.input.to_owned();
        tokio::spawn(async move {
            let _ = stdin.write_all(input.as_bytes()).await;
            let _ = stdin.shutdown().await;
        });
    }
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(p) = out_pipe.as_mut() {
            let _ = tokio::io::AsyncReadExt::read_to_end(p, &mut buf).await;
        }
        buf
    });
    let err_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(p) = err_pipe.as_mut() {
            let _ = tokio::io::AsyncReadExt::read_to_end(p, &mut buf).await;
        }
        buf
    });
    let deadline = Duration::from_millis(call.timeout_ms);
    let status = tokio::select! {
        status = child.wait() => status,
        () = tokio::time::sleep(deadline) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(LlmError::message(format!("{label} exceeded {}ms", call.timeout_ms)));
        }
        () = wait_for_signal(call.signal.clone()) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(LlmError::message(format!("{label} aborted")));
        }
    };
    let status = status.map_err(|e| LlmError::message(format!("{label} failed: {e}")))?;
    let stdout = out_task.await.unwrap_or_default();
    let stderr = err_task.await.unwrap_or_default();
    Ok(SpawnResult {
        code: status.code(),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

async fn wait_for_signal(mut signal: Option<tokio::sync::watch::Receiver<bool>>) {
    let Some(rx) = signal.as_mut() else {
        std::future::pending::<()>().await;
        return;
    };
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

/// A configured value with a path separator is taken as the path; a bare
/// name is searched for in `dirs`, in order.
#[must_use]
pub fn find_executable(configured: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    if configured.contains('/') {
        let p = PathBuf::from(expand_tilde(configured));
        return is_executable(&p).then_some(p);
    }
    dirs.iter()
        .map(|d| d.join(configured))
        .find(|p| is_executable(p))
}

#[must_use]
pub fn search_dirs(path_var: Option<&str>, login_path: &[String], home: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let known = KNOWN_DIRS
        .iter()
        .map(|d| crate::config::expand_tilde_in(d, home));
    let all = path_var
        .unwrap_or("")
        .split(':')
        .map(str::to_owned)
        .chain(login_path.iter().cloned())
        .chain(known);
    for dir in all {
        if dir.is_empty() {
            continue;
        }
        let p = PathBuf::from(dir);
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

fn is_executable(p: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(p) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

static LOGIN_PATH: OnceLock<Vec<String>> = OnceLock::new();

fn login_shell_path() -> &'static [String] {
    LOGIN_PATH.get_or_init(read_login_shell_path)
}

fn read_login_shell_path() -> Vec<String> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_owned());
    let Ok(mut child) = std::process::Command::new(shell)
        .args(["-lc", "printf %s \"$PATH\""])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Vec::new();
    };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < LOGIN_SHELL_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Vec::new();
            }
        }
    }
    let mut text = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = std::io::Read::read_to_string(&mut out, &mut text);
    }
    text.split(':')
        .map(js_trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Resolve the configured executable: an explicit path as given, otherwise
/// `PATH`, then the login shell's `PATH`, then [`KNOWN_DIRS`].
pub async fn discover(configured: &str, key: &str) -> Result<String, LlmError> {
    let found = if configured.contains('/') {
        find_executable(configured, &[])
    } else {
        let name = configured.to_owned();
        tokio::task::spawn_blocking(move || {
            let path = std::env::var("PATH").ok();
            let dirs = search_dirs(path.as_deref(), login_shell_path(), &default_home());
            find_executable(&name, &dirs)
        })
        .await
        .map_err(|e| LlmError::message(format!("could not search for {configured}: {e}")))?
    };
    found
        .map(|p| p.to_string_lossy().into_owned())
        .ok_or_else(|| {
            LlmError::message(format!(
                "{configured} was not found on PATH, the login shell's PATH or {}; set {key} to its full path",
                KNOWN_DIRS.join(", ")
            ))
        })
}

/// `--version` must answer and every flag the backend relies on must appear
/// in the help text; a CLI that dropped one fails here rather than mid-call.
pub async fn probe_flags(
    runner: &dyn CliRunner,
    executable: &str,
    env: &BTreeMap<String, String>,
    help: &[&str],
    required: &[&str],
) -> Result<String, LlmError> {
    let run = |args: Vec<String>| async move {
        runner
            .run(CliCall {
                executable,
                args: &args,
                input: "",
                env,
                cwd: None,
                timeout_ms: PROBE_TIMEOUT_MS,
                signal: None,
            })
            .await
    };
    let v = run(vec!["--version".to_owned()]).await?;
    if v.code != Some(0) {
        return Err(LlmError::message(format!(
            "{executable} --version exited {}",
            v.code.map_or("null".to_owned(), |c| c.to_string())
        )));
    }
    let version = v
        .stdout
        .lines()
        .map(js_trim)
        .find(|l| !l.is_empty())
        .unwrap_or("unknown version")
        .to_owned();
    let h = run(help.iter().map(|s| (*s).to_owned()).collect()).await?;
    let text = format!("{}\n{}", h.stdout, h.stderr);
    let missing: Vec<&str> = required
        .iter()
        .copied()
        .filter(|f| !text.contains(f))
        .collect();
    if !missing.is_empty() {
        return Err(LlmError::message(format!(
            "{executable} ({version}) lacks {}; upgrade it",
            missing.join(", ")
        )));
    }
    Ok(version)
}

/// What `init` and `doctor` report for a CLI backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Readiness {
    pub executable: String,
    pub version: String,
    pub login: LoginStatus,
}

impl Readiness {
    #[must_use]
    pub fn ready(&self) -> bool {
        self.login.authenticated
    }
}

pub(crate) async fn workspace(prefix: &str) -> Result<PathBuf, LlmError> {
    let dir =
        std::env::temp_dir().join(format!("memory-{prefix}-{}", uuid::Uuid::new_v4().simple()));
    let mut b = tokio::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    b.mode(0o700);
    b.create(&dir)
        .await
        .map_err(|e| LlmError::message(format!("could not create the {prefix} workspace: {e}")))?;
    Ok(dir)
}

#[cfg(all(test, unix))]
pub(crate) mod fake {
    use std::path::{Path, PathBuf};

    pub struct FakeCli {
        pub dir: PathBuf,
        pub exe: String,
    }

    impl Drop for FakeCli {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// A fake CLI: a shell script that records the argv, stdin, environment
    /// and working directory of its first call next to itself, then runs
    /// `body` on every call.
    pub fn fake_cli(name: &str, body: &str) -> FakeCli {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "memory-fake-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let exe = dir.join(name);
        let d = dir.display();
        let script = format!(
            "#!/bin/sh\nif [ ! -e '{d}/argv' ]; then\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > '{d}/argv'\ncat > '{d}/stdin'\nenv > '{d}/env'\npwd > '{d}/cwd'\nfi\n{body}\n"
        );
        std::fs::write(&exe, script).unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        FakeCli {
            exe: exe.to_string_lossy().into_owned(),
            dir,
        }
    }

    pub fn recorded(dir: &Path, file: &str) -> String {
        std::fs::read_to_string(dir.join(file)).unwrap_or_default()
    }

    pub fn base_env() -> std::collections::BTreeMap<String, String> {
        super::contained_env([
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
            ("HOME".to_owned(), "/tmp".to_owned()),
            ("ANTHROPIC_API_KEY".to_owned(), "sk-ant-secret".to_owned()),
            ("OPENAI_API_KEY".to_owned(), "sk-secret".to_owned()),
            (
                "CLAUDE_CODE_OAUTH_TOKEN".to_owned(),
                "oauth-secret".to_owned(),
            ),
            ("BFM_LLM_API_KEY".to_owned(), "nm-secret".to_owned()),
        ])
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::fake::{base_env, fake_cli, recorded};
    use super::*;

    #[test]
    fn the_allowlist_drops_every_key_and_token() {
        let env = base_env();
        assert_eq!(
            env.keys().map(String::as_str).collect::<Vec<_>>(),
            ["HOME", "PATH"]
        );
        assert!(ENV_ALLOWLIST.iter().all(|k| {
            let u = k.to_uppercase();
            !u.contains("KEY") && !u.contains("TOKEN") && !u.contains("SECRET")
        }));
    }

    #[tokio::test]
    async fn a_workspace_is_private_to_its_owner() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = workspace("perm").await.unwrap_or_else(|e| panic!("{e}"));
        let mode = std::fs::metadata(&dir).map(|m| m.permissions().mode() & 0o777);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(mode.ok(), Some(0o700));
    }

    #[test]
    fn discovery_takes_a_path_as_given_and_searches_names_in_order() {
        let a = fake_cli("tool", "exit 0");
        let b = fake_cli("tool", "exit 0");
        assert_eq!(find_executable(&a.exe, &[]), Some(PathBuf::from(&a.exe)));
        assert_eq!(find_executable("/nope/tool", &[]), None);
        let dirs = vec![PathBuf::from("/nonexistent"), b.dir.clone(), a.dir.clone()];
        assert_eq!(find_executable("tool", &dirs), Some(b.dir.join("tool")));
        std::fs::write(a.dir.join("plain"), "x").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(find_executable("plain", std::slice::from_ref(&a.dir)), None);
    }

    #[test]
    fn search_dirs_put_path_before_the_login_shell_and_the_known_dirs() {
        let dirs = search_dirs(
            Some("/usr/bin::/bin"),
            &["/opt/login".to_owned(), "/usr/bin".to_owned()],
            "/home/u",
        );
        assert_eq!(dirs[0], PathBuf::from("/usr/bin"));
        assert_eq!(dirs[1], PathBuf::from("/bin"));
        assert_eq!(dirs[2], PathBuf::from("/opt/login"));
        assert_eq!(dirs[3], PathBuf::from("/home/u/.local/bin"));
        assert_eq!(dirs.len(), 3 + KNOWN_DIRS.len());
    }

    #[tokio::test]
    async fn the_runner_clears_the_environment_and_pins_the_cwd() {
        let cli = fake_cli("tool", "echo out; echo err >&2; exit 3");
        let cwd = std::env::temp_dir();
        let args = vec!["run".to_owned(), "x y".to_owned()];
        let r = ContainedRunner
            .run(CliCall {
                executable: &cli.exe,
                args: &args,
                input: "hello",
                env: &base_env(),
                cwd: Some(&cwd),
                timeout_ms: 10_000,
                signal: None,
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r.code, Some(3));
        assert_eq!(r.stdout, "out\n");
        assert_eq!(r.stderr, "err\n");
        assert_eq!(recorded(&cli.dir, "argv"), "run\nx y\n");
        assert_eq!(recorded(&cli.dir, "stdin"), "hello");
        let env = recorded(&cli.dir, "env");
        assert!(!env.contains("secret"), "{env}");
        assert!(env.contains("HOME=/tmp"), "{env}");
        let seen = PathBuf::from(js_trim(&recorded(&cli.dir, "cwd")));
        assert_eq!(
            seen.canonicalize().ok(),
            cwd.canonicalize().ok(),
            "the working directory"
        );
    }

    #[tokio::test]
    async fn the_deadline_kills_and_names_the_call() {
        let cli = fake_cli("tool", "sleep 30");
        let args = vec!["-p".to_owned()];
        let started = Instant::now();
        let e = ContainedRunner
            .run(CliCall {
                executable: &cli.exe,
                args: &args,
                input: "",
                env: &base_env(),
                cwd: None,
                timeout_ms: 300,
                signal: None,
            })
            .await
            .err()
            .unwrap_or_else(|| panic!("no deadline"));
        assert_eq!(e.message, "tool -p exceeded 300ms");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn the_probe_reads_the_version_and_names_missing_flags() {
        let cli = fake_cli(
            "tool",
            "case \"$1\" in --version) echo '1.2.3 (Tool)';; *) echo 'usage: --alpha --beta';; esac",
        );
        let v = probe_flags(
            &ContainedRunner,
            &cli.exe,
            &base_env(),
            &["--help"],
            &["--alpha"],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(v, "1.2.3 (Tool)");
        let e = probe_flags(
            &ContainedRunner,
            &cli.exe,
            &base_env(),
            &["--help"],
            &["--alpha", "--gamma", "--delta"],
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("passed"));
        assert!(
            e.message
                .ends_with("(1.2.3 (Tool)) lacks --gamma, --delta; upgrade it"),
            "{}",
            e.message
        );
    }

    #[tokio::test]
    async fn discovery_names_the_key_to_set() {
        let e = discover("/definitely/not/here/claude", "claude_executable")
            .await
            .err()
            .unwrap_or_else(|| panic!("found"));
        assert!(
            e.message
                .ends_with("set claude_executable to its full path"),
            "{}",
            e.message
        );
        assert!(
            LOGIN_PATH.get().is_none(),
            "a path never runs the login shell"
        );
    }
}
