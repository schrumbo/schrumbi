//! The OpenConnect and OpenVPN programs on this computer: where they are, whether they are recent enough and how to get them.
#![cfg_attr(not(unix), allow(dead_code))]
use std::io;
use std::path::{Path, PathBuf};

/// Page that tells how to install OpenConnect on a Mac.
pub const OPENCONNECT_GUIDE_MAC: &str = "https://formulae.brew.sh/formula/openconnect";
/// Page that tells how to install OpenConnect on Linux.
pub const OPENCONNECT_GUIDE_LINUX: &str = "https://www.infradead.org/openconnect/packages.html";

/// Page that tells how to install OpenVPN on a Mac.
pub const OPENVPN_GUIDE_MAC: &str = "https://formulae.brew.sh/formula/openvpn";
/// Page that tells how to install OpenVPN on Linux.
pub const OPENVPN_GUIDE_LINUX: &str = "https://openvpn.net/community-downloads/";

/// What was found of OpenConnect or OpenVPN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    Ready { path: PathBuf, version: (u32, u32), protocols: Vec<String> },
    TooOld { path: PathBuf, version: (u32, u32) },
    /// Not installed; `brew` is Homebrew when it is there to install it.
    Missing { brew: Option<PathBuf> },
}

#[cfg(unix)]
const MINIMUM_OPENCONNECT: (u32, u32) = (9, 0);
#[cfg(unix)]
const MINIMUM_OPENVPN: (u32, u32) = (2, 7);

#[cfg(unix)]
mod run {
    use std::io::{self, Read};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::{Arc, LazyLock, Mutex};
    use std::time::{Duration, Instant};

    use regex::Regex;

    use super::{Found, MINIMUM_OPENCONNECT, MINIMUM_OPENVPN};

    const BEFORE_NIX: [&str; 6] = ["/opt/homebrew/bin", "/opt/homebrew/sbin", "/usr/local/bin", "/usr/local/sbin", "/opt/local/bin", "/opt/local/sbin"];
    const BEFORE_NIX_SBIN: [&str; 6] = ["/opt/homebrew/sbin", "/opt/homebrew/bin", "/usr/local/sbin", "/usr/local/bin", "/opt/local/sbin", "/opt/local/bin"];
    const AFTER_NIX: [&str; 3] = ["/run/current-system/sw/bin", "/usr/sbin", "/usr/bin"];

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Program {
        OpenConnect,
        OpenVpn,
    }

    impl Program {
        fn name(self) -> &'static str {
            match self {
                Program::OpenConnect => "openconnect",
                Program::OpenVpn => "openvpn",
            }
        }

        fn minimum(self) -> (u32, u32) {
            match self {
                Program::OpenConnect => MINIMUM_OPENCONNECT,
                Program::OpenVpn => MINIMUM_OPENVPN,
            }
        }

