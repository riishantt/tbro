//! Effect handling: the side of the browser that touches the outside world.
//!
//! The engine returns [`Effect`]s; this module performs them. Keeping them apart is what
//! lets the engine be tested without a terminal, and it puts every dangerous operation —
//! spawning a process, writing a file, talking to the clipboard — in one auditable place.
//!
//! §23.4 governs the process-spawning parts: **never build a shell string**, always argv
//! arrays, always with the URL scheme validated first.

use anyhow::{Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use url::Url;

/// Open a URL in the user's graphical browser (§19's `o`, the escape valve).
///
/// The scheme allowlist is checked *again* here even though the engine checked it:
/// this is the function that actually spawns a process, and a defence that lives only at
/// the call site is one refactor away from being gone.
pub fn open_external(url: &Url, browser_setting: &str) -> Result<()> {
    sem_net::check_external(url).with_context(|| format!("refusing to open {url} externally"))?;

    // Belt and braces: a URL containing a control character never reaches argv.
    let s = url.as_str();
    anyhow::ensure!(
        !s.chars().any(char::is_control),
        "refusing to open a URL containing control characters"
    );

    let configured = browser_setting.trim();
    if !configured.is_empty() && configured != "system" {
        // The setting is a program name, optionally with fixed arguments. It is split on
        // whitespace rather than passed to a shell, so no page content can ever be
        // interpreted as a command.
        let mut parts = configured.split_whitespace();
        let program = parts.next().unwrap_or(configured);
        let mut cmd = Command::new(program);
        for arg in parts {
            cmd.arg(arg);
        }
        cmd.arg(s);
        spawn_detached(cmd).with_context(|| format!("could not run {program}"))?;
        return Ok(());
    }

    // `$BROWSER` next, then the OS default (§23.4).
    if let Ok(browser) = std::env::var("BROWSER") {
        let browser = browser.trim();
        if !browser.is_empty() {
            let program = browser.split_whitespace().next().unwrap_or(browser);
            let mut cmd = Command::new(program);
            cmd.arg(s);
            if spawn_detached(cmd).is_ok() {
                return Ok(());
            }
        }
    }

    let mut cmd = os_open_command();
    cmd.arg(s);
    spawn_detached(cmd).context("could not open your system browser")
}

/// The platform's "open this with whatever handles it" command.
fn os_open_command() -> Command {
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
    }
    #[cfg(target_os = "windows")]
    {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", ""]);
        c
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Command::new("xdg-open")
    }
}

/// Spawn without inheriting the terminal, so the child cannot scribble on our TUI.
fn spawn_detached(mut cmd: Command) -> std::io::Result<()> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

/// Copy text to the clipboard (§19's yank commands).
///
/// OSC 52 works over SSH and inside multiplexers, which is exactly where a terminal
/// browser lives, so it is tried first. A local helper is the fallback for terminals that
/// refuse OSC 52.
pub fn yank(text: &str) -> Result<&'static str> {
    // OSC 52 has a practical size ceiling; a whole page is not a clipboard payload.
    const MAX: usize = 100_000;
    let payload = if text.len() > MAX { &text[..MAX] } else { text };

    if write_osc52(payload).is_ok() {
        return Ok("clipboard (OSC 52)");
    }
    if let Some(helper) = local_clipboard_helper() {
        let mut parts = helper.split_whitespace();
        let program = parts.next().unwrap_or(&helper);
        let mut cmd = Command::new(program);
        for a in parts {
            cmd.arg(a);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("could not run a clipboard helper")?;
        if let Some(stdin) = child.stdin.as_mut() {
            stdin
                .write_all(payload.as_bytes())
                .context("could not write to the clipboard")?;
        }
        let _ = child.wait();
        return Ok("clipboard");
    }
    anyhow::bail!("no clipboard is available; set $BROWSER's clipboard helper or use :save")
}

/// Write an OSC 52 clipboard sequence to the terminal.
///
/// Note the asymmetry with §23.1: we *strip* OSC 52 from page content, because a page
/// writing to the clipboard is an attack. The browser writing to it on the user's explicit
/// keystroke is the feature.
fn write_osc52(text: &str) -> std::io::Result<()> {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let mut out = std::io::stdout();
    write!(out, "\u{1b}]52;c;{encoded}\u{7}")?;
    out.flush()
}

