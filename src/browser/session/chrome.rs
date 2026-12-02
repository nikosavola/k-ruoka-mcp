//! Finding the installed Chrome and the User-Agent it has to present.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;

/// chromiumoxide's `DEFAULT_ARGS` carry `--enable-automation` (a bot signal) and
/// `--lang=en_US`, and its `ArgsBuilder` *merges* repeated keys instead of
/// overriding them, so `lang=fi-FI` on top would produce `--lang=en_US,fi-FI`.
/// We therefore opt out of the defaults and curate the list.
///
/// No leading `--`: chromiumoxide's `Arg` takes the whole string as the flag key
/// and prepends the dashes itself. `"--foo"` here becomes `----foo`, which Chrome
/// ignores in silence.
pub(super) const CHROME_ARGS: &[&str] = &[
    "disable-background-networking",
    "disable-background-timer-throttling",
    "disable-backgrounding-occluded-windows",
    "disable-breakpad",
    "disable-client-side-phishing-detection",
    "disable-default-apps",
    "disable-dev-shm-usage",
    "disable-hang-monitor",
    "disable-ipc-flooding-protection",
    "disable-popup-blocking",
    "disable-prompt-on-repost",
    "disable-renderer-backgrounding",
    "disable-sync",
    "metrics-recording-only",
    "no-first-run",
    "password-store=basic",
    "use-mock-keychain",
    "disable-blink-features=AutomationControlled",
    "lang=fi-FI",
];

/// Where Chrome usually lives, per platform. `K_RUOKA_CHROME` overrides.
///
/// First existing entry wins; if none exist the first is returned anyway, so the failure
/// names a concrete path.
pub(super) const CHROME_CANDIDATES: &[&str] = if cfg!(target_os = "macos") {
    &[
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
    ]
} else if cfg!(target_os = "windows") {
    &[
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    ]
} else {
    &[
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/snap/bin/chromium",
    ]
};

pub(super) fn chrome_path() -> String {
    if let Ok(explicit) = std::env::var("K_RUOKA_CHROME") {
        return explicit;
    }
    CHROME_CANDIDATES
        .iter()
        .find(|candidate| Path::new(candidate).is_file())
        .unwrap_or(&CHROME_CANDIDATES[0])
        .to_string()
}

/// The installed Chrome's own UA with the `HeadlessChrome` token normalised away.
///
/// This is the *only* thing standing between us and a Cloudflare
/// block -- no stealth patching needed. It is derived at runtime rather than
/// hardcoded so it cannot drift from the actual browser at the next Chrome
/// update, and so headful `login` and headless `serve` present byte-identical
/// strings. That last part is load-bearing: `cf_clearance` is UA-bound, and the
/// handoff between the two modes only works because the strings match.
pub(super) fn user_agent() -> Result<String> {
    // Escape hatch for when the derived string stops working (Chrome changes its
    // format, or Cloudflare starts wanting client hints to match). Also the only
    // way to deliberately provoke a block, which is how the Cloudflare recovery
    // path gets exercised at all.
    if let Ok(ua) = std::env::var("K_RUOKA_USER_AGENT") {
        return Ok(ua);
    }
    let version = chrome_version()?;
    Ok(format!(
        "Mozilla/5.0 ({UA_PLATFORM}) AppleWebKit/537.36 (KHTML, like Gecko) \
         Chrome/{version} Safari/537.36"
    ))
}

/// The platform token real Chrome puts in its UA here.
///
/// Must match the actual OS: Chrome also sends `sec-ch-ua-platform`, which we do not
/// control, and UA consistency is the one thing Cloudflare cares about here.
/// `10_15_7` is Chrome's own frozen value on macOS, Apple Silicon included.
pub(super) const UA_PLATFORM: &str = if cfg!(target_os = "macos") {
    "Macintosh; Intel Mac OS X 10_15_7"
} else if cfg!(target_os = "windows") {
    "Windows NT 10.0; Win64; x64"
} else {
    "X11; Linux x86_64"
};

/// The installed Chrome's version number, e.g. `150.0.7871.181`.
pub(super) fn chrome_version() -> Result<String> {
    let path = chrome_path();

    // Not asked on Windows at all. `chrome.exe --version` there does not print a version
    // and does not exit, so waiting on it hung startup rather than falling through to the
    // directory read below.
    #[cfg(not(windows))]
    if let Some(version) = version_from_probe(&path) {
        return Ok(version);
    }

    // Chrome keeps a version-named directory next to the executable. On Windows this is
    // the only way; elsewhere it is the fallback.
    if let Some(version) = version_from_install_dir(Path::new(&path)) {
        return Ok(version);
    }

    anyhow::bail!(
        "could not determine the Chrome version from `{path} --version` or from the \
         install directory. Set K_RUOKA_USER_AGENT to a full User-Agent string to bypass \
         this, or K_RUOKA_CHROME if that path is wrong."
    )
}

