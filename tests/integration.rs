//! Integration test: run a small script under confwhich that reads a set
//! of known config paths, and check the report.
//!
//! Requires strace; skipped with a notice when it is unavailable.

use std::path::PathBuf;
use std::process::Command;

fn confwhich_bin() -> PathBuf {
    env!("CARGO_BIN_EXE_confwhich")
        .parse::<PathBuf>()
        .expect("binary path")
}

fn have_strace() -> bool {
    Command::new("strace")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn have_git() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn write_script(dir: &std::path::Path) -> std::path::PathBuf {
    let script = dir.join("probe.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\n\
         # Touch a known set of config-ish paths in a fixed order.\n\
         cat /etc/nsswitch.conf > /dev/null        2>&1 || true\n\
         cat /etc/definitely-missing.conf || true\n\
         cat /etc/hostname > /dev/null\n\
         test -f /etc/hosts                        # stat-style check\n\
         cat \"$HOME/.profile\" > /dev/null       2>&1 || true\n\
         ",
    )
    .expect("write probe script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    script
}

#[test]
fn reports_known_config_paths() {
    if !have_strace() {
        eprintln!("skipping: strace is not installed");
        return;
    }
    let tmp = std::env::temp_dir().join(format!("confwhich-it-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).expect("temp dir");
    let script = write_script(&tmp);

    let out = Command::new(confwhich_bin())
        .arg("--json")
        .arg("--")
        .arg(&script)
        .output()
        .expect("run confwhich");

    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON report");

    let files = v["files"]
        .as_array()
        .expect("files array")
        .iter()
        .map(|f| {
            (
                f["path"].as_str().unwrap_or_default().to_string(),
                f["status"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect::<Vec<_>>();

    // /etc/nsswitch.conf was opened.
    assert!(
        files
            .iter()
            .any(|(p, s)| p == "/etc/nsswitch.conf" && s == "opened"),
        "nsswitch.conf not reported as opened: {files:?}"
    );
    // /etc/definitely-missing.conf was probed and missing.
    assert!(
        files
            .iter()
            .any(|(p, s)| p == "/etc/definitely-missing.conf" && s == "not-found"),
        "missing conf not reported: {files:?}"
    );
    // /etc/hosts was only checked (test -f), not opened.
    assert!(
        files
            .iter()
            .any(|(p, s)| p == "/etc/hosts" && s == "checked-only"),
        "hosts stat not reported: {files:?}"
    );
    // ~/.profile dotfile shown.
    let home = std::env::var("HOME").unwrap_or_default();
    assert!(
        files.iter().any(|(p, _)| p == &format!("{home}/.profile")),
        "home dotfile not reported: {files:?}"
    );
    // Shared libraries must stay hidden without --all. (Note: /etc/ld.so.cache
    // is a config file under /etc and must be *shown*; only real library
    // paths — ending in .so or .so.<digits> — are hidden.)
    let is_library_path = |p: &str| {
        let name = p.rsplit('/').next().unwrap_or(p);
        let base = name
            .rsplit_once('.')
            .filter(|(_, last)| !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()))
            .map(|(base, _)| base)
            .unwrap_or(name);
        base.ends_with(".so")
    };
    assert!(
        !files.iter().any(|(p, _)| is_library_path(p)),
        "shared library leaked into report: {files:?}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn propagates_exit_code() {
    if !have_strace() {
        eprintln!("skipping: strace is not installed");
        return;
    }
    let status = Command::new(confwhich_bin())
        .arg("--")
        .arg("sh")
        .arg("-c")
        .arg("exit 7")
        .status()
        .expect("run confwhich");
    assert_eq!(status.code(), Some(7));
}

#[test]
fn json_mode_stdout_holds_only_json() {
    if !have_strace() {
        eprintln!("skipping: strace is not installed");
        return;
    }
    let out = Command::new(confwhich_bin())
        .arg("--json")
        .arg("--")
        .arg("sh")
        .arg("-c")
        // The marker is computed at runtime so it cannot appear inside
        // the JSON report's echo of the command line itself.
        .arg("echo FROM-STDOUT-$((40+2)); echo visible-stderr 1>&2")
        .output()
        .expect("run confwhich");

    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        !stdout.contains("FROM-STDOUT-42"),
        "stdout polluted by command output: {stdout}"
    );
    let v: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("stdout is not pure JSON ({e}): {stdout}"));
    assert!(v["files"].is_array(), "no files array: {stdout}");

    // The command's stdout must still be visible — on stderr.
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        stderr.contains("FROM-STDOUT-42"),
        "command stdout not forwarded to stderr: {stderr}"
    );
    assert!(
        stderr.contains("visible-stderr"),
        "command stderr lost: {stderr}"
    );
}

fn list_trace_entries(pid: u32) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(std::env::temp_dir())
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(&format!("confwhich.{pid}.")))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// confwhich is killed by `signame` mid-run; the private trace directory
/// must not be left behind, and it must have been mode 0700 while alive.
fn check_cleanup_on_signal(signame: &str, sig: i32, expected_exit: i32) {
    if !have_strace() {
        eprintln!("skipping: strace is not installed");
        return;
    }
    use std::io::Write as _;
    let _ = std::io::stdout().flush();

    let mut child = Command::new(confwhich_bin())
        .arg("--")
        .arg("sleep")
        .arg("5")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn confwhich");
    let pid = child.id();

    // Give confwhich time to start tracing.
    std::thread::sleep(std::time::Duration::from_millis(800));

    // Sanity: the private trace directory exists and is 0700.
    let entries = list_trace_entries(pid);
    assert!(
        !entries.is_empty(),
        "test is vacuous: no trace dir seen for pid {pid}"
    );
    use std::os::unix::fs::PermissionsExt as _;
    for e in &entries {
        let mode = std::fs::metadata(e)
            .expect("stat trace dir")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700, "trace dir not private: {e:?}");
    }

    let kill_ok = Command::new("kill")
        .arg("-s")
        .arg(signame)
        .arg(pid.to_string())
        .status()
        .expect("run kill")
        .success();
    assert!(kill_ok, "failed to send {signame}");

    let status = child.wait().expect("wait confwhich");
    assert_eq!(
        status.code(),
        Some(expected_exit),
        "expected exit {expected_exit} (128+{sig}), got {status:?}"
    );

    // The trace directory must be gone.
    let leftovers = list_trace_entries(pid);
    assert!(
        leftovers.is_empty(),
        "trace files left behind after {signame}: {leftovers:?}"
    );
}

#[test]
fn removes_trace_dir_on_sigterm() {
    check_cleanup_on_signal("TERM", 15, 143);
}

#[test]
fn interactive_command_reads_input_on_pty() {
    if !have_strace() {
        eprintln!("skipping: strace is not installed");
        return;
    }
    // `script` runs confwhich on a pseudo-terminal; head -n1 must be able
    // to read a line typed into that terminal. If the traced command is
    // moved out of the foreground process group it gets SIGTTIN and hangs.
    let out = Command::new("sh")
        .arg("-c")
        .arg(
            "echo typed-line | timeout 10 \
             script -qec '\"$CONFWHICH\" -- head -n1' /dev/null",
        )
        .env("CONFWHICH", confwhich_bin())
        .output()
        .expect("run script");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(
        out.status.code(),
        Some(0),
        "confwhich hung or failed on a pty (status {:?}); stdout: {stdout}",
        out.status.code()
    );
    assert!(
        stdout.contains("typed-line"),
        "head did not read the typed line: {stdout}"
    );
    assert!(
        stdout.contains("config files shown"),
        "no report printed: {stdout}"
    );
}

#[test]
fn sigint_does_not_exit_confwhich() {
    if !have_strace() {
        eprintln!("skipping: strace is not installed");
        return;
    }
    // A command that ignores SIGINT and finishes on its own: Ctrl-C must
    // not kill confwhich; it waits for strace and still prints the report.
    let mut child = Command::new(confwhich_bin())
        .arg("--")
        .arg("sh")
        .arg("-c")
        .arg("trap '' INT; sleep 2; exit 0")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn confwhich");

    std::thread::sleep(std::time::Duration::from_millis(600));
    Command::new("kill")
        .arg("-INT")
        .arg(child.id().to_string())
        .status()
        .expect("send SIGINT");
    std::thread::sleep(std::time::Duration::from_millis(400));

    // confwhich must still be running after SIGINT.
    let done = child.try_wait().expect("try_wait");
    assert!(
        done.is_none(),
        "confwhich exited on SIGINT instead of waiting: {done:?}"
    );

    let out = child.wait_with_output().expect("wait_with_output");
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        stdout.contains("config files shown"),
        "report not printed after SIGINT: {stdout}"
    );
}

/// PIDs whose full command line matches `pattern` (pgrep -f).
fn pgrep_pids(pattern: &str) -> Vec<u32> {
    let out = Command::new("pgrep")
        .arg("-f")
        .arg(pattern)
        .output()
        .expect("run pgrep");
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .filter_map(|s| s.parse().ok())
        .collect()
}

#[test]
fn sigterm_kills_strace_and_traced_command() {
    if !have_strace() {
        eprintln!("skipping: strace is not installed");
        return;
    }
    let mut child = Command::new(confwhich_bin())
        .arg("--")
        .arg("sleep")
        .arg("30")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn confwhich");

    // Give confwhich time to start tracing.
    std::thread::sleep(std::time::Duration::from_millis(800));

    // Sanity: the traced command is alive under confwhich (confwhich,
    // strace, and sleep all match "sleep 30" in their command lines).
    let alive = pgrep_pids("sleep 30");
    assert!(
        alive.len() >= 2,
        "test is vacuous: no traced processes running ({alive:?})"
    );

    Command::new("kill")
        .arg(child.id().to_string())
        .status()
        .expect("run kill");
    let status = child.wait().expect("wait confwhich");
    assert_eq!(status.code(), Some(143), "expected 128+SIGTERM");

    // Give children a moment to die, then verify nothing is orphaned.
    std::thread::sleep(std::time::Duration::from_millis(500));
    let orphans = pgrep_pids("sleep 30");
    assert!(
        orphans.is_empty(),
        "strace/traced command left running after SIGTERM: {orphans:?}"
    );
}

#[test]
fn missing_strace_gives_clear_error() {
    // Only meaningful on a machine where strace is absent.
    if have_strace() {
        return;
    }
    let out = Command::new(confwhich_bin())
        .arg("--")
        .arg("true")
        .output()
        .expect("run confwhich");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("strace is not installed"),
        "unclear error: {stderr}"
    );
}

/// Build a real git repository with typical project files: Cargo.toml,
/// package.json, a dotfile and an untracked .github/ tree, everything
/// else committed. Returns the repo path.
///
/// The commit happens at least one second after the files are written,
/// so git's "racily clean" check cannot make `git status` re-open the
/// tracked files (it must only stat them).
fn make_git_repo(base: &std::path::Path) -> std::path::PathBuf {
    let repo = base.join("repo");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
    std::fs::create_dir_all(repo.join(".github/workflows")).expect("mkdir .github/workflows");
    std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"demo\"\n").expect("Cargo.toml");
    std::fs::write(repo.join("package.json"), "{}\n").expect("package.json");
    std::fs::write(repo.join(".env"), "DEMO=1\n").expect(".env");
    std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").expect("src/main.rs");
    std::fs::write(repo.join(".github/workflows/ci.yml"), "on: push\n")
        .expect(".github/workflows/ci.yml");

    std::thread::sleep(std::time::Duration::from_millis(1100));

    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["-c", "init.defaultBranch=main", "init", "-q"]);
    git(&["add", "Cargo.toml", "package.json", ".env", "src/main.rs"]);
    git(&[
        "-c",
        "user.name=confwhich-test",
        "-c",
        "user.email=confwhich-test@example.com",
        "commit",
        "-qm",
        "initial",
    ]);
    repo
}

