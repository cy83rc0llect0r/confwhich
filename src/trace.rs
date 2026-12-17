//! Running a command under strace and collecting the trace.

use std::ffi::c_char;
use std::fs;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, AtomicU8, AtomicUsize, Ordering};
use std::sync::OnceLock;

/// How we invoke strace:
/// - `-f`            follow threads and child processes
/// - `-e trace=%file` only file-related syscalls
/// - `-y`            decode fd arguments (`3</etc>`), needed for dirfd calls
/// - `-s 4096`        long string args so paths are not truncated
/// - `--kill-on-exit` tracees die when strace dies (if supported)
/// - `-o FILE`        private trace file, never mixed with the command's stderr
/// - `--`             end of strace options
///
/// The command is spawned with an argument array; no shell string anywhere.
/// strace stays in confwhich's process group so interactive commands keep
/// terminal access (foreground group reads, Ctrl-C delivery).
fn strace_args(trace_file: &Path, cmd: &str, args: &[String]) -> Vec<String> {
    let mut v = vec!["-f".into()];
    if strace_supports_kill_on_exit() {
        v.push("--kill-on-exit".into());
    }
    v.extend([
        "-e".into(),
        "trace=%file".into(),
        "-y".into(),
        "-s".into(),
        "4096".into(),
        "-o".into(),
        trace_file.to_string_lossy().into_owned(),
        "--".into(),
        cmd.into(),
    ]);
    v.extend_from_slice(args);
    v
}