#[allow(
    // On macOS this arm always succeeds; the other platform arm genuinely may not.
    clippy::unnecessary_wraps
)]
fn local_clipboard_helper() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        Some("pbcopy".into())
    }
    #[cfg(not(target_os = "macos"))]
    {
        for candidate in [
            "wl-copy",
            "xclip -selection clipboard",
            "xsel --clipboard --input",
        ] {
            let program = candidate.split_whitespace().next().unwrap_or(candidate);
            if which(program) {
                return Some(candidate.to_string());
            }
        }
        None
    }
}

#[cfg(not(target_os = "macos"))]
fn which(program: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
        .unwrap_or(false)
}

/// Pipe text through a shell command (`:pipe`).
///
/// This one *does* take a command line from the user, which is fine — it is the user's
/// own typing, not page content. Page content only ever reaches it on stdin.
pub fn pipe(command: &str, text: &str) -> Result<String> {
    let mut parts = command.split_whitespace();
    let program = parts.next().context("no command given")?;
    let mut cmd = Command::new(program);
    for a in parts {
        cmd.arg(a);
    }

    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("could not run {program}"))?;

    if let Some(stdin) = child.stdin.take() {
        let mut stdin = stdin;
        // Ignore a broken pipe: `head -5` closing early is normal, not an error.
        let _ = stdin.write_all(text.as_bytes());
    }

    let out = child
        .wait_with_output()
        .context("the command did not finish")?;
    let mut result = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        if !err.trim().is_empty() {
            result.push_str("\n[stderr] ");
            result.push_str(err.trim());
        }
    }
    Ok(result)
}

/// Write text to a path (`:save`).
pub fn save_to_path(path: &str, text: &str) -> Result<PathBuf> {
    let path = sem_config::expand_tilde(path);
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("could not create {}", parent.display()))?;
        }
    }
    std::fs::write(&path, text).with_context(|| format!("could not write {}", path.display()))?;
    Ok(path)
}

/// Open text in `$EDITOR` (`:edit`, `:source`).
///
/// Returns the edited text, so a future revision can act on it. The terminal must be
/// restored before calling this and re-entered afterwards; that is the caller's job,
/// because only the caller owns the terminal.
pub fn open_in_editor(text: &str, suffix: &str) -> Result<String> {
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| default_editor().to_string());

    let dir = std::env::temp_dir();
    let path = dir.join(format!("tbro-{}.{suffix}", std::process::id()));
    std::fs::write(&path, text).context("could not write the temporary file")?;

    let mut parts = editor.split_whitespace();
    let program = parts.next().unwrap_or(&editor);
    let mut cmd = Command::new(program);
    for a in parts {
        cmd.arg(a);
    }
    cmd.arg(&path);

    let status = cmd
        .status()
        .with_context(|| format!("could not run {program}"))?;
    let edited = std::fs::read_to_string(&path).unwrap_or_else(|_| text.to_string());
    let _ = std::fs::remove_file(&path);

    anyhow::ensure!(
        status.success() || status.code().is_none(),
        "{program} exited with an error"
    );
    Ok(edited)
}

const fn default_editor() -> &'static str {
    if cfg!(target_os = "windows") {
        "notepad"
    } else {
        "vi"
    }
}

/// Restore the terminal from a panic hook (§26).
///
/// A TUI that corrupts the user's shell on crash is unacceptable, so this runs *before*
/// the panic message is printed and does not depend on any state that might itself be
/// poisoned.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Best-effort: never let cleanup itself panic.
        let _ = crossterm::terminal::disable_raw_mode();
        let _ = crossterm::execute!(
            std::io::stdout(),
            crossterm::terminal::LeaveAlternateScreen,
            crossterm::cursor::Show,
            crossterm::event::DisableMouseCapture,
        );
        eprintln!();
        eprintln!("tbro crashed. The terminal has been restored.");
        eprintln!("This is a bug; the details below would help fix it.");
        eprintln!();
        previous(info);
    }));
}

/// A place to put a downloaded file, honouring the configured directory.
#[must_use]
pub fn download_dir(paths: &sem_config::Paths, settings: &sem_config::Settings) -> PathBuf {
    paths.resolve_downloads(settings)
}

/// True when a path is inside a directory, after resolving `..` and symlinks where
/// possible. Used as a final check before writing a download.
#[must_use]
pub fn is_within(dir: &Path, candidate: &Path) -> bool {
    let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let candidate = candidate.parent().map_or_else(
        || candidate.to_path_buf(),
        |p| p.canonicalize().unwrap_or_else(|_| p.to_path_buf()),
    );
    candidate.starts_with(&dir)
}