/// Run `confwhich --json -- git status` inside `repo` and return the
/// (path, status) pairs of the report. `extra` are confwhich options.
fn confwhich_git_status(
    repo: &std::path::Path,
    home: &std::path::Path,
    extra: &[&str],
) -> Vec<(String, String)> {
    let excludes = repo.join("excludes-missing.conf");
    let out = Command::new(confwhich_bin())
        .args(extra)
        .arg("--json")
        .arg("--")
        .arg("git")
        .arg("-c")
        .arg(format!("core.excludesFile={}", excludes.display()))
        .arg("status")
        .current_dir(repo)
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("run confwhich");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(
        out.status.code(),
        Some(0),
        "git status failed: {stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON report");
    v["files"]
        .as_array()
        .expect("files array")
        .iter()
        .map(|f| {
            (
                f["path"].as_str().unwrap_or_default().to_string(),
                f["status"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// `git status` in a real repository must not flood the default report
/// with every tracked file it stat'ed, nor with the directories it
/// opened for listing. `--all` keeps showing them.
#[test]
fn git_status_noise_is_filtered() {
    if !have_strace() {
        eprintln!("skipping: strace is not installed");
        return;
    }
    if !have_git() {
        eprintln!("skipping: git is not installed");
        return;
    }
    let base = std::env::temp_dir().join(format!(
        "confwhich-git-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&base).expect("temp dir");
    let home = base.join("home");
    std::fs::create_dir_all(&home).expect("scratch home");
    let repo = make_git_repo(&base);
    let p = |rel: &str| repo.join(rel).display().to_string();
    let root = repo.display().to_string();

    let files = confwhich_git_status(&repo, &home, &[]);
    let has = |rel: &str| files.iter().any(|(path, _)| *path == p(rel));
    let status_of = |rel: &str| {
        files
            .iter()
            .find(|(path, _)| *path == p(rel))
            .map(|(_, s)| s.as_str())
    };

    // Tracked files git only stat'ed: hidden by the default filter.
    assert!(
        !has("Cargo.toml"),
        "checked-only Cargo.toml leaked: {files:?}"
    );
    assert!(
        !has("package.json"),
        "checked-only package.json leaked: {files:?}"
    );
    assert!(
        !has(".github/workflows/ci.yml"),
        "checked-only ci.yml leaked: {files:?}"
    );
    // Directories opened only for listing: hidden too.
    assert!(!has(".github"), "listing-only .github leaked: {files:?}");
    assert!(!has("src"), "listing-only src leaked: {files:?}");
    assert!(
        !files.iter().any(|(path, _)| *path == root),
        "repo root listing leaked: {files:?}"
    );
    // Dotfiles stay visible even when only checked.
    assert_eq!(status_of(".env"), Some("checked-only"), "files: {files:?}");
    // Missing files in the project stay visible.
    assert_eq!(
        status_of("excludes-missing.conf"),
        Some("not-found"),
        "files: {files:?}"
    );

    // --all keeps showing everything.
    let all = confwhich_git_status(&repo, &home, &["--all"]);
    let all_has = |rel: &str| all.iter().any(|(path, _)| *path == p(rel));
    assert!(
        all_has("Cargo.toml"),
        "Cargo.toml missing from --all: {all:?}"
    );
    assert!(
        all_has("package.json"),
        "package.json missing from --all: {all:?}"
    );
    assert!(
        all.iter()
            .any(|(path, s)| *path == p(".github") && s == "opened"),
        "directory listing missing from --all: {all:?}"
    );

    let _ = std::fs::remove_dir_all(&base);
}
