<div align="center">

<img src="https://raw.githubusercontent.com/cy83rc0llect0r/confwhich/main/assets/logo.png" width="600" alt="confwhich logo">

# confwhich

### Which config file did that command actually read?

Put `confwhich --` in front of any command and see every configuration file it **opened**, only **checked**, looked for but **did not find**, or was **denied**.

[![CI](https://github.com/cy83rc0llect0r/confwhich/actions/workflows/ci.yml/badge.svg)](https://github.com/cy83rc0llect0r/confwhich/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/confwhich?v=1&logo=rust)](https://crates.io/crates/confwhich)
[![PyPI](https://img.shields.io/pypi/v/confwhich?v=1&logo=pypi&logoColor=white)](https://pypi.org/project/confwhich/)
[![npm](https://img.shields.io/npm/v/confwhich?v=1&logo=npm)](https://www.npmjs.com/package/confwhich)
[![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](https://github.com/cy83rc0llect0r/confwhich/blob/main/LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.85%2B-orange?logo=rust)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/platform-Linux-lightgrey?logo=linux&logoColor=white)](#-limitations)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen)](https://github.com/cy83rc0llect0r/confwhich/pulls)
[![GitHub stars](https://img.shields.io/github/stars/cy83rc0llect0r/confwhich?style=social)](https://github.com/cy83rc0llect0r/confwhich/stargazers)
[![GitHub issues](https://img.shields.io/github/issues/cy83rc0llect0r/confwhich)](https://github.com/cy83rc0llect0r/confwhich/issues)
[![Last commit](https://img.shields.io/github/last-commit/cy83rc0llect0r/confwhich)](https://github.com/cy83rc0llect0r/confwhich/commits/main)

**[Quick start](#-quick-start)** · **[Features](#-features)** · **[Install](#-install)** · **[Usage](#-usage)** · **[Limitations](#-limitations)** · **[Issues](https://github.com/cy83rc0llect0r/confwhich/issues)**

<img src="https://raw.githubusercontent.com/cy83rc0llect0r/confwhich/main/assets/demo.png" width="900" alt="confwhich -- git status output">

</div>

---

## 🤔 Why?

You changed a setting and nothing happened. Is the program reading that file at all? Is there another one somewhere else? Reading raw `strace` output answers it, slowly. `confwhich` gives you the short list.

## ✨ Features

| | |
|---|---|
| 🔎 **Any command** | No plugins and no per-program rules: it watches the file syscalls. |
| 🚦 **Four clear states** | `opened`, `checked`, `missing`, `denied`, in access order. |
| 🧹 **Noise filtered** | Libraries, locales, caches, pseudo-filesystems — and plain files a command merely stat'ed in the current project (e.g. every tracked file `git status` touches) — are hidden. `--all` shows them. |
| 🧾 **JSON output** | `--json` keeps stdout clean for scripts. |
| ⌨️ **Stays out of the way** | Interactive commands work, `Ctrl-C` still prints the report, exit codes are passed through. |
| 🔒 **Careful** | Never prints file contents or environment values. The trace is kept in a private directory and removed. |

## 🚀 Quick start

```bash
sudo apt install strace
cargo install confwhich
confwhich -- git status
```

## 📦 Install

`confwhich` needs `strace` at run time.

| Method | Command | strace |
|---|---|---|
| Cargo (Rust 1.85+) | `cargo install confwhich` | install yourself |
| pipx | `pipx install confwhich` | install yourself |
| pip (in a virtualenv) | `pip install confwhich` | install yourself |
| npm | `npm install -g confwhich` | install yourself |
| Debian / Ubuntu | `.deb` from [Releases](https://github.com/cy83rc0llect0r/confwhich/releases) | installed by apt |

```bash
# .deb (pick x86_64 or aarch64)
sudo apt install ./confwhich-v0.1.1-x86_64-unknown-linux-musl.deb
```

## 🛠 Usage

```
confwhich [options] -- <command> [args...]
```

| Option | Effect |
|---|---|
| `--json` | JSON report on stdout; the command's own stdout goes to stderr |
| `--all` | Show every file touched |
| `--no-color` | Disable colors |

```bash
confwhich -- curl -s -o /dev/null https://example.com
confwhich --json -- git status | jq '.files[] | select(.status == "opened") | .path'
```

### Reading the output

| Status | Meaning |
|---|---|
| `opened` | the file was opened |
| `checked` | it was looked at (stat/access) but not opened |
| `missing` | the command looked for it and it was not there |
| `denied` | access was refused |

### What counts as a config file

- anything under `/etc` (except dynamic-loader internals)
- anything under `$XDG_CONFIG_HOME` (default `~/.config`)
- dotfiles in `$HOME` and in the current project
- common config extensions (`.conf`, `.ini`, `.toml`, `.yaml`, `.json`, ...) in your home or project

### What is hidden by default

Besides libraries, locales, caches and pseudo-filesystems:

- files in the current project that were only **checked**, not opened or missed — `git status`, for example, stats every tracked file (`Cargo.toml`, `package.json`, ...); only dotfiles (`.env`, `.gitignore`, ...) among them are shown
- directories that were only opened for listing (directory scans)

`missing`, `denied` and `opened` files are never hidden by these rules. `--all` shows everything.

## ⚠️ Limitations

- **Linux only.**
- It reports file **access**. An opened file does not mean its values were applied.
- Settings from environment variables, sockets or stdin do not appear.
- Tracing slows the command down.
- With an old `strace` that lacks `--kill-on-exit`, sending `SIGTERM` may leave the traced command running.

## 🧑‍💻 Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## 📄 License

[MIT](https://github.com/cy83rc0llect0r/confwhich/blob/main/LICENSE)
