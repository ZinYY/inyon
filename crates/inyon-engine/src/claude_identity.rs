//! Read Claude's own PID record and its live Windows process creation token.
//! No process control, hooks, transcript scan or interpreter subprocess is needed.
use std::io::Read;
use std::path::Path;

pub fn requested_pid(cmd: &str) -> Option<u32> {
    // Host::exec prefixes all remote commands with its UTF-8 tmux wrapper.
    // Strip exactly that inert wrapper, not arbitrary preceding shell commands.
    let cmd = cmd.strip_prefix("case \"$(command -v tmux 2>/dev/null)\" in /*) tmux() { command tmux -u \"$@\"; };; esac\n").unwrap_or(cmd);
    let first = cmd.lines().next()?.strip_prefix("# inyon:claude-identity-v1 ")?;
    if !first.bytes().all(|b| b.is_ascii_digit()) { return None }
    first.parse().ok().filter(|pid| *pid != 0)
}

pub fn read(pid: u32) -> String {
    read_at(&crate::paths::home().join(".claude/sessions"), pid)
}

fn process_start(pid: u32) -> Option<u64> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() { return None }
        let mut created: FILETIME = std::mem::zeroed();
        let mut exited: FILETIME = std::mem::zeroed();
        let mut kernel: FILETIME = std::mem::zeroed();
        let mut user: FILETIME = std::mem::zeroed();
        let mut code = 0;
        let ok = GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) != 0
            && GetExitCodeProcess(handle, &mut code) != 0 && code == 259; // STILL_ACTIVE
        CloseHandle(handle);
        ok.then_some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }
}

fn read_at(dir: &Path, pid: u32) -> String {
    let Some(start) = process_start(pid) else { return String::new() };
    let Ok(file) = std::fs::File::open(dir.join(format!("{pid}.json"))) else { return String::new() };
    let mut record = String::new();
    if file.take(65537).read_to_string(&mut record).is_err() || record.len() > 65536 { return String::new() }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&record) else { return String::new() };
    if value.get("pid").and_then(|p| p.as_u64()) != Some(u64::from(pid)) { return String::new() }
    // The Hub also checks cwd, session ID, start token and the expected agent PID.
    format!("{record}\n@@PROCSTART {start}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_versioned_read_header_is_accelerated() {
        assert_eq!(requested_pid("# inyon:claude-identity-v1 123\ncat fallback"), Some(123));
        assert_eq!(requested_pid("case \"$(command -v tmux 2>/dev/null)\" in /*) tmux() { command tmux -u \"$@\"; };; esac\n# inyon:claude-identity-v1 123\ncat fallback"), Some(123));
        assert_eq!(requested_pid("echo preceding-command\n# inyon:claude-identity-v1 123\ncat fallback"), None);
        for command in ["# inyon:claude-identity-v1 0", "# inyon:claude-identity-v1 ../1", "# inyon:claude-identity-v1 1; echo x", "echo '# inyon:claude-identity-v1 1'", "# inyon:claude-identity-v2 1"] {
            assert_eq!(requested_pid(command), None);
        }
    }

    #[test]
    fn reads_only_the_requested_live_pid_with_its_kernel_creation_token() {
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("inyon-claude-identity-{pid}-{}", process_start(pid).unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{pid}.json"));
        let record = serde_json::json!({"pid":pid,"sessionId":"11111111-1111-4111-8111-111111111111"}).to_string();
        std::fs::write(&path, &record).unwrap();
        assert_eq!(read_at(&dir, pid), format!("{record}\n@@PROCSTART {}\n", process_start(pid).unwrap()));
        std::fs::write(&path, "{\"pid\":0}").unwrap();
        assert_eq!(read_at(&dir, pid), "");
        std::fs::write(&path, "x".repeat(65537)).unwrap();
        assert_eq!(read_at(&dir, pid), "");
        assert_eq!(read_at(&dir, 0), "");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
