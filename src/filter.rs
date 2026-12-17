//! Classification of traced paths into "likely config file" vs "hidden".
//!
//! All filtering rules live here, as pure functions, so they are easy to
//! test and reason about. `--all` skips this module entirely.

use std::path::Path;

use crate::parser::{AccessStatus, FileEvent};

/// Common config file extensions.
const CONFIG_EXTENSIONS: &[&str] = &[
    "conf",
    "cfg",
    "ini",
    "toml",
    "yaml",
    "yml",
    "rc",
    "cnf",
    "env",
    "json",
    "properties",
    "plist",
];

/// Exact /etc paths that are dynamic-loader internals, not application
/// config. Hidden by default; `--all` still shows them.
const HIDDEN_ETC_PATHS: &[&str] = &["/etc/ld.so.cache", "/etc/ld.so.preload"];

/// Path prefixes that never count as configuration.
const ALWAYS_HIDE_PREFIXES: &[&str] = &[
    "/proc",
    "/sys",
    "/dev",
    "/run",
    "/tmp",
    "/var/cache",
    "/var/log",
    "/usr/lib",
    "/usr/share",
    "/lib",
    "/lib64",
    "/bin",
    "/sbin",
    "/opt/procursus",
];

/// Whether an event is shown in the default (non-`--all`) report.
///
/// Extends the path-based rules below with status-aware noise reduction,
/// so that e.g. `confwhich -- git status` does not drown the real config
/// in every tracked file git happened to stat:
///
/// - directories opened only for listing (worktree scans) are hidden;
/// - inside the project directory, "checked-only" entries are hidden
///   unless the file name starts with a dot;
/// - `missing`, `denied` and `opened` files keep the path-based
///   classification below, unchanged.
pub fn show_event(e: &FileEvent, ctx: &FilterContext) -> bool {
    // A directory that was only opened for listing is never a config
    // file. Failed opens keep their missing/denied status and fall
    // through to the normal rules.
    if e.is_directory && e.status == AccessStatus::Opened {
        return false;
    }
    // In the project dir, stat-only checks on regular files are usually
    // bookkeeping (git stat'ing tracked files), not config probing.
    if e.status == AccessStatus::Checked && in_project(&e.path, ctx) {
        return file_name_of(Path::new(&e.path)).is_some_and(|n| n.starts_with('.'));
    }
    is_likely_config(&e.path, ctx)
}

/// Decides whether a path should be shown as a likely config file.
pub fn is_likely_config(path: &str, ctx: &FilterContext) -> bool {
    let p = Path::new(path);

    let home = ctx.home.as_str();
    let xdg = ctx.xdg_config_home.as_str();

    let in_home = !home.is_empty() && path.starts_with(&format!("{home}/"));
    let in_proj = in_project(path, ctx);

    // Files in the project directory are shown even when the project
    // lives under a normally-hidden prefix such as /tmp.
    if in_proj {
        if let Some(name) = file_name_of(p) {
            if name.starts_with('.') {
                return true;
            }
        }
        if has_config_extension(p) {
            return true;
        }
    }

    if is_kernel_or_device(path) || is_shared_library(p) || is_locale(p) || is_cache(p) {
        return false;
    }
    if HIDDEN_ETC_PATHS.contains(&path) {
        return false;
    }

    // Explicit config trees.
    if path == "/etc" || path.starts_with("/etc/") {
        return true;
    }
    if !xdg.is_empty() && path.starts_with(&format!("{xdg}/")) {
        return true;
    }
    if path.starts_with(&format!("{home}/.config/")) {
        return true;
    }
    // Dotfiles in $HOME: ~/.gitconfig, ~/.npmrc, ~/.config already covered.
    if in_home {
        if let Some(name) = file_name_of(p) {
            if name.starts_with('.') {
                return true;
            }
        }
    }
    // Common config extensions under the user's own trees.
    has_config_extension(p) && (in_home || path.starts_with("/etc/"))
}