/// How long `chrome --version` gets before it is treated as unable to answer.
///
/// Bounded because an unbounded wait here is what hung Windows startup, and the same
/// shape is reachable elsewhere: a wrapper script that stalls, or a `K_RUOKA_CHROME`
/// pointing at something that reads stdin. This now runs inside `launch`, which holds the
/// session lock, so hanging here would also block the graceful shutdown behind it.
#[cfg(not(windows))]
pub(super) const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Ask the binary for its version, giving up rather than waiting forever.
#[cfg(not(windows))]
pub(super) fn version_from_probe(path: &str) -> Option<String> {
    // stdin is the JSON-RPC channel in `serve`; a child that reads it would consume
    // protocol traffic, so it gets nothing.
    let mut child = std::process::Command::new(path)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;

    let deadline = Instant::now() + VERSION_PROBE_TIMEOUT;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_)) => {
                use std::io::Read;
                let mut stdout = String::new();
                child.stdout.take()?.read_to_string(&mut stdout).ok()?;
                return first_version_token(&stdout);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => return None,
        }
    }
    // Still running, so it is never going to answer. Leaving it would keep a stray
    // process around for the life of the server.
    let _ = child.kill();
    let _ = child.wait();
    None
}

pub(super) fn first_version_token(text: &str) -> Option<String> {
    text.split_whitespace()
        .find(|token| {
            token.chars().next().is_some_and(|c| c.is_ascii_digit()) && token.contains('.')
        })
        .map(str::to_string)
}

/// A `150.0.7871.181`-shaped sibling directory of the executable.
pub(super) fn version_from_install_dir(exe: &Path) -> Option<String> {
    let dir = exe.parent()?;
    let mut best: Option<(Vec<u64>, String)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        // One unreadable entry must not abandon a version already found.
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(parts) = version_parts(&name) else {
            continue;
        };
        // Compared as numbers, not as text: Chrome keeps the previous build until it
        // restarts, and 138.0.7204.97 sorts *above* 138.0.7204.183 as a string, which
        // would pick the older one and advertise a version that is not running.
        if best.as_ref().is_none_or(|(seen, _)| seen < &parts) {
            best = Some((parts, name));
        }
    }
    best.map(|(_, name)| name)
}

/// Chrome's four-number scheme, e.g. `150.0.7871.181`. `None` for anything else, which
/// is how the executable's other siblings are skipped.
pub(super) fn version_parts(name: &str) -> Option<Vec<u64>> {
    let parts: Vec<&str> = name.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    parts.iter().map(|p| p.parse::<u64>().ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows has nothing else to fall back on: `chrome.exe --version` is not asked
    /// there, so this read is the whole version lookup on that platform.
    #[test]
    fn the_chrome_version_is_read_from_a_sibling_install_directory() {
        let root = std::env::temp_dir().join("k-ruoka-version-dir-test");
        let _ = std::fs::remove_dir_all(&root);
        let app = root.join("Application");
        // 97 against 183 is the pair a string comparison gets wrong, and two builds
        // coexisting is the normal state until Chrome restarts after an update.
        for name in [
            "138.0.7204.183",
            "138.0.7204.97",
            "Dictionaries",
            "SetupMetrics",
        ] {
            std::fs::create_dir_all(app.join(name)).unwrap();
        }
        let exe = app.join("chrome.exe");
        std::fs::write(&exe, b"").unwrap();

        assert_eq!(
            version_from_install_dir(&exe).as_deref(),
            Some("138.0.7204.183"),
            "the newest four-part directory, ignoring Chrome's other siblings"
        );

        std::fs::remove_dir_all(app.join("138.0.7204.183")).unwrap();
        std::fs::remove_dir_all(app.join("138.0.7204.97")).unwrap();
        assert_eq!(
            version_from_install_dir(&exe),
            None,
            "no version directory is a failure to report, not a version to invent"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_version_token_is_the_first_dotted_number() {
        assert_eq!(
            first_version_token("Google Chrome. 150.0.7871.181 ").as_deref(),
            Some("150.0.7871.181")
        );
        assert_eq!(first_version_token("Chromium 150 beta"), None);
    }
}
