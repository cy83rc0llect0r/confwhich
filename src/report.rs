//! Output formatting: human-readable and JSON.
//!
//! Reports file access only. Never prints environment variable values
//! or file contents.

use crate::parser::{AccessStatus, FileEvent};
use serde::Serialize;

/// One entry in the report: a path with the strongest status observed.
#[derive(Debug, Clone, Serialize)]
pub struct ReportEntry {
    pub path: String,
    #[serde(rename = "status")]
    pub status: &'static str,
    #[serde(rename = "pid", skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(rename = "syscall")]
    pub syscall: String,
}

#[derive(Serialize)]
pub struct JsonReport {
    pub command: Vec<String>,
    pub exit_code: i32,
    pub files: Vec<ReportEntry>,
}

/// Collapse events to one entry per path: first-seen order wins, but a
/// later access can upgrade the status (e.g. first stat, then open).
pub fn collapse(events: &[&FileEvent]) -> Vec<ReportEntry> {
    let mut out: Vec<ReportEntry> = Vec::new();
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for e in events {
        match index.get(&e.path) {
            Some(&i) => {
                if rank(e.status) > rank_from_str(out[i].status) {
                    out[i].status = e.status.as_str();
                }
            }
            None => {
                index.insert(e.path.clone(), out.len());
                out.push(ReportEntry {
                    path: e.path.clone(),
                    status: e.status.as_str(),
                    pid: e.pid,
                    syscall: e.syscall.clone(),
                });
            }
        }
    }
    out
}

fn rank(s: AccessStatus) -> u8 {
    match s {
        AccessStatus::PermissionDenied => 2,
        AccessStatus::NotFound => 1,
        AccessStatus::Checked => 3,
        AccessStatus::Opened => 4,
    }
}

fn rank_from_str(s: &str) -> u8 {
    match s {
        "permission-denied" => 2,
        "not-found" => 1,
        "checked-only" => 3,
        "opened" => 4,
        _ => 0,
    }
}

pub struct Style {
    pub color: bool,
}

impl Style {
    pub fn opened(&self, s: &str) -> String {
        self.paint("\x1b[32m", s)
    }
    pub fn checked(&self, s: &str) -> String {
        self.paint("\x1b[36m", s)
    }
    pub fn not_found(&self, s: &str) -> String {
        self.paint("\x1b[31m", s)
    }
    pub fn denied(&self, s: &str) -> String {
        self.paint("\x1b[33m", s)
    }
    pub fn dim(&self, s: &str) -> String {
        self.paint("\x1b[2m", s)
    }
    fn paint(&self, code: &str, s: &str) -> String {
        if self.color {
            format!("{code}{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
}

/// Render the human-readable report as lines (also used by tests).
pub fn human_lines(entries: &[ReportEntry], style: &Style, all: bool) -> Vec<String> {
    let mut lines = Vec::new();
    for e in entries {
        let word = match e.status {
            "opened" => "opened",
            "checked-only" => "checked",
            "not-found" => "missing",
            "permission-denied" => "denied",
            other => other,
        };
        // Pad the plain label BEFORE adding ANSI codes: escape bytes
        // would otherwise count as visible width and break alignment.
        let padded = format!("{word:>7}");
        let colored = match e.status {
            "opened" => style.opened(&padded),
            "checked-only" => style.checked(&padded),
            "not-found" => style.not_found(&padded),
            "permission-denied" => style.denied(&padded),
            _ => padded.clone(),
        };
        lines.push(format!(
            "{}  {}",
            style.dim(&format!("[{colored}]")),
            e.path
        ));
    }
    let scope = if all { "all files" } else { "config files" };
    let n = entries.len();
    let opened = entries.iter().filter(|e| e.status == "opened").count();
    lines.push(style.dim(&format!(
        "{n} {scope} shown ({opened} opened). Access order; existence does not imply use."
    )));
    lines
}

pub fn print_human(entries: &[ReportEntry], style: &Style, all: bool) {
    for line in human_lines(entries, style, all) {
        println!("{line}");
    }
}

/// Render the JSON report to stdout.
pub fn print_json(entries: &[ReportEntry], command: &[String], exit_code: i32) {
    let report = JsonReport {
        command: command.to_vec(),
        exit_code,
        files: entries.to_vec(),
    };
    // Failure to serialize our own simple structs is a bug; ignore politely.
    let _ = serde_json::to_writer_pretty(std::io::stdout(), &report);
    println!();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(path: &str, status: AccessStatus) -> FileEvent {
        FileEvent {
            pid: Some(1),
            syscall: "openat".into(),
            path: path.into(),
            status,
            is_directory: false,
            order: 0,
        }
    }

    #[test]
    fn collapse_keeps_first_order() {
        let e1 = event("/etc/a.conf", AccessStatus::NotFound);
        let e2 = event("/etc/b.conf", AccessStatus::Opened);
        let e3 = event("/etc/a.conf", AccessStatus::Opened);
        let out = collapse(&[&e1, &e2, &e3]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].path, "/etc/a.conf");
        assert_eq!(out[0].status, "opened"); // upgraded
        assert_eq!(out[1].path, "/etc/b.conf");
    }

    #[test]
    fn collapse_does_not_downgrade() {
        let e1 = event("/etc/a.conf", AccessStatus::Checked);
        let e2 = event("/etc/a.conf", AccessStatus::NotFound);
        let out = collapse(&[&e1, &e2]);
        assert_eq!(out[0].status, "checked-only");
    }

    #[test]
    fn json_report_serializes() {
        let entries = vec![ReportEntry {
            path: "/etc/a.conf".into(),
            status: "opened",
            pid: Some(1234),
            syscall: "openat".into(),
        }];
        let report = JsonReport {
            command: vec!["git".into(), "status".into()],
            exit_code: 0,
            files: entries,
        };
        let s = serde_json::to_string(&report).unwrap();
        assert!(s.contains("\"status\":\"opened\""));
        assert!(s.contains("/etc/a.conf"));
    }

    /// Remove ANSI escape sequences so visible width can be measured.
    fn strip_ansi(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for c2 in chars.by_ref() {
                    if c2 == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn colored_labels_are_aligned() {
        let mk = |status: &'static str| ReportEntry {
            path: "/x".into(),
            status,
            pid: None,
            syscall: "openat".into(),
        };
        let entries = vec![
            mk("opened"),
            mk("checked-only"),
            mk("not-found"),
            mk("permission-denied"),
        ];
        for color in [true, false] {
            let lines = human_lines(&entries, &Style { color }, false);
            for line in &lines[..entries.len()] {
                let plain = strip_ansi(line);
                assert!(plain.starts_with('['), "label lost: {plain:?}");
                // Visible label must be exactly "[xxxxxxx]" = 9 columns,
                // regardless of embedded color codes.
                assert_eq!(
                    plain.as_bytes()[8],
                    b']',
                    "label width varies in {plain:?} (color={color})"
                );
                assert!(
                    plain[11..].starts_with("/x"),
                    "path column not aligned in {plain:?} (color={color})"
                );
            }
        }
    }
}