        fn folders(self) -> [&'static str; 6] {
            match self {
                Program::OpenConnect => BEFORE_NIX,
                Program::OpenVpn => BEFORE_NIX_SBIN,
            }
        }
    }

    fn candidates(program: Program) -> Vec<PathBuf> {
        let name = program.name();
        let mut out = Vec::new();
        if let Some(dir) = crate::core::drive::dir() {
            out.push(dir.join("bin").join(name));
        }
        out.extend(program.folders().iter().map(|f| Path::new(f).join(name)));
        out.extend(dirs::home_dir().map(|h| h.join(".nix-profile").join("bin").join(name)));
        out.extend(AFTER_NIX.iter().map(|f| Path::new(f).join(name)));
        if let Some(path) = std::env::var_os("PATH") {
            out.extend(std::env::split_paths(&path).filter(|p| p.is_absolute()).map(|p| p.join(name)));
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

    fn read_version(program: Program, text: &str) -> Option<(u32, u32)> {
        static OPENCONNECT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"OpenConnect version v?(\d+)\.(\d+)").expect("version pattern"));
        static OPENVPN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^OpenVPN (\d+)\.(\d+)").expect("version pattern"));
        let c = match program {
            Program::OpenConnect => OPENCONNECT.captures(text)?,
            Program::OpenVpn => OPENVPN.captures(text)?,
        };
        Some((c.get(1)?.as_str().parse().ok()?, c.get(2)?.as_str().parse().ok()?))
    }

    fn read_protocols(text: &str) -> Vec<String> {
        text.lines()
            .find_map(|l| l.trim().strip_prefix("Supported protocols:"))
            .map(|rest| rest.split(',').map(|t| t.trim().trim_end_matches("(default)").trim().to_string()).filter(|t| !t.is_empty()).collect())
            .unwrap_or_default()
    }

    /// Asks the program at `path` for its version and protocols.
    pub fn probe(program: Program, path: &Path) -> Found {
        let missing = || Found::Missing { brew: brew() };
        let mut command = Command::new(path);
        command.arg("--version").env("LC_ALL", "C").env("LANGUAGE", "C");
        let Ok((Some(_), text)) = capture(&mut command, Some(Duration::from_secs(5))) else { return missing() };
        let Some(version) = read_version(program, &text) else { return missing() };
        if version < program.minimum() {
            return Found::TooOld { path: path.to_path_buf(), version };
        }
        let protocols = match program {
            Program::OpenConnect => read_protocols(&text),
            Program::OpenVpn => Vec::new(),
        };
        Found::Ready { path: path.to_path_buf(), version, protocols }
    }

    pub fn find(program: Program) -> Found {
        match candidates(program).into_iter().find(|p| executable(p)) {
            Some(path) => probe(program, &path),
            None => Found::Missing { brew: brew() },
        }
    }

    pub fn install(brew: &Path, program: Program, verb: &str) -> io::Result<()> {
        if crate::core::drive::fenced("install", program.name()) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "installing is fenced"));
        }
        let mut command = Command::new(brew);
        command.args([verb, program.name()]).env("HOMEBREW_NO_AUTO_UPDATE", "1");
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
    return run::find(run::Program::OpenConnect);
    #[cfg(not(unix))]
    Found::Missing { brew: None }
}

/// Looks for OpenVPN in the usual places and asks it for its version; only 2.7 and newer can hand packets to Schrumbi.
pub fn openvpn() -> Found {
    #[cfg(unix)]
    return run::find(run::Program::OpenVpn);
    #[cfg(not(unix))]
    Found::Missing { brew: None }
}

/// Asks the OpenConnect at `path` for its version and protocols.
#[cfg(unix)]
pub(crate) fn probe(path: &Path) -> Found {
    run::probe(run::Program::OpenConnect, path)
}

/// Asks the OpenVPN at `path` for its version.
#[cfg(unix)]
pub(crate) fn probe_openvpn(path: &Path) -> Found {
    run::probe(run::Program::OpenVpn, path)
}

/// Homebrew, when it is there to install or update the programs.
pub fn homebrew() -> Option<PathBuf> {
    #[cfg(unix)]
    return run::brew();
    #[cfg(not(unix))]
    None
}

/// Installs OpenConnect with Homebrew and waits for it; the error is the last line `brew` printed.
pub fn install_openconnect(brew: &Path) -> io::Result<()> {
    brew_run(brew, true, "install")
}

/// Installs OpenVPN with Homebrew and waits for it; the error is the last line `brew` printed.
pub fn install_openvpn(brew: &Path) -> io::Result<()> {
    brew_run(brew, false, "install")
}

/// Updates OpenConnect with Homebrew and waits for it; the error is the last line `brew` printed.
pub fn upgrade_openconnect(brew: &Path) -> io::Result<()> {
    brew_run(brew, true, "upgrade")
}

/// Updates OpenVPN with Homebrew and waits for it; the error is the last line `brew` printed.
pub fn upgrade_openvpn(brew: &Path) -> io::Result<()> {
    brew_run(brew, false, "upgrade")
}

fn brew_run(brew: &Path, connect: bool, verb: &str) -> io::Result<()> {
    #[cfg(unix)]
    return run::install(brew, if connect { run::Program::OpenConnect } else { run::Program::OpenVpn }, verb);
    #[cfg(not(unix))]
    {
        let _ = (brew, connect, verb);
        Err(io::Error::new(io::ErrorKind::Unsupported, "no Homebrew here"))
    }
}
