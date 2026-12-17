//! Parser for strace output (file syscalls only).
//!
//! Handles:
//! - pid prefixes (both `12345  ...` and `[pid 12345] ...` forms)
//! - `<unfinished ...>` / `<... NAME resumed>` line pairs
//! - C-style escapes and octal sequences in quoted strings (incl. non-UTF-8)
//! - relative path resolution via per-pid cwd tracking (chdir/fchdir)
//! - directory file descriptors (`openat(3</etc>, "passwd", ...)`)
//!
//! Only pure parsing/classification lives here; no I/O.

use std::collections::HashMap;

/// Status of one file access, as classified from the syscall result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessStatus {
    /// open/openat succeeded (fd >= 0).
    Opened,
    /// stat/access family succeeded.
    Checked,
    /// failed with ENOENT / ENOTDIR (or another not-there error).
    NotFound,
    /// failed with EACCES / EPERM.
    PermissionDenied,
}

impl AccessStatus {
    /// Short stable key used in JSON output.
    pub fn as_str(self) -> &'static str {
        match self {
            AccessStatus::Opened => "opened",
            AccessStatus::Checked => "checked-only",
            AccessStatus::NotFound => "not-found",
            AccessStatus::PermissionDenied => "permission-denied",
        }
    }
}

/// One observed file access, path already resolved to absolute form.
#[derive(Debug, Clone)]
pub struct FileEvent {
    /// PID the event came from, when known.
    pub pid: Option<u32>,
    /// Syscall that produced the event.
    pub syscall: String,
    /// Resolved absolute path (best effort; may be non-UTF-8 lossy).
    pub path: String,
    pub status: AccessStatus,
    /// The call was an open-family syscall carrying the `O_DIRECTORY`
    /// flag, i.e. it targeted a directory (typically opened for listing).
    pub is_directory: bool,
    /// Start order of the syscall in the trace (line order), used to
    /// report access order even when calls interleave.
    pub order: usize,
}

/// Whether a syscall result line means an open-style success.
const OPEN_SYSCALLS: &[&str] = &["open", "openat", "openat2", "creat"];
/// stat / access family: success means the file was checked, not opened.
const CHECK_SYSCALLS: &[&str] = &[
    "stat",
    "lstat",
    "statx",
    "newfstatat",
    "fstatat",
    "fstatat64",
    "stat64",
    "lstat64",
    "access",
    "faccessat",
    "faccessat2",
];
/// Syscalls that change the per-pid cwd (parsed for path tracking only).
const CHDIR_SYSCALLS: &[&str] = &["chdir", "fchdir"];

/// Parser state: per-pid working directories and pending unfinished calls.
pub struct Parser {
    initial_cwd: String,
    cwd: HashMap<u32, String>,
    /// pid -> stack of unfinished calls (most recent last).
    pending: HashMap<u32, Vec<Pending>>,
    events: Vec<FileEvent>,
    /// Monotonic counter of syscall start order.
    order: usize,
}

#[derive(Debug)]
struct Pending {
    syscall: String,
    /// parsed args text between the outer parentheses (escaped form).
    args: String,
    /// Start order of the call in the trace.
    order: usize,
}

/// A line-level parse: pid, syscall name, raw args, and result text.
struct ParsedLine<'a> {
    pid: Option<u32>,
    syscall: String,
    args: Option<&'a str>,
    result: Option<&'a str>,
}

impl Parser {
    pub fn new(initial_cwd: impl Into<String>) -> Self {
        Parser {
            initial_cwd: initial_cwd.into(),
            cwd: HashMap::new(),
            pending: HashMap::new(),
            events: Vec::new(),
            order: 0,
        }
    }

    pub fn events(&self) -> &[FileEvent] {
        &self.events
    }

    /// Finalize the parse: sort events by syscall start order so the
    /// report follows access order even for interleaved calls.
    pub fn finish(&mut self) {
        self.events.sort_by_key(|e| e.order);
    }