/// Context the filter needs: the user's home, XDG_CONFIG_HOME, and the
/// directory the traced command was started in.
#[derive(Debug, Clone)]
pub struct FilterContext {
    pub home: String,
    pub xdg_config_home: String,
    pub project_dir: String,
}

impl FilterContext {
    /// Build from the current environment. Never reads variable *values*
    /// into the report; this is only used for prefix matching.
    pub fn from_env() -> Self {
        let home = std::env::var("HOME").unwrap_or_default();
        let xdg = std::env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|v| v.starts_with('/'))
            .unwrap_or_else(|| {
                if home.is_empty() {
                    String::new()
                } else {
                    format!("{home}/.config")
                }
            });
        let project_dir = std::env::current_dir()
            .map(|d| d.to_string_lossy().into_owned())
            .unwrap_or_default();
        FilterContext {
            home,
            xdg_config_home: xdg,
            project_dir,
        }
    }
}

fn file_name_of(p: &Path) -> Option<&str> {
    p.file_name().and_then(|s| s.to_str())
}

/// Whether a path is the project directory itself or lives under it.
fn in_project(path: &str, ctx: &FilterContext) -> bool {
    let proj = ctx.project_dir.as_str();
    !proj.is_empty() && proj != "/" && (path == proj || path.starts_with(&format!("{proj}/")))
}

fn is_kernel_or_device(path: &str) -> bool {
    ALWAYS_HIDE_PREFIXES
        .iter()
        .any(|prefix| path == *prefix || path.starts_with(&format!("{prefix}/")))
}

fn is_shared_library(p: &Path) -> bool {
    file_name_of(p).is_some_and(is_shared_library_name)
}

/// A shared library name ends in `.so`, `.so.<digits>`, `.so.<digits>.<digits>...`,
/// `.a`, or `.o`. Names that merely *contain* `.so` (e.g. `debian.sources`)
/// are not libraries.
fn is_shared_library_name(name: &str) -> bool {
    // Strip trailing `.<digits>` version segments.
    let mut n = name;
    while let Some(dot) = n.rfind('.') {
        let after = &n[dot + 1..];
        if !after.is_empty() && after.bytes().all(|b| b.is_ascii_digit()) {
            n = &n[..dot];
        } else {
            break;
        }
    }
    n.ends_with(".so") || n.ends_with(".a") || n.ends_with(".o")
}

fn is_locale(p: &Path) -> bool {
    p.to_str().is_some_and(|s| {
        s.starts_with("/usr/share/locale")
            || s.starts_with("/usr/share/i18n")
            || s.starts_with("/usr/share/zoneinfo")
            || s.contains("/locale/")
    })
}

fn is_cache(p: &Path) -> bool {
    p.to_str().is_some_and(|s| {
        s.contains("/.cache/") || s.starts_with("/var/cache") || s.ends_with("/.cache")
    })
}