/// Whether the installed strace understands `--kill-on-exit` (older
/// versions do not). Probed once per process.
fn strace_supports_kill_on_exit() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        Command::new("strace")
            .args(["--kill-on-exit", "-o", "/dev/null", "true"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// Outcome of a trace run.
pub struct TraceOutcome {
    pub status: ExitStatus,
    /// Contents of the private trace file ("" if it was never written).
    pub trace: String,
}

/// Create a fresh private directory (mode 0700) that will hold the trace
/// file, so no other user can read the traced paths even transiently.
fn create_trace_dir() -> io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("confwhich.{}.{}", std::process::id(), nanos));
    fs::create_dir(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

/// Run `cmd args...` under strace and return the trace file contents.
///
/// The command's stdout/stderr are inherited so the user sees normal
/// output; only the syscall trace goes to the private file. In JSON mode
/// the command's stdout is redirected to stderr so that stdout carries
/// only the JSON report.
pub fn run(cmd: &str, args: &[String], json: bool) -> Result<TraceOutcome, String> {
    let dir = match create_trace_dir() {
        Ok(d) => d,
        Err(e) => return Err(format!("could not create private trace directory: {e}")),
    };
    let trace_path = dir.join("trace");
    register_signal_cleanup(&dir);
    let result = run_inner(&trace_path, cmd, args, json);
    clear_signal_cleanup();

    // Best-effort cleanup on both success and error paths.
    let _ = fs::remove_dir_all(&dir);

    result
}

fn run_inner(
    trace_path: &Path,
    cmd: &str,
    args: &[String],
    json: bool,
) -> Result<TraceOutcome, String> {
    let mut command = Command::new("strace");
    command.args(strace_args(trace_path, cmd, args));
    // NOTE: strace deliberately stays in confwhich's process group (no
    // process_group(0)): a separate group would break terminal interaction
    // — the traced command could not read input (SIGTTIN) and would not
    // receive Ctrl-C.
    if json {
        // Keep stdout pure for the JSON report; the traced command's
        // stdout is forwarded to stderr instead.
        command.stdout(Stdio::from(std::io::stderr()));
        command.stderr(Stdio::inherit());
    } else {
        command.stdout(Stdio::inherit());
        command.stderr(Stdio::inherit());
    }

    // spawn + wait (instead of status) so the child pid is known to the
    // signal handler while the trace is running.
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err("strace is not installed or not in PATH. \
                 Install it first (e.g. `apt install strace`)."
                .into());
        }
        Err(e) => {
            return Err(format!("failed to run strace: {e}"));
        }
    };
    STRACE_PID.store(child.id(), Ordering::SeqCst);
    let status = match child.wait() {
        Ok(status) => status,
        Err(e) => return Err(format!("failed to wait for strace: {e}")),
    };
    STRACE_PID.store(0, Ordering::SeqCst);

    // strace writes the exit of the traced process into the trace file
    // (`+++ exited with N +++`). If strace failed and there is no such
    // marker, either ptrace is blocked or the command could not be
    // executed at all. A tiny probe run tells the two apart.
    let trace = fs::read_to_string(trace_path).unwrap_or_default();
    if !status.success() && !trace.contains("+++") {
        let probe_ok = Command::new("strace")
            .args(["-f", "-e", "trace=%file", "-o", "/dev/null", "--", "true"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        return Err(if probe_ok {
            format!(
                "could not execute `{cmd}`: command not found or not executable \
                 (strace exited with {:?}).",
                status.code()
            )
        } else {
            "strace could not trace the command. This usually means ptrace \
             is not permitted in this environment (e.g. a container without \
             CAP_SYS_PTRACE, or yama ptrace_scope restrictions). Try: \
             `strace true` to reproduce the error."
                .into()
        });
    }

    Ok(TraceOutcome { status, trace })
}

// ---- signal handling ----
//
// SIGTERM (or a fatal signal): SIGKILL strace — tracees die with it when
// strace runs with `--kill-on-exit` — remove the private trace directory,
// exit with 128+signal.
//
// SIGINT (Ctrl-C): do NOT exit. The terminal delivers SIGINT to the whole
// foreground group, so the traced command already received it; confwhich
// keeps waiting for strace to finish and then prints the report.
//
// libc is already linked by std, so no new dependency is needed.

const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;
/// Leave room for appending "/trace" and a NUL terminator.
const MAX_PATH: usize = 4088;

static TRACE_DIR_LEN: AtomicUsize = AtomicUsize::new(0);
static TRACE_DIR_BUF: [AtomicU8; MAX_PATH] = [const { AtomicU8::new(0) }; MAX_PATH];
/// Pid of the running strace, or 0 when no trace is active.
static STRACE_PID: AtomicU32 = AtomicU32::new(0);

extern "C" {
    fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
    fn unlink(path: *const c_char) -> i32;
    fn rmdir(path: *const c_char) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
    fn _exit(code: i32) -> !;
}

/// Ctrl-C: the traced command (in the terminal's foreground group with
/// us) already got the signal. Swallow it here and keep waiting.
extern "C" fn on_sigint(_sig: i32) {}

/// SIGTERM: kill strace, clean up the trace dir, exit 128+SIGTERM.
extern "C" fn on_fatal_signal(sig: i32) {
    unsafe { cleanup_and_exit(sig) }
}

/// # Safety
/// Runs inside a signal handler: only async-signal-safe calls (kill,
/// unlink, rmdir, _exit) are used, on static buffers.
unsafe fn cleanup_and_exit(sig: i32) -> ! {
    // Terminate strace (the tracees die with it thanks to
    // --kill-on-exit, when the installed strace supports it).
    let spid = STRACE_PID.load(Ordering::SeqCst) as i32;
    if spid != 0 {
        kill(spid, SIGKILL);
    }
    let len = TRACE_DIR_LEN.load(Ordering::SeqCst);
    if len > 0 {
        let mut buf = [0u8; MAX_PATH + 8];
        for (dst, src) in buf.iter_mut().zip(TRACE_DIR_BUF.iter()).take(len) {
            *dst = src.load(Ordering::SeqCst);
        }
        // unlink <dir>/trace, then the directory itself.
        const NAME: &[u8] = b"/trace";
        for (i, b) in NAME.iter().enumerate() {
            buf[len + i] = *b;
        }
        // buf[len + NAME.len()] is already 0 (NUL terminator).
        unlink(buf.as_ptr() as *const c_char);
        buf[len] = 0;
        rmdir(buf.as_ptr() as *const c_char);
    }
    _exit(128 + sig)
}

/// Arm signal handling: SIGINT is ignored, SIGTERM cleans up `dir`.
fn register_signal_cleanup(dir: &Path) {
    let bytes = dir.as_os_str().as_encoded_bytes();
    let len = bytes.len().min(MAX_PATH);
    for (i, b) in bytes.iter().take(len).enumerate() {
        TRACE_DIR_BUF[i].store(*b, Ordering::SeqCst);
    }
    TRACE_DIR_LEN.store(len, Ordering::SeqCst);
    unsafe {
        signal(SIGINT, on_sigint);
        signal(SIGTERM, on_fatal_signal);
    }
}

/// Disarm cleanup after a normal run (nothing left to remove).
fn clear_signal_cleanup() {
    TRACE_DIR_LEN.store(0, Ordering::SeqCst);
    STRACE_PID.store(0, Ordering::SeqCst);
}

/// The exit code confwhich should propagate: the traced command's code,
/// or 128+N when the command was killed by signal N.
pub fn exit_code(status: &ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        code
    } else if let Some(sig) = status.signal() {
        128 + sig
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strace_args_shape() {
        let tmp = Path::new("/tmp/t.trace");
        let args = strace_args(tmp, "git", &["status".to_string()]);
        // --kill-on-exit is included only when the installed strace
        // supports it; assert the invariant part and the optional flag.
        let expected_core = [
            "-e",
            "trace=%file",
            "-y",
            "-s",
            "4096",
            "-o",
            "/tmp/t.trace",
            "--",
            "git",
            "status",
        ];
        assert!(args.first().is_some_and(|a| a == "-f"), "args: {args:?}");
        let (flag, rest) = if args[1] == "--kill-on-exit" {
            (Some("--kill-on-exit"), &args[2..])
        } else {
            (None, &args[1..])
        };
        assert_eq!(
            flag,
            if strace_supports_kill_on_exit() {
                Some("--kill-on-exit")
            } else {
                None
            }
        );
        assert_eq!(rest, &expected_core[..]);
    }

    #[test]
    fn exit_code_codes() {
        let status = run_helper("0");
        assert_eq!(exit_code(&status), 0);
        let status = run_helper("42");
        assert_eq!(exit_code(&status), 42);
    }

    #[test]
    fn exit_code_killed_by_signal() {
        // `kill -9 $$` inside sh: sh is killed by SIGKILL.
        let status = Command::new("sh")
            .arg("-c")
            .arg("kill -9 $$")
            .status()
            .expect("sh runs");
        assert_eq!(exit_code(&status), 128 + 9);
    }

    fn run_helper(code: &str) -> ExitStatus {
        Command::new("sh")
            .arg("-c")
            .arg(format!("exit {code}"))
            .status()
            .expect("sh runs")
    }

    #[test]
    fn missing_command_is_reported_cleanly() {
        // Two valid outcomes depending on the environment:
        // - strace absent: a clear "not installed" error.
        // - strace present: a clear "could not execute" error.
        match run("/definitely/not/a/real/binary/x", &[], false) {
            Err(e) => assert!(
                e.contains("strace is not installed") || e.contains("could not execute"),
                "unexpected error: {e}"
            ),
            // Very old strace versions may still succeed with exit 127.
            Ok(outcome) => assert_eq!(exit_code(&outcome.status), 127),
        }
    }

    #[test]
    fn trace_dir_is_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = create_trace_dir().expect("create trace dir");
        let mode = fs::metadata(&dir).expect("stat").permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "trace dir must be mode 0700");
        let _ = fs::remove_dir_all(&dir);
    }
}
