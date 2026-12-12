//! Linux command sandbox built on bubblewrap (`bwrap`).
//!
//! Inside the sandbox the whole filesystem is read-only except the workspace and a private `/tmp`,
//! there is no network, secrets directories such as `~/.ssh` are hidden, and the process dies with RSCH.
//! `RSCH_SANDBOX`: `auto` (default, use it when it works), `off`, or `require` (refuse to run without it).
//! `RSCH_SANDBOX_NET=1` keeps the network (needed for `npm install`, `cargo fetch`).

use std::path::Path;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    Auto,
    Off,
    Require,
}

pub fn setting() -> Setting {
    match std::env::var("RSCH_SANDBOX").unwrap_or_default().as_str() {
        "off" | "0" | "false" => Setting::Off,
        "require" => Setting::Require,
        _ => Setting::Auto,
    }
}

/// True if `bwrap` exists and can create the namespaces we need. Checked once per process.
pub fn available() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        cfg!(target_os = "linux")
            && std::process::Command::new("bwrap")
                .args([
                    "--ro-bind",
                    "/",
                    "/",
                    "--unshare-net",
                    "--unshare-pid",
                    "--die-with-parent",
                    "--",
                    "true",
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
    })
}

/// Directories under `$HOME` that hold credentials; they are masked inside the sandbox.
const SECRET_DIRS: [&str; 6] = [".ssh", ".aws", ".gnupg", ".config/gh", ".kube", ".docker"];

/// The `bwrap` arguments (without the program name), ending in `--` so the command can be appended.
pub fn bwrap_args(root: &Path, home: Option<&Path>, network: bool) -> Vec<String> {
    let r = root.to_string_lossy().to_string();
    let mut a: Vec<String> = [
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--tmpfs",
        "/tmp",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if let Some(h) = home {
        for d in SECRET_DIRS {
            let p = h.join(d);
            if p.is_dir() && !p.starts_with(root) {
                a.extend(["--tmpfs".into(), p.to_string_lossy().to_string()]);
            }
        }
    }
    // The workspace is mounted after /tmp so it stays writable even if it lives under /tmp.
    a.extend(["--bind".into(), r.clone(), r.clone()]);
    a.extend([
        "--unshare-pid".into(),
        "--die-with-parent".into(),
        "--new-session".into(),
    ]);
    if !network {
        a.push("--unshare-net".into());
    }
    a.extend(["--chdir".into(), r, "--".into()]);
    a
}

pub fn network_allowed() -> bool {
    matches!(
        std::env::var("RSCH_SANDBOX_NET").as_deref(),
        Ok("1") | Ok("true")
    )
}

/// Short human description for previews and results.
pub fn describe() -> &'static str {
    match (setting(), available()) {
        (Setting::Off, _) => "not sandboxed (RSCH_SANDBOX=off)",
        (_, true) if network_allowed() => {
            "sandboxed: read-only system, writable workspace, network allowed"
        }
        (_, true) => "sandboxed: read-only system, writable workspace, no network",
        (_, false) => "NOT sandboxed (bwrap unavailable)",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_make_workspace_writable_and_cut_network() {
        let a = bwrap_args(Path::new("/work/proj"), None, false);
        let joined = a.join(" ");
        assert!(joined.starts_with("--ro-bind / /"));
        assert!(joined.contains("--bind /work/proj /work/proj"));
        assert!(joined.contains("--unshare-net") && joined.contains("--die-with-parent"));
        assert_eq!(a.last().unwrap(), "--");
        // The workspace bind must come after the private /tmp so it wins when the workspace is under /tmp.
        let tmp = a.iter().position(|x| x == "--tmpfs").unwrap();
        let bind = a.iter().position(|x| x == "--bind").unwrap();
        assert!(bind > tmp);
        assert!(!bwrap_args(Path::new("/w"), None, true).contains(&"--unshare-net".to_string()));
    }

    #[test]
    fn masks_existing_secret_dirs_only() {
        let h = tempfile::tempdir().unwrap();
        std::fs::create_dir(h.path().join(".ssh")).unwrap();
        let a = bwrap_args(Path::new("/w"), Some(h.path()), false);
        let masked: Vec<_> = a
            .windows(2)
            .filter(|w| w[0] == "--tmpfs")
            .map(|w| w[1].clone())
            .collect();
        assert!(masked.contains(&h.path().join(".ssh").to_string_lossy().to_string()));
        assert!(!masked.iter().any(|m| m.ends_with(".aws")));
    }
}
