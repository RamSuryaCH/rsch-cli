//! Session persistence: one JSON file per session, outside the repository.
//!
//! Location: `$RSCH_HOME/sessions/<workspace>/`, else `$XDG_DATA_HOME/rsch/...`, else `~/.local/share/rsch/...`.
//! Files are written atomically with mode 0600 inside a 0700 directory, because transcripts can contain
//! secrets that a tool printed. Session ids are validated before they touch the filesystem.

use crate::types::{Message, Role};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredSession {
    pub id: String,
    pub created: u64,
    pub updated: u64,
    /// Everything except the system message, which is rebuilt on resume so it picks up current instructions.
    pub messages: Vec<Message>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    pub id: String,
    pub created: u64,
    pub updated: u64,
    pub title: String,
    pub messages: usize,
}

#[derive(Clone)]
pub struct SessionStore {
    dir: PathBuf,
}

/// FNV-1a, so the directory name does not change between compiler versions.
fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100000001b3)
    })
}

/// Where RSCH keeps its data: `$RSCH_HOME`, else `$XDG_DATA_HOME/rsch`, else `~/.local/share/rsch`.
pub fn base_dir() -> Option<PathBuf> {
    if let Some(h) = std::env::var_os("RSCH_HOME").filter(|v| !v.is_empty()) {
        Some(PathBuf::from(h))
    } else if let Some(x) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        Some(PathBuf::from(x).join("rsch"))
    } else {
        Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share/rsch"))
    }
}

/// A stable folder name for a workspace path.
pub fn workspace_key(root: &Path) -> String {
    format!("{:016x}", fnv(&root.to_string_lossy()))
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl SessionStore {
    pub fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn for_workspace(root: &Path) -> Option<Self> {
        Some(Self::at(
            base_dir()?.join("sessions").join(workspace_key(root)),
        ))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Ids are UUIDs we generated. Anything else could be a path-traversal attempt.
    pub fn valid_id(id: &str) -> bool {
        id.len() == 36
            && id.bytes().enumerate().all(|(i, b)| match i {
                8 | 13 | 18 | 23 => b == b'-',
                _ => b.is_ascii_hexdigit(),
            })
    }

    fn path(&self, id: &str) -> Result<PathBuf> {
        if !Self::valid_id(id) {
            return Err(anyhow!("invalid session id"));
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    pub fn save(&self, s: &StoredSession) -> Result<()> {
        let path = self.path(&s.id)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.dir)?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join(format!(".{}.tmp", s.id));
        let data = serde_json::to_vec(s)?;
        {
            use std::io::Write;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp).context("cannot write session file")?;
            f.write_all(&data)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn load(&self, id: &str) -> Result<Option<StoredSession>> {
        let path = self.path(id)?;
        match std::fs::read(&path) {
            Ok(b) => Ok(Some(serde_json::from_slice(&b).with_context(|| {
                format!("corrupt session file {}", path.display())
            })?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn delete(&self, id: &str) -> Result<bool> {
        match std::fs::remove_file(self.path(id)?) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Newest first. Unreadable files are skipped.
    pub fn list(&self, limit: usize) -> Vec<SessionInfo> {
        let Ok(rd) = std::fs::read_dir(&self.dir) else {
            return vec![];
        };
        let mut v: Vec<SessionInfo> = rd
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                let id = name.strip_suffix(".json")?;
                let s = self.load(id).ok()??;
                let title = s
                    .messages
                    .iter()
                    .find(|m| m.role == Role::User)
                    .map(|m| {
                        m.content
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(70)
                            .collect()
                    })
                    .unwrap_or_default();
                Some(SessionInfo {
                    id: s.id,
                    created: s.created,
                    updated: s.updated,
                    title,
                    messages: s.messages.len(),
                })
            })
            .collect();
        v.sort_by(|a, b| b.updated.cmp(&a.updated).then(b.created.cmp(&a.created)));
        v.truncate(limit);
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sess(id: &str, updated: u64, text: &str) -> StoredSession {
        StoredSession {
            id: id.into(),
            created: 1,
            updated,
            messages: vec![Message::user(text), Message::assistant("hi", vec![])],
        }
    }
    const A: &str = "11111111-1111-4111-8111-111111111111";
    const B: &str = "22222222-2222-4222-8222-222222222222";

    #[test]
    fn round_trip_list_and_delete() {
        let d = tempfile::tempdir().unwrap();
        let st = SessionStore::at(d.path().join("s"));
        st.save(&sess(A, 10, "first question\nmore")).unwrap();
        st.save(&sess(B, 20, "second")).unwrap();
        let l = st.list(10);
        assert_eq!(l[0].id, B, "newest first");
        assert_eq!(l[1].title, "first question");
        assert_eq!(st.load(A).unwrap().unwrap().messages.len(), 2);
        assert!(st
            .load("33333333-3333-4333-8333-333333333333")
            .unwrap()
            .is_none());
        assert!(st.delete(A).unwrap() && !st.delete(A).unwrap());
    }

    #[test]
    fn rejects_traversal_ids() {
        let d = tempfile::tempdir().unwrap();
        let st = SessionStore::at(d.path().to_path_buf());
        for bad in [
            "../../etc/passwd",
            "a",
            "",
            &"a".repeat(36),
            "11111111-1111-4111-8111-11111111111/",
        ] {
            assert!(st.load(bad).is_err(), "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let st = SessionStore::at(d.path().join("s"));
        st.save(&sess(A, 1, "x")).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(st.dir()), 0o700);
        assert_eq!(mode(&st.dir().join(format!("{A}.json"))), 0o600);
    }

    #[test]
    fn workspace_dirs_are_stable_and_distinct() {
        std::env::set_var("RSCH_HOME", "/tmp/rsch-home-test");
        let a = SessionStore::for_workspace(Path::new("/a")).unwrap();
        let b = SessionStore::for_workspace(Path::new("/b")).unwrap();
        assert_ne!(a.dir(), b.dir());
        assert_eq!(
            a.dir(),
            SessionStore::for_workspace(Path::new("/a")).unwrap().dir()
        );
    }
}