    /// Feed one line of strace output.
    pub fn feed(&mut self, line: &str) {
        let line = line.trim_end_matches(['\n', '\r']);
        if line.is_empty() {
            return;
        }
        if let Some(parsed) = parse_resumed(line) {
            self.finish_pending(parsed);
            return;
        }
        let Some(parsed) = parse_line(line) else {
            return; // signals, exits, non-syscall noise: ignore
        };
        let Some(args) = parsed.args else {
            // `<unfinished ...>` line: args end before the marker.
            return;
        };
        let pid = parsed.pid.unwrap_or(0);
        if CHDIR_SYSCALLS.contains(&parsed.syscall.as_str()) {
            self.handle_chdir(pid, &parsed.syscall, args, parsed.result);
            return;
        }
        if !OPEN_SYSCALLS.contains(&parsed.syscall.as_str())
            && !CHECK_SYSCALLS.contains(&parsed.syscall.as_str())
        {
            return;
        }
        let status = match classify_result(parsed.result) {
            Some(s) => s,
            // No result on this line: it must be an unfinished call.
            None => {
                self.order += 1;
                self.pending.entry(pid).or_default().push(Pending {
                    syscall: parsed.syscall,
                    args: args.to_string(),
                    order: self.order,
                });
                return;
            }
        };
        self.order += 1;
        self.record(pid, parsed.syscall, args, status, self.order);
    }

    /// Merge a `<... NAME resumed> = RESULT` line with its pending call.
    fn finish_pending(&mut self, resumed: ParsedLine<'_>) {
        let pid = resumed.pid.unwrap_or(0);
        let stack = self.pending.get_mut(&pid);
        let Some(stack) = stack else { return };
        // Match the most recent unfinished call with the same syscall name.
        if let Some(pos) = stack.iter().rposition(|p| p.syscall == resumed.syscall) {
            let pending = stack.remove(pos);
            if let Some(result) = resumed.result {
                if let Some(status) = classify_result(Some(result)) {
                    self.record(pid, pending.syscall, &pending.args, status, pending.order);
                }
            }
        }
    }

    fn handle_chdir(&mut self, pid: u32, syscall: &str, args: &str, result: Option<&str>) {
        let ok = matches!(classify_result(result), Some(r) if r.is_success());
        if !ok {
            return;
        }
        let new_cwd = if syscall == "fchdir" {
            // fchdir(3</var>) = 0  -> the -y annotation carries the path.
            extract_fd_annotation(args).map(unescape)
        } else {
            extract_first_string(args).map(|raw| {
                let path = unescape(&raw);
                if path.starts_with('/') {
                    path
                } else {
                    join(&self.cwd_of(pid), &path)
                }
            })
        };
        if let Some(cwd) = new_cwd {
            self.cwd.insert(pid, cwd);
        }
    }

    fn cwd_of(&self, pid: u32) -> String {
        self.cwd
            .get(&pid)
            .cloned()
            .unwrap_or_else(|| self.initial_cwd.clone())
    }

    fn record(
        &mut self,
        pid: u32,
        syscall: String,
        args: &str,
        status: AccessStatus,
        order: usize,
    ) {
        let Some(raw) = extract_first_string(args) else {
            return;
        };
        let path = unescape(&raw);
        if path.is_empty() {
            return;
        }
        // Success on a stat/access syscall means "checked", not "opened".
        let status = if CHECK_SYSCALLS.contains(&syscall.as_str()) && status == AccessStatus::Opened
        {
            AccessStatus::Checked
        } else {
            status
        };
        let resolved = if path.starts_with('/') {
            path
        } else {
            // Relative path: resolve against dirfd if the call had one,
            // otherwise against the pid's cwd.
            // Annotations carry strace escapes (octal for non-ASCII) just
            // like quoted strings; decode them the same way.
            let base = extract_dirfd_base(args)
                .map(|b| unescape(&b))
                .unwrap_or_else(|| self.cwd_of(pid));
            join(&base, &path)
        };
        self.events.push(FileEvent {
            pid: Some(pid),
            syscall,
            path: resolved,
            status,
            is_directory: has_directory_flag(args),
            order,
        });
    }
}