fn has_config_extension(p: &Path) -> bool {
    file_name_of(p).is_some_and(|name| {
        let lower = name.to_ascii_lowercase();
        CONFIG_EXTENSIONS
            .iter()
            .any(|ext| lower.ends_with(&format!(".{ext}")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> FilterContext {
        FilterContext {
            home: "/home/user".into(),
            xdg_config_home: "/home/user/.config".into(),
            project_dir: "/home/user/proj".into(),
        }
    }

    #[test]
    fn etc_files_are_config() {
        assert!(is_likely_config("/etc/passwd", &ctx()));
        assert!(is_likely_config("/etc/ssl/openssl.cnf", &ctx()));
    }

    #[test]
    fn xdg_config_is_config() {
        assert!(is_likely_config(
            "/home/user/.config/app/settings.toml",
            &ctx()
        ));
    }

    #[test]
    fn custom_xdg_config_home_is_config() {
        let mut c = ctx();
        c.xdg_config_home = "/data/cfg".into();
        assert!(is_likely_config("/data/cfg/app.conf", &c));
    }

    #[test]
    fn home_dotfiles_are_config() {
        assert!(is_likely_config("/home/user/.gitconfig", &ctx()));
        assert!(is_likely_config("/home/user/.npmrc", &ctx()));
    }

    #[test]
    fn project_dotfiles_are_config() {
        assert!(is_likely_config("/home/user/proj/.env", &ctx()));
    }

    #[test]
    fn shared_libraries_hidden() {
        assert!(!is_likely_config("/lib/x86_64-linux-gnu/libc.so.6", &ctx()));
        assert!(!is_likely_config(
            "/usr/lib/x86_64-linux-gnu/libcrypto.so.3",
            &ctx()
        ));
    }

    #[test]
    fn kernel_pseudo_fs_hidden() {
        assert!(!is_likely_config("/proc/self/maps", &ctx()));
        assert!(!is_likely_config("/sys/devices/x", &ctx()));
        assert!(!is_likely_config("/dev/null", &ctx()));
    }

    #[test]
    fn locale_files_hidden() {
        assert!(!is_likely_config(
            "/usr/share/locale/en_US/LC_MESSAGES/git.mo",
            &ctx()
        ));
    }

    #[test]
    fn caches_hidden() {
        assert!(!is_likely_config("/home/user/.cache/app/cache.db", &ctx()));
        assert!(!is_likely_config("/var/cache/apt/pkgcache.bin", &ctx()));
    }

    #[test]
    fn binary_itself_hidden() {
        assert!(!is_likely_config("/usr/bin/git", &ctx()));
    }

    #[test]
    fn random_home_file_without_config_extension_hidden() {
        assert!(!is_likely_config("/home/user/notes.txt", &ctx()));
        assert!(!is_likely_config("/home/user/photo.jpg", &ctx()));
    }

    #[test]
    fn config_extension_in_etc_or_home_or_project_shown() {
        assert!(is_likely_config("/etc/xyz.conf", &ctx()));
        assert!(is_likely_config("/home/user/app.conf", &ctx()));
        assert!(is_likely_config("/home/user/proj/override.toml", &ctx()));
    }

    #[test]
    fn config_extension_elsewhere_hidden() {
        assert!(!is_likely_config("/usr/share/doc/app/example.conf", &ctx()));
        assert!(!is_likely_config("/var/lib/app/data.ini", &ctx()));
    }

    #[test]
    fn hidden_project_dir_root_does_not_swallow_everything() {
        // project_dir "/" must not make "/x.conf" match everywhere.
        let mut c = ctx();
        c.project_dir = "/".into();
        assert!(!is_likely_config("/x.conf", &c));
    }

    // ---- regression tests for reported bugs ----

    #[test]
    fn json_extension_is_config() {
        assert!(is_likely_config("/home/user/app.json", &ctx()));
        assert!(is_likely_config("/home/user/proj/settings.json", &ctx()));
    }

    #[test]
    fn sources_file_is_not_a_shared_library() {
        // "debian.sources" contains ".so" but is not a library.
        assert!(!is_shared_library(Path::new("/etc/apt/debian.sources")));
        // Real libraries still match.
        assert!(is_shared_library(Path::new("/lib/libc.so.6")));
        assert!(is_shared_library(Path::new("/usr/lib/libcrypto.so.3")));
        assert!(is_shared_library(Path::new("/lib/libfoo.so")));
        // ...and a dotfile containing ".so" is shown again.
        assert!(is_likely_config("/home/user/.debian.sources", &ctx()));
    }

    #[test]
    fn project_files_under_tmp_are_shown() {
        let mut c = ctx();
        c.project_dir = "/tmp/myproj".into();
        assert!(is_likely_config("/tmp/myproj/.env", &c));
        assert!(is_likely_config("/tmp/myproj/settings.json", &c));
        // Non-config files in the project stay hidden.
        assert!(!is_likely_config("/tmp/myproj/notes.txt", &c));
        // Other /tmp paths are still hidden.
        assert!(!is_likely_config("/tmp/other/.env", &c));
        assert!(!is_likely_config("/tmp/x.conf", &c));
    }

    #[test]
    fn loader_internals_hidden_by_default() {
        // /etc/ld.so.cache and /etc/ld.so.preload are dynamic-loader
        // internals, not application config.
        assert!(!is_likely_config("/etc/ld.so.cache", &ctx()));
        assert!(!is_likely_config("/etc/ld.so.preload", &ctx()));
        // Other /etc files are still shown.
        assert!(is_likely_config("/etc/ld.so.conf.d/something.conf", &ctx()));
        assert!(is_likely_config("/etc/nsswitch.conf", &ctx()));
    }

    // ---- status-aware noise reduction (show_event) ----

    fn ev(path: &str, status: AccessStatus, is_directory: bool) -> FileEvent {
        FileEvent {
            pid: Some(1),
            syscall: "openat".into(),
            path: path.into(),
            status,
            is_directory,
            order: 0,
        }
    }

    #[test]
    fn project_checked_noise_hidden_unless_dotfile() {
        // git stat'ing tracked files: hidden by name, even with a config
        // extension.
        assert!(!show_event(
            &ev("/home/user/proj/Cargo.toml", AccessStatus::Checked, false),
            &ctx()
        ));
        assert!(!show_event(
            &ev("/home/user/proj/package.json", AccessStatus::Checked, false),
            &ctx()
        ));
        assert!(!show_event(
            &ev(
                "/home/user/proj/.github/workflows/ci.yml",
                AccessStatus::Checked,
                false
            ),
            &ctx()
        ));
        // Dotfiles stay visible even when only checked.
        assert!(show_event(
            &ev("/home/user/proj/.env", AccessStatus::Checked, false),
            &ctx()
        ));
        assert!(show_event(
            &ev("/home/user/proj/.gitignore", AccessStatus::Checked, false),
            &ctx()
        ));
    }

    #[test]
    fn project_checked_noise_rule_only_applies_in_project() {
        // Outside the project dir, checked-only entries keep the
        // path-based classification (e.g. /etc/hosts stays visible).
        assert!(show_event(
            &ev("/etc/hosts", AccessStatus::Checked, false),
            &ctx()
        ));
    }

    #[test]
    fn missing_denied_opened_in_project_unchanged() {
        // Missing files keep the path-based rules: config-extension
        // probes still show up.
        assert!(show_event(
            &ev("/home/user/proj/app.toml", AccessStatus::NotFound, false),
            &ctx()
        ));
        // ...and so do denied and opened ones.
        assert!(show_event(
            &ev(
                "/home/user/proj/secret.conf",
                AccessStatus::PermissionDenied,
                false
            ),
            &ctx()
        ));
        assert!(show_event(
            &ev("/home/user/proj/.env", AccessStatus::Opened, false),
            &ctx()
        ));
        assert!(show_event(
            &ev("/home/user/proj/settings.toml", AccessStatus::Opened, false),
            &ctx()
        ));
        // Non-config files outside those rules stay hidden as before.
        assert!(!show_event(
            &ev("/home/user/proj/notes.txt", AccessStatus::NotFound, false),
            &ctx()
        ));
    }

    #[test]
    fn directories_opened_for_listing_hidden() {
        // Directory scans (e.g. worktree walking) are hidden, dot-named
        // or not, in the project or not.
        assert!(!show_event(
            &ev("/home/user/proj/.github", AccessStatus::Opened, true),
            &ctx()
        ));
        assert!(!show_event(
            &ev("/home/user/proj/src", AccessStatus::Opened, true),
            &ctx()
        ));
        assert!(!show_event(&ev("/etc", AccessStatus::Opened, true), &ctx()));
        // A missing directory keeps its missing status.
        assert!(show_event(
            &ev("/home/user/proj/.config", AccessStatus::NotFound, true),
            &ctx()
        ));
        // Regular opened files are unaffected.
        assert!(show_event(
            &ev("/home/user/proj/.env", AccessStatus::Opened, false),
            &ctx()
        ));
        assert!(show_event(
            &ev("/etc/nsswitch.conf", AccessStatus::Opened, false),
            &ctx()
        ));
    }
}
