//! 跨平台 shell 命令构造。
//!
//! 历史上 Bash 工具、后台 Bash、CLI/TUI 的 `!` 内联命令都硬编码
//! `/bin/bash`，Windows 上会全部因找不到程序失败。这里集中决定用哪个 shell：
//! - Unix：沿用 `/bin/bash -c`。
//! - Windows：优先找 Git Bash（有 Git 的 Windows 开发机通常都有，保持 POSIX
//!   命令语义）；找不到时退回系统 `%COMSPEC% /C`（默认 `cmd.exe`，始终存在）。
//!
//! 调用方只拿构造好的 `Command`，再自己补 `current_dir` / 管道 / 超时等配置。

use std::path::PathBuf;

/// 构造同步 `std::process::Command`。
pub fn std_command(command: &str) -> std::process::Command {
    let (program, flag) = shell_program();
    let mut cmd = std::process::Command::new(program);
    cmd.arg(flag).arg(command);
    cmd
}

/// 构造异步 `tokio::process::Command`。
pub fn tokio_command(command: &str) -> tokio::process::Command {
    let (program, flag) = shell_program();
    let mut cmd = tokio::process::Command::new(program);
    cmd.arg(flag).arg(command);
    cmd
}

fn shell_program() -> (PathBuf, &'static str) {
    #[cfg(windows)]
    {
        if let Some(bash) = find_windows_bash() {
            (bash, "-c")
        } else {
            let comspec = std::env::var_os("COMSPEC")
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| PathBuf::from("cmd.exe"));
            (comspec, "/C")
        }
    }
    #[cfg(not(windows))]
    {
        (PathBuf::from("/bin/bash"), "-c")
    }
}

/// 在 Windows 上定位可用的 Git Bash。
///
/// 不直接拿 PATH 里第一个 `bash.exe`：`C:\Windows\System32\bash.exe` 是 WSL
/// 启动器，没装 WSL 时运行会失败或拉出一个无关发行版。先查 `WYJ_CODE_BASH`
/// 显式覆盖与常见 Git 安装目录，再扫 PATH 并排除 System32。
#[cfg(windows)]
fn find_windows_bash() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("WYJ_CODE_BASH") {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Some(path);
        }
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(program_files) = std::env::var_os("ProgramFiles") {
        let root = PathBuf::from(program_files);
        candidates.push(root.join(r"Git\bin\bash.exe"));
        candidates.push(root.join(r"Git\usr\bin\bash.exe"));
    }
    if let Some(program_files_x86) = std::env::var_os("ProgramFiles(x86)") {
        candidates.push(PathBuf::from(program_files_x86).join(r"Git\bin\bash.exe"));
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local_app_data).join(r"Programs\Git\bin\bash.exe"));
    }
    if let Some(path_env) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join("bash.exe");
            if is_usable_windows_bash(&candidate) {
                candidates.push(candidate);
            }
        }
    }

    candidates.into_iter().find(|path| path.is_file())
}

/// 排除 System32/Sysnative 下的 WSL `bash.exe`。
#[cfg(windows)]
fn is_usable_windows_bash(path: &std::path::Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let lower = path.to_string_lossy().to_ascii_lowercase();
    !lower.contains(r"\windows\system32\") && !lower.contains(r"\windows\sysnative\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn unix_uses_bash_dash_c() {
        let cmd = std_command("echo hi");
        assert_eq!(cmd.get_program(), std::ffi::OsStr::new("/bin/bash"));
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(
            args,
            [std::ffi::OsStr::new("-c"), std::ffi::OsStr::new("echo hi")]
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_falls_back_to_cmd_when_no_git_bash() {
        // 仅验证不 panic 且至少有一个非空程序与参数；具体选择依赖机器环境。
        let cmd = std_command("echo hi");
        assert!(!cmd.get_program().is_empty());
        assert_eq!(cmd.get_args().count(), 2);
    }
}