/// True when an open-family call carries the `O_DIRECTORY` flag, i.e. it
/// targets a directory (opened for listing, e.g. by a worktree scan).
/// Flag names live outside the quoted path argument, so only text outside
/// quotes is scanned; a file literally named `O_DIRECTORY` must not match.
fn has_directory_flag(args: &str) -> bool {
    let bytes = args.as_bytes();
    let mut in_string = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => in_string = !in_string,
            b'\\' if in_string => i += 1, // skip escaped char
            b'O' if !in_string && bytes[i..].starts_with(b"O_DIRECTORY") => {
                let end = i + "O_DIRECTORY".len();
                // Must be a standalone token, not a longer flag name.
                if end >= bytes.len() || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
                {
                    return true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

impl AccessStatus {
    fn is_success(self) -> bool {
        matches!(self, AccessStatus::Opened | AccessStatus::Checked)
    }
}

/// Classify a `= RESULT` fragment. `None` means no result on this line
/// (unfinished call).
fn classify_result(result: Option<&str>) -> Option<AccessStatus> {
    let result = result?;
    let result = result.trim();
    if result.is_empty() || result == "?" {
        return None;
    }
    if let Some(errno) = result.strip_prefix("-1 ") {
        let errno = errno.trim();
        let code = errno.split_whitespace().next().unwrap_or("");
        return Some(match code {
            "EACCES" | "EPERM" => AccessStatus::PermissionDenied,
            _ => AccessStatus::NotFound,
        });
    }
    // Success: numeric return.
    Some(AccessStatus::Opened)
}

/// Split a full line into pid / syscall / args / result.
fn parse_line(line: &str) -> Option<ParsedLine<'_>> {
    let (pid, rest) = strip_pid(line);
    // Find syscall name: leading identifier before '('.
    let paren = rest.find('(')?;
    let syscall = rest[..paren].trim().to_string();
    if syscall.is_empty()
        || !syscall
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
    {
        return None;
    }
    // Find the matching close paren, skipping quoted strings. An
    // unfinished call has no close paren yet: `openat(... <unfinished ...>`.
    let after = &rest[paren + 1..];
    let (args, result) = match find_close_paren(after) {
        Some(close) => {
            let args = &after[..close];
            let result = after[close + 1..].trim();
            if let Some(r) = result.strip_prefix('=') {
                (args, r)
            } else if result.starts_with("<unfinished") {
                // e.g. `openat(...) <unfinished ...>` (defensive; normally
                // there is no close paren on unfinished lines).
                (args, "")
            } else {
                return None;
            }
        }
        None => {
            let pos = after.find("<unfinished ...>")?;
            let args = after[..pos].trim_end().trim_end_matches(',');
            // Empty result: classify_result returns None, which makes
            // feed() stash the call as pending.
            (args, "")
        }
    };
    Some(ParsedLine {
        pid,
        syscall,
        args: Some(args),
        result: Some(result),
    })
}

/// Parse a `<... NAME resumed> = RESULT` line.
fn parse_resumed(line: &str) -> Option<ParsedLine<'_>> {
    let (pid, rest) = strip_pid(line);
    let rest = rest.trim_start().strip_prefix("<... ")?;
    let name_end = rest.find(" resumed>")?;
    let syscall = rest[..name_end].trim().to_string();
    let after = &rest[name_end + " resumed>".len()..];
    // Real strace emits a stray `)` here: `<... openat resumed>) = 3`.
    let after = after.trim_start().strip_prefix(')').unwrap_or(after);
    let mut result = after.trim();
    if let Some(r) = result.strip_prefix('=') {
        result = r.trim();
    } else {
        result = "";
    }
    Some(ParsedLine {
        pid,
        syscall,
        args: None,
        result: Some(result),
    })
}

/// Remove and return the pid prefix of a line, if present.
fn strip_pid(line: &str) -> (Option<u32>, &str) {
    // Form: "[pid 12345] ..." (strace to stderr with -f)
    if let Some(rest) = line.strip_prefix("[pid ") {
        if let Some(end) = rest.find(']') {
            if let Ok(pid) = rest[..end].trim().parse::<u32>() {
                return (Some(pid), &rest[end + 1..]);
            }
        }
    }
    // Form: "12345  syscall(...)" (strace to file with -f)
    let split = line.find("  ");
    if let Some(idx) = split {
        if let Ok(pid) = line[..idx].trim().parse::<u32>() {
            return (Some(pid), &line[idx + 2..]);
        }
    }
    // Single space form: "12345 exit_group(0)" (some strace versions).
    if let Some(idx) = line.find(' ') {
        if let Ok(pid) = line[..idx].parse::<u32>() {
            return (Some(pid), &line[idx + 1..]);
        }
    }
    (None, line)
}

/// Find the index of the ')' that closes the argument list, skipping
/// quoted strings (with escapes).
fn find_close_paren(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut in_string = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => in_string = !in_string,
            b'\\' if in_string => i += 1, // skip escaped char
            b')' if !in_string => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

/// Extract the first quoted string (the file path argument), including the
/// quotes. Returns None when the call has no string argument.
fn extract_first_string(args: &str) -> Option<String> {
    let start = args.find('"')?;
    let bytes = args.as_bytes();
    let mut out = String::new();
    out.push('"');
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                out.push('"');
                return Some(out);
            }
            b'\\' if i + 1 < bytes.len() => {
                out.push('\\');
                out.push(bytes[i + 1] as char);
                i += 1;
            }
            b => out.push(b as char),
        }
        i += 1;
    }
    None
}

