//! The OpenConnect program on this computer: where it is, whether it is recent enough and how to get it.
#![cfg_attr(not(unix), allow(dead_code))]
use std::io;
use std::path::{Path, PathBuf};

/// Page that tells how to install OpenConnect on a Mac.
#[cfg_attr(not(test), allow(dead_code))]
pub const OPENCONNECT_GUIDE_MAC: &str = "https://formulae.brew.sh/formula/openconnect";
/// Page that tells how to install OpenConnect on Linux.
#[cfg_attr(not(test), allow(dead_code))]
pub const OPENCONNECT_GUIDE_LINUX: &str = "https://www.infradead.org/openconnect/packages.html";

/// What was found of OpenConnect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    Ready { path: PathBuf, version: (u32, u32), protocols: Vec<String> },
    TooOld { path: PathBuf, version: (u32, u32) },
    /// Not installed; `brew` is Homebrew when it is there to install it.
    Missing { brew: Option<PathBuf> },
}

const MINIMUM: (u32, u32) = (9, 0);

#[cfg(unix)]
mod run {
    use std::io::{self, Read};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::{Arc, LazyLock, Mutex};
    use std::time::{Duration, Instant};

    use regex::Regex;

    use super::{Found, MINIMUM};

    const BEFORE_NIX: [&str; 6] = ["/opt/homebrew/bin", "/opt/homebrew/sbin", "/usr/local/bin", "/usr/local/sbin", "/opt/local/bin", "/opt/local/sbin"];
    const AFTER_NIX: [&str; 3] = ["/run/current-system/sw/bin", "/usr/sbin", "/usr/bin"];

    fn candidates() -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Some(dir) = crate::core::drive::dir() {
            out.push(dir.join("bin").join("openconnect"));
        }
        out.extend(BEFORE_NIX.iter().map(|f| Path::new(f).join("openconnect")));
        out.extend(dirs::home_dir().map(|h| h.join(".nix-profile").join("bin").join("openconnect")));
        out.extend(AFTER_NIX.iter().map(|f| Path::new(f).join("openconnect")));
        if let Some(path) = std::env::var_os("PATH") {
            out.extend(std::env::split_paths(&path).filter(|p| p.is_absolute()).map(|p| p.join("openconnect")));
        }
        out
    }

    fn executable(path: &Path) -> bool {
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }

    pub fn brew() -> Option<PathBuf> {
        ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"].iter().map(PathBuf::from).find(|p| executable(p))
    }

    /// Runs `command` with output of both streams collected; kills it after `limit`. `None` for the status means it was killed.
    pub fn capture(command: &mut Command, limit: Option<Duration>) -> io::Result<(Option<std::process::ExitStatus>, String)> {
        let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let collected = Arc::new(Mutex::new(Vec::<u8>::new()));
        let readers: Vec<_> = [child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>), child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>)]
            .into_iter()
            .flatten()
            .map(|mut stream| {
                let collected = collected.clone();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = stream.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        collected.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend_from_slice(buf.get(..n).unwrap_or_default());
                    }
                })
            })
            .collect();
        let until = limit.map(|l| Instant::now() + l);
        let status = loop {
            match child.try_wait()? {
                Some(status) => break Some(status),
                None if until.is_some_and(|u| Instant::now() >= u) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        for reader in readers {
            let _ = reader.join();
        }
        let text = String::from_utf8_lossy(&collected.lock().unwrap_or_else(std::sync::PoisonError::into_inner)).into_owned();
        Ok((status, text))
    }

    fn read_version(text: &str) -> Option<(u32, u32)> {
        static VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"OpenConnect version v?(\d+)\.(\d+)").expect("version pattern"));
        let c = VERSION.captures(text)?;
        Some((c.get(1)?.as_str().parse().ok()?, c.get(2)?.as_str().parse().ok()?))
    }

    fn read_protocols(text: &str) -> Vec<String> {
        text.lines()
            .find_map(|l| l.trim().strip_prefix("Supported protocols:"))
            .map(|rest| rest.split(',').map(|t| t.trim().trim_end_matches("(default)").trim().to_string()).filter(|t| !t.is_empty()).collect())
            .unwrap_or_default()
    }

    /// Asks the program at `path` for its version and protocols.
    pub fn probe(path: &Path) -> Found {
        let missing = || Found::Missing { brew: brew() };
        let mut command = Command::new(path);
        command.arg("--version").env("LC_ALL", "C").env("LANGUAGE", "C");
        let Ok((Some(_), text)) = capture(&mut command, Some(Duration::from_secs(5))) else { return missing() };
        let Some(version) = read_version(&text) else { return missing() };
        if version < MINIMUM {
            return Found::TooOld { path: path.to_path_buf(), version };
        }
        Found::Ready { path: path.to_path_buf(), version, protocols: read_protocols(&text) }
    }

    pub fn openconnect() -> Found {
        match candidates().into_iter().find(|p| executable(p)) {
            Some(path) => probe(&path),
            None => Found::Missing { brew: brew() },
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn install(brew: &Path) -> io::Result<()> {
        if crate::core::drive::fenced("install", "openconnect") {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "installing is fenced"));
        }
        let mut command = Command::new(brew);
        command.args(["install", "openconnect"]).env("HOMEBREW_NO_AUTO_UPDATE", "1");
        let (status, text) = capture(&mut command, None)?;
        if status.is_some_and(|s| s.success()) {
            return Ok(());
        }
        Err(io::Error::other(text.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("brew failed").to_string()))
    }
}

/// Looks for OpenConnect in the usual places and asks it for its version.
pub fn openconnect() -> Found {
    #[cfg(unix)]
    return run::openconnect();
    #[cfg(not(unix))]
    Found::Missing { brew: None }
}

/// Asks the program at `path` for its version and protocols.
#[cfg(unix)]
pub(crate) fn probe(path: &Path) -> Found {
    run::probe(path)
}

#[cfg_attr(not(test), allow(dead_code))]
/// Installs OpenConnect with Homebrew and waits for it; the error is the last line `brew` printed.
pub fn install_openconnect(brew: &Path) -> io::Result<()> {
    #[cfg(unix)]
    return run::install(brew);
    #[cfg(not(unix))]
    {
        let _ = brew;
        Err(io::Error::new(io::ErrorKind::Unsupported, "no Homebrew here"))
    }
}
