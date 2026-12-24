use std::ffi::OsStr;

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

fn apply_creation_flags(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

pub fn configure_background_process(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }
}

#[must_use]
pub fn command(program: impl AsRef<OsStr>) -> std::process::Command {
    #[expect(
        clippy::disallowed_methods,
        reason = "central non-interactive subprocess constructor applying CREATE_NO_WINDOW on Windows"
    )]
    let mut cmd = std::process::Command::new(program);
    apply_creation_flags(&mut cmd);
    cmd
}

#[must_use]
pub fn tokio_command(program: impl AsRef<OsStr>) -> tokio::process::Command {
    #[expect(
        clippy::disallowed_methods,
        reason = "central non-interactive tokio subprocess constructor applying CREATE_NO_WINDOW on Windows"
    )]
    let mut cmd = tokio::process::Command::new(program);
    apply_creation_flags(cmd.as_std_mut());
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_no_window_matches_win32_flag() {
        assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
    }

    #[test]
    fn command_sets_program_and_executes() {
        let exe = std::env::current_exe().unwrap_or_else(|e| panic!("{e}"));
        let mut cmd = command(&exe);
        assert_eq!(cmd.get_program(), exe.as_os_str());
        let out = cmd
            .arg("--help")
            .output()
            .unwrap_or_else(|e| panic!("spawn current_exe: {e}"));
        assert!(out.status.success(), "status={:?}", out.status);
    }

    #[tokio::test]
    async fn tokio_command_sets_program_and_executes() {
        let exe = std::env::current_exe().unwrap_or_else(|e| panic!("{e}"));
        let mut cmd = tokio_command(&exe);
        assert_eq!(cmd.as_std().get_program(), exe.as_os_str());
        let out = cmd
            .arg("--help")
            .output()
            .await
            .unwrap_or_else(|e| panic!("spawn current_exe: {e}"));
        assert!(out.status.success(), "status={:?}", out.status);
    }
}