/// Decode strace's C-style escaping into a String (lossy for non-UTF-8).
fn unescape(quoted: &str) -> String {
    let inner = quoted
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(quoted);
    let mut out: Vec<u8> = Vec::with_capacity(inner.len());
    let bytes = inner.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => {
                let c = bytes[i + 1];
                i += 2;
                match c {
                    b'n' => out.push(b'\n'),
                    b't' => out.push(b'\t'),
                    b'r' => out.push(b'\r'),
                    b'0'..=b'7' => {
                        // Octal sequence: up to 3 digits.
                        let mut val = (c - b'0') as u32;
                        let mut digits = 1;
                        while digits < 3 && i < bytes.len() && (b'0'..=b'7').contains(&bytes[i]) {
                            val = val * 8 + (bytes[i] - b'0') as u32;
                            i += 1;
                            digits += 1;
                        }
                        out.push((val & 0xff) as u8);
                    }
                    other => out.push(other),
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The first argument of a syscall call, up to the comma that ends it.
/// The `-y` fd annotation (`3</home/u/My Project>`) may contain commas
/// and spaces, so a plain `split(',')` would truncate it; scan past the
/// `<...>` annotation instead.
fn first_arg(args: &str) -> &str {
    let mut in_angle = false;
    for (i, c) in args.char_indices() {
        match c {
            '<' => in_angle = true,
            '>' => in_angle = false,
            ',' | '"' if !in_angle => return &args[..i],
            _ => {}
        }
    }
    args
}

/// Extract the path from an fd annotation like `3</etc>` in the first
/// argument. Only used for fchdir.
fn extract_fd_annotation(args: &str) -> Option<&str> {
    let first = first_arg(args).trim();
    let start = first.find('<')?;
    let end = first.rfind('>')?;
    if end > start {
        Some(&first[start + 1..end])
    } else {
        None
    }
}

/// Determine the directory a relative openat path is relative to:
/// the `-y` fd annotation of the first arg, if present.
fn extract_dirfd_base(args: &str) -> Option<String> {
    let first = first_arg(args).trim();
    if first == "AT_FDCWD" {
        return None; // caller falls back to pid cwd
    }
    if let Some(start) = first.find('<') {
        if let Some(end) = first.rfind('>') {
            if end > start {
                // The whole `<...>` content is the path; spaces and
                // commas are legal in paths.
                return Some(first[start + 1..end].to_string());
            }
        }
    }
    // Bare fd number with no annotation: cannot resolve.
    None
}

/// Join a base directory and a relative path into an absolute path.
fn join(base: &str, rel: &str) -> String {
    let rel = rel.strip_prefix("./").unwrap_or(rel);
    if rel == "." {
        return base.to_string();
    }
    let base = base.trim_end_matches('/');
    let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(seg),
        }
    }
    format!("/{}", parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_all(lines: &[&str]) -> Parser {
        let mut p = Parser::new("/home/user/proj");
        for l in lines {
            p.feed(l);
        }
        p.finish();
        p
    }

    #[test]
    fn absolute_path_open() {
        let p = parse_all(&["1234  openat(AT_FDCWD, \"/etc/passwd\", O_RDONLY) = 3"]);
        assert_eq!(p.events().len(), 1);
        let e = &p.events()[0];
        assert_eq!(e.path, "/etc/passwd");
        assert_eq!(e.status, AccessStatus::Opened);
        assert_eq!(e.pid, Some(1234));
    }

    #[test]
    fn enoent_is_not_found() {
        let p = parse_all(&[
            "1234  stat(\"/etc/nonexistent.conf\", {st_mode=0}, 0) = -1 ENOENT (No such file or directory)",
        ]);
        assert_eq!(p.events()[0].status, AccessStatus::NotFound);
    }

    #[test]
    fn eacces_is_permission_denied() {
        let p = parse_all(&[
            "1234  openat(AT_FDCWD, \"/etc/shadow\", O_RDONLY) = -1 EACCES (Permission denied)",
        ]);
        assert_eq!(p.events()[0].status, AccessStatus::PermissionDenied);
    }

    #[test]
    fn stat_success_is_checked() {
        let p = parse_all(&["1234  stat(\"/etc/hosts\", {st_mode=..., ...}) = 0"]);
        assert_eq!(p.events()[0].status, AccessStatus::Checked);
    }

    #[test]
    fn directory_open_flag_is_recorded() {
        let p = parse_all(&[
            "1234  openat(AT_FDCWD, \"/tmp/repo/.github\", O_RDONLY|O_CLOEXEC|O_DIRECTORY) = 3",
        ]);
        assert_eq!(p.events()[0].status, AccessStatus::Opened);
        assert!(p.events()[0].is_directory);
        // Without the flag it is just a regular open.
        let p = parse_all(&["1234  openat(AT_FDCWD, \"/etc/passwd\", O_RDONLY) = 3"]);
        assert!(!p.events()[0].is_directory);
    }

    #[test]
    fn openat2_struct_flags_are_scanned() {
        let p = parse_all(&[
            "1234  openat2(AT_FDCWD, \"/tmp/repo\", {flags=O_RDONLY|O_DIRECTORY, mode=0000, resolve=0}, 24) = 3",
        ]);
        assert!(p.events()[0].is_directory);
    }

    #[test]
    fn directory_flag_not_confused_by_quoted_name() {
        // A file literally named "O_DIRECTORY" must not set the flag.
        let p = parse_all(&["1234  openat(AT_FDCWD, \"O_DIRECTORY\", O_RDONLY) = 3"]);
        assert!(!p.events()[0].is_directory);
        // ...nor a longer flag that merely starts with it.
        let p = parse_all(&["1234  openat(AT_FDCWD, \"/tmp/x\", O_DIRECTORY_FOOBAR) = 3"]);
        assert!(!p.events()[0].is_directory);
    }

    #[test]
    fn failed_directory_open_stays_missing() {
        let p = parse_all(&[
            "1234  openat(AT_FDCWD, \"/tmp/repo/.github\", O_RDONLY|O_DIRECTORY) = -1 ENOENT (No such file or directory)",
        ]);
        assert_eq!(p.events()[0].status, AccessStatus::NotFound);
        assert!(p.events()[0].is_directory);
    }

    #[test]
    fn unfinished_and_resumed() {
        let p = parse_all(&[
            "1234  openat(AT_FDCWD, \"/etc/ld.so.cache\", O_RDONLY <unfinished ...>",
            "1234  <... openat resumed> = 3",
        ]);
        assert_eq!(p.events().len(), 1);
        assert_eq!(p.events()[0].path, "/etc/ld.so.cache");
        assert_eq!(p.events()[0].status, AccessStatus::Opened);
    }

    #[test]
    fn unfinished_resumed_with_bracket_pid() {
        let p = parse_all(&[
            "[pid 77] stat(\"/home/u/.gitconfig\",  <unfinished ...>",
            "[pid 77] <... stat resumed> = 0",
        ]);
        assert_eq!(p.events().len(), 1);
        assert_eq!(p.events()[0].status, AccessStatus::Checked);
    }

    #[test]
    fn interleaved_unfinished_between_pids() {
        let p = parse_all(&[
            "10  openat(AT_FDCWD, \"/etc/a.conf\", O_RDONLY <unfinished ...>",
            "11  openat(AT_FDCWD, \"/etc/b.conf\", O_RDONLY) = 5",
            "10  <... openat resumed> = 4",
        ]);
        assert_eq!(p.events().len(), 2);
        assert_eq!(p.events()[0].path, "/etc/a.conf");
        assert_eq!(p.events()[0].status, AccessStatus::Opened);
        assert_eq!(p.events()[1].path, "/etc/b.conf");
    }

    #[test]
    fn relative_path_resolved_against_cwd() {
        let p = parse_all(&["10  openat(AT_FDCWD, \"app.conf\", O_RDONLY) = 4"]);
        assert_eq!(p.events()[0].path, "/home/user/proj/app.conf");
    }

    #[test]
    fn chdir_updates_cwd_for_later_calls() {
        let p = parse_all(&[
            "10  chdir(\"/etc\") = 0",
            "10  openat(AT_FDCWD, \"hosts\", O_RDONLY) = 4",
        ]);
        assert_eq!(p.events()[0].path, "/etc/hosts");
    }

    #[test]
    fn chdir_failure_does_not_change_cwd() {
        let p = parse_all(&[
            "10  chdir(\"/etc/nope\") = -1 ENOENT (No such file or directory)",
            "10  openat(AT_FDCWD, \"x.conf\", O_RDONLY) = 4",
        ]);
        assert_eq!(p.events()[0].path, "/home/user/proj/x.conf");
    }

    #[test]
    fn dirfd_annotation_used_for_relative_path() {
        let p = parse_all(&["10  openat(3</etc/nginx>, \"nginx.conf\", O_RDONLY) = 4"]);
        assert_eq!(p.events()[0].path, "/etc/nginx/nginx.conf");
    }

    #[test]
    fn dirfd_annotation_with_spaces_and_commas() {
        // strace -y annotations carry the raw path: spaces and commas
        // must not truncate it.
        let p = parse_all(&[
            "10  openat(4</home/u/My Project>, \"app.conf\", O_RDONLY) = 3",
            "11  openat(5</tmp/a,b>, \"x.conf\", O_RDONLY) = 3",
        ]);
        assert_eq!(p.events()[0].path, "/home/u/My Project/app.conf");
        assert_eq!(p.events()[1].path, "/tmp/a,b/x.conf");
    }

    #[test]
    fn dirfd_and_fchdir_annotations_are_unescaped() {
        // strace escapes non-ASCII bytes as octal inside annotations;
        // they must be decoded exactly like quoted path arguments.
        // \331\276 = 0xd9 0xbe = U+067E (پ).
        let p = parse_all(&[
            "10  openat(3</tmp/\\331\\276dir>, \"x.conf\", O_RDONLY) = 3",
            "11  fchdir(3</tmp/\\331\\276dir>) = 0",
            "11  openat(AT_FDCWD, \"y.conf\", O_RDONLY) = 3",
        ]);
        assert_eq!(p.events()[0].path, "/tmp/پdir/x.conf");
        assert_eq!(p.events()[1].path, "/tmp/پdir/y.conf");
    }

    #[test]
    fn fchdir_with_annotation() {
        let p = parse_all(&[
            "10  fchdir(3</var>) = 0",
            "10  openat(AT_FDCWD, \"log.conf\", O_RDONLY) = 4",
        ]);
        assert_eq!(p.events()[0].path, "/var/log.conf");
    }

    #[test]
    fn dotdot_resolution() {
        let p = parse_all(&[
            "10  openat(AT_FDCWD, \"../../../etc/hosts\", O_RDONLY) = 4",
            "10  openat(AT_FDCWD, \"../etc/../etc/hosts\", O_RDONLY) = 4",
        ]);
        assert_eq!(p.events()[0].path, "/etc/hosts");
        assert_eq!(p.events()[1].path, "/home/user/etc/hosts");
    }

    #[test]
    fn escaped_quotes_and_octal() {
        let p = parse_all(&[
            "10  openat(AT_FDCWD, \"a\\\"b.conf\", O_RDONLY) = 4",
            "11  openat(AT_FDCWD, \"\\346\\226\\207.conf\", O_RDONLY) = 4",
        ]);
        assert_eq!(p.events()[0].path, "/home/user/proj/a\"b.conf");
        assert_eq!(p.events()[1].path, "/home/user/proj/\u{6587}.conf");
    }

    #[test]
    fn non_syscall_lines_ignored() {
        let p = parse_all(&[
            "10  --- SIGCHLD {si_signo=SIGCHLD} ---",
            "10  exit_group(0) = ?",
            "strace: Process 10 attached",
            "",
        ]);
        assert!(p.events().is_empty());
    }

    #[test]
    fn newfstatat_with_dirfd() {
        let p = parse_all(&["10  newfstatat(4</etc>, \"ssl/openssl.cnf\", {st_mode=0}, 0) = 0"]);
        assert_eq!(p.events()[0].path, "/etc/ssl/openssl.cnf");
        assert_eq!(p.events()[0].status, AccessStatus::Checked);
    }

    #[test]
    fn no_pid_prefix() {
        let p = parse_all(&["openat(AT_FDCWD, \"/etc/hosts\", O_RDONLY) = 3"]);
        assert_eq!(p.events()[0].path, "/etc/hosts");
        assert_eq!(p.events()[0].pid, Some(0));
    }

    #[test]
    fn events_keep_input_order() {
        let p = parse_all(&[
            "10  stat(\"/etc/a.conf\", ...) = 0",
            "11  stat(\"/etc/b.conf\", ...) = 0",
            "10  stat(\"/etc/c.conf\", ...) = 0",
        ]);
        let paths: Vec<_> = p.events().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec!["/etc/a.conf", "/etc/b.conf", "/etc/c.conf"]);
    }

    // ---- fixture-driven tests ----

    fn fixture(name: &str) -> String {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
        let path = format!("{dir}/{name}");
        match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => panic!("cannot read fixture {path}: {e}"),
        }
    }

    fn run_fixture(name: &str) -> Parser {
        let mut p = Parser::new("/home/user/proj");
        for line in fixture(name).lines() {
            p.feed(line);
        }
        p.finish();
        p
    }

    #[test]
    fn fixture_full_trace() {
        let p = run_fixture("full.trace");
        assert!(!p.events().is_empty());
        let paths: Vec<_> = p.events().iter().map(|e| e.path.as_str()).collect();
        // Order must follow file order.
        assert!(paths.contains(&"/etc/ld.so.cache"));
        assert!(paths.contains(&"/etc/nsswitch.conf"));
        // No unresolved relative paths left behind.
        for e in p.events() {
            assert!(e.path.starts_with('/'), "unresolved path: {}", e.path);
        }
    }

    #[test]
    fn fixture_json_confs_statuses() {
        let p = run_fixture("json_confs.trace");
        let hosts = p
            .events()
            .iter()
            .find(|e| e.path == "/etc/nsswitch.conf")
            .expect("nsswitch.conf present");
        assert_eq!(hosts.status, AccessStatus::Opened);
        let missing = p
            .events()
            .iter()
            .find(|e| e.path == "/etc/nonexistent.conf")
            .expect("nonexistent.conf probe present");
        assert_eq!(missing.status, AccessStatus::NotFound);
    }

    // ---- real recorded traces (strace 6.x, -f -y -s 4096) ----

    #[test]
    fn fixture_real_probe_trace() {
        // Recorded from a real script reading /etc files.
        let mut p = Parser::new("/tmp");
        for line in fixture("probe.trace").lines() {
            p.feed(line);
        }
        p.finish();
        assert!(!p.events().is_empty());
        for e in p.events() {
            assert!(e.path.starts_with('/'), "unresolved path: {}", e.path);
        }
        assert!(p
            .events()
            .iter()
            .any(|e| e.path == "/etc/nsswitch.conf" && e.status == AccessStatus::Opened));
        assert!(p.events().iter().any(
            |e| e.path == "/etc/definitely-missing.conf" && e.status == AccessStatus::NotFound
        ));
    }

    #[test]
    fn fixture_real_parallel_trace() {
        // Recorded from parallel background processes; full of
        // <unfinished ...> / <... resumed> line pairs.
        let mut p = Parser::new("/tmp");
        for line in fixture("parallel.trace").lines() {
            p.feed(line);
        }
        p.finish();
        assert!(!p.events().is_empty());
        for e in p.events() {
            assert!(e.path.starts_with('/'), "unresolved path: {}", e.path);
        }
        // Every pending call must have been merged with its resume line:
        // an unmerged pending would drop the event entirely.
        assert!(p
            .events()
            .iter()
            .any(|e| e.path == "/etc/hosts" && e.status == AccessStatus::Opened));
        assert!(p
            .events()
            .iter()
            .any(|e| e.path == "/etc/hostname" && e.status == AccessStatus::Opened));
        // Unfinished lines that never resume (e.g. kill) simply vanish;
        // assert no duplicate empty paths leak through.
        assert!(p.events().iter().all(|e| !e.path.is_empty()));
    }
}