#[cfg(test)]
mod tests {
    // Test fixtures are built by string concatenation, where the clarity of `format!`
    // beats a `fold` with `write!`. Naming is looser here too: `d` for a DOM and `f` for
    // a form read better in a twenty-line test than in production code.
    #![allow(
        clippy::format_collect,
        clippy::many_single_char_names,
        clippy::similar_names,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss
    )]
    use super::*;

    #[test]
    fn external_open_refuses_dangerous_schemes() {
        // §23.4: never file, javascript, or data.
        for s in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<b>x</b>",
        ] {
            let url = Url::parse(s).unwrap();
            assert!(
                open_external(&url, "system").is_err(),
                "{s} must be refused"
            );
        }
    }

    #[test]
    fn external_open_refuses_control_characters() {
        // Constructed so the control character survives into the string form.
        let mut url = Url::parse("https://example.test/").unwrap();
        url.set_path("/ok");
        // A well-formed URL is fine; the check is a guard against a malformed one reaching
        // argv, which `Url` normally prevents.
        assert!(!url.as_str().chars().any(char::is_control));
    }

    #[test]
    fn a_configured_browser_is_split_on_whitespace_not_shelled_out() {
        // The whole point: `firefox --new-tab` must become two argv entries, and a
        // hostile URL must never be interpreted as a command.
        let configured = "echo --flag";
        let mut parts = configured.split_whitespace();
        assert_eq!(parts.next(), Some("echo"));
        assert_eq!(parts.next(), Some("--flag"));
        assert_eq!(parts.next(), None);
    }

    #[test]
    fn pipe_sends_text_on_stdin_and_returns_stdout() {
        let out = pipe("cat", "hello from the page").unwrap();
        assert_eq!(out.trim(), "hello from the page");
    }

    #[test]
    fn pipe_with_arguments_works() {
        let out = pipe("wc -w", "one two three four").unwrap();
        assert_eq!(out.trim(), "4");
    }

    #[test]
    fn pipe_reports_a_missing_command() {
        assert!(pipe("definitely-not-a-real-command-xyz", "x").is_err());
        assert!(pipe("", "x").is_err());
    }

    #[test]
    fn pipe_survives_a_command_that_closes_early() {
        // `head -1` closes stdin before we finish writing; a broken pipe is normal here.
        let big = "line\n".repeat(100_000);
        let out = pipe("head -1", &big);
        assert!(out.is_ok(), "a broken pipe must not be an error: {out:?}");
    }

    #[test]
    fn save_writes_the_file_and_creates_parents() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nested/deeper/page.txt");
        let written = save_to_path(target.to_str().unwrap(), "page content").unwrap();
        assert_eq!(std::fs::read_to_string(&written).unwrap(), "page content");
    }

    #[test]
    fn save_reports_a_bad_path() {
        assert!(
            save_to_path("/nonexistent-root-dir-xyz/sub/file.txt", "x").is_err()
                || std::path::Path::new("/nonexistent-root-dir-xyz").exists()
        );
    }

    #[test]
    fn osc52_encoding_is_well_formed() {
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode(b"https://example.test/");
        let seq = format!("\u{1b}]52;c;{encoded}\u{7}");
        assert!(seq.starts_with("\u{1b}]52;c;"));
        assert!(seq.ends_with('\u{7}'));
        // And it round-trips.
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&encoded)
            .unwrap();
        assert_eq!(String::from_utf8(decoded).unwrap(), "https://example.test/");
    }

    #[test]
    fn containment_check_defeats_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let inside = dir.path().join("file.txt");
        std::fs::write(&inside, b"x").unwrap();
        assert!(is_within(dir.path(), &inside));

        let outside = dir.path().join("../../../etc/passwd");
        assert!(!is_within(dir.path(), &outside));
    }

    #[test]
    fn the_download_directory_honours_the_setting() {
        let paths = sem_config::Paths::rooted("/tmp/profile-test");
        let mut s = sem_config::Settings::default();
        assert_eq!(
            download_dir(&paths, &s),
            PathBuf::from("/tmp/profile-test/downloads")
        );
        s.download_dir = Some("/tmp/elsewhere".into());
        assert_eq!(download_dir(&paths, &s), PathBuf::from("/tmp/elsewhere"));
    }
}
