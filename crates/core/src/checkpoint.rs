//! Checkpoints: saved copies of files, so a change can be undone.
//!
//! Two kinds share one store:
//! - **Automatic**: before the agent edits or writes a file, the file's previous state is saved under one
//!   checkpoint per user turn (`auto-...`). If saving fails, the write is refused.
//! - **Manual**: `rsch checkpoint create <id> <paths...>`.
//!
//! Restoring is preview-first: [`CheckpointStore::plan`] shows what would change, and
//! [`CheckpointStore::restore`] refuses to run without `approved = true`. Before it changes anything it saves
//! the current state as an `undo-...` checkpoint, checks every saved copy against its SHA-256, and rolls back
//! if a write fails part-way.
//!
//! Limits: only files RSCH was told about are covered. Changes made by `bash`, `git`, MCP servers or custom
//! tools are not recorded. Symlinks and files over 20 MB are not saved (and an automatic checkpoint that cannot
//! save a file refuses the write instead of skipping it).

use crate::tool::ToolContext;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
const MAX_FILES_PER_CHECKPOINT: usize = 5000;
const MANIFEST_VERSION: u32 = 1;
const DIFF_LINES: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileEntry {
    /// Path relative to the workspace root, with `/` separators.
    pub path: String,
    pub exists: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    #[serde(default)]
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub id: String,
    pub created: u64,
    pub files: Vec<FileEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u32>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanItem {
    pub path: String,
    /// `restore` (overwrite with the saved copy), `delete` (the file did not exist then), or `unchanged`.
    pub action: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub id: String,
    pub items: Vec<PlanItem>,
    /// Unified diff from the current files to the checkpoint, capped.
    pub diff: String,
    /// Files with uncommitted Git changes that this restore would overwrite.
    pub uncommitted: Vec<String>,
}

impl Plan {
    pub fn changes(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.action != "unchanged")
            .count()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreReport {
    pub restored: Vec<String>,
    pub deleted: Vec<String>,
    /// Restoring this checkpoint puts everything back as it was just before the restore.
    pub undo_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub id: String,
    pub created: u64,
    pub session: Option<String>,
    pub turn: Option<u32>,
    pub note: String,
    pub files: Vec<String>,
}

/// Something the agent loop calls before it changes files.
pub trait WriteRecorder: Send + Sync {
    /// Save the current state of `paths`. An `Err` makes the agent refuse the write.
    fn before_write(&self, paths: &[PathBuf]) -> std::result::Result<(), String>;
}

pub struct CheckpointStore {
    dir: PathBuf,
    ctx: ToolContext,
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.contains("..")
        && id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn valid_hash(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())
}

struct State {
    exists: bool,
    bytes: Vec<u8>,
    mode: Option<u32>,
}

impl CheckpointStore {
    pub fn at(dir: PathBuf, root: &Path) -> Result<Self> {
        Ok(Self {
            dir,
            ctx: ToolContext::new(root)?,
        })
    }

    /// The store for a workspace, next to saved sessions. `None` if there is no home or data folder.
    pub fn for_workspace(root: &Path) -> Option<Self> {
        let dir = crate::store::base_dir()?
            .join("checkpoints")
            .join(crate::store::workspace_key(root));
        Self::at(dir, root).ok()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn manifests(&self) -> PathBuf {
        self.dir.join("manifests")
    }
    fn blobs(&self) -> PathBuf {
        self.dir.join("blobs")
    }

    fn mkdir(p: &Path) -> Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(p)?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(p)?;
        Ok(())
    }

    fn write_private(path: &Path, data: &[u8]) -> Result<()> {
        use std::io::Write;
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        {
            let mut f = o.open(&tmp)?;
            f.write_all(data)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    fn put_blob(&self, bytes: &[u8]) -> Result<String> {
        let h = sha(bytes);
        Self::mkdir(&self.blobs())?;
        let p = self.blobs().join(&h);
        if !p.exists() {
            Self::write_private(&p, bytes)?;
        }
        Ok(h)
    }

    fn get_blob(&self, hash: &str) -> Result<Vec<u8>> {
        if !valid_hash(hash) {
            bail!("checkpoint refers to an invalid file hash");
        }
        let b = std::fs::read(self.blobs().join(hash))
            .with_context(|| format!("saved copy {hash} is missing"))?;
        if sha(&b) != hash {
            bail!("saved copy {hash} is corrupt (checksum mismatch)");
        }
        Ok(b)
    }

    /// Workspace-relative path with `/` separators, confined to the workspace.
    pub fn rel(&self, p: &Path) -> Result<String> {
        let full = self.ctx.resolve(&p.to_string_lossy())?;
        Ok(self.ctx.rel(&full))
    }

    fn target(&self, rel: &str) -> Result<PathBuf> {
        if rel.is_empty()
            || Path::new(rel).is_absolute()
            || rel.split('/').any(|c| c == ".." || c.is_empty())
        {
            bail!("checkpoint contains an unsafe path: {rel:?}");
        }
        self.ctx.resolve(rel)
    }

    fn read_state(&self, rel: &str) -> Result<State> {
        let p = self.target(rel)?;
        let meta = match std::fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(State {
                    exists: false,
                    bytes: vec![],
                    mode: None,
                })
            }
            Err(e) => return Err(e.into()),
        };
        if meta.file_type().is_symlink() {
            bail!("{rel} is a symbolic link; checkpoints do not follow or restore links");
        }
        if !meta.is_file() {
            bail!("{rel} is not a regular file");
        }
        if meta.len() > MAX_FILE_BYTES {
            bail!(
                "{rel} is {} bytes; checkpoints skip files over {} MB",
                meta.len(),
                MAX_FILE_BYTES / 1024 / 1024
            );
        }
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            Some(meta.permissions().mode() & 0o7777)
        };
        #[cfg(not(unix))]
        let mode = None;
        Ok(State {
            exists: true,
            bytes: std::fs::read(&p)?,
            mode,
        })
    }

    /// Record the file's current state (including "does not exist yet") and keep a copy of its content.
    pub fn snapshot(&self, rel: &str) -> Result<FileEntry> {
        let st = self.read_state(rel)?;
        if !st.exists {
            return Ok(FileEntry {
                path: rel.into(),
                exists: false,
                hash: None,
                mode: None,
                size: 0,
            });
        }
        let hash = self.put_blob(&st.bytes)?;
        Ok(FileEntry {
            path: rel.into(),
            exists: true,
            hash: Some(hash),
            mode: st.mode,
            size: st.bytes.len() as u64,
        })
    }

    fn save_manifest(&self, m: &Manifest) -> Result<()> {
        if !valid_id(&m.id) {
            bail!(
                "invalid checkpoint id {:?}: use letters, digits, '.', '_' and '-' (max 64)",
                m.id
            );
        }
        Self::mkdir(&self.manifests())?;
        Self::write_private(
            &self.manifests().join(format!("{}.json", m.id)),
            &serde_json::to_vec_pretty(m)?,
        )
    }

    pub fn load(&self, id: &str) -> Result<Manifest> {
        if !valid_id(id) {
            bail!("invalid checkpoint id");
        }
        let b = std::fs::read(self.manifests().join(format!("{id}.json"))).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                anyhow!("no checkpoint named '{id}'")
            } else {
                e.into()
            }
        })?;
        let m: Manifest =
            serde_json::from_slice(&b).with_context(|| format!("checkpoint '{id}' is corrupt"))?;
        if m.version > MANIFEST_VERSION {
            bail!("checkpoint '{id}' was made by a newer RSCH");
        }
        Ok(m)
    }

    /// Expand directories to the files inside them (respecting `.gitignore`) and dedupe.
    fn expand(&self, paths: &[String]) -> Result<Vec<String>> {
        let mut out: BTreeSet<String> = BTreeSet::new();
        for p in paths {
            let full = self.ctx.resolve(p)?;
            if full.is_dir() {
                for e in ignore::WalkBuilder::new(&full).build().flatten() {
                    if e.file_type().is_some_and(|t| t.is_file()) {
                        out.insert(self.ctx.rel(e.path()));
                    }
                }
            } else {
                out.insert(self.ctx.rel(&full));
            }
            if out.len() > MAX_FILES_PER_CHECKPOINT {
                bail!("more than {MAX_FILES_PER_CHECKPOINT} files; name a smaller set of paths");
            }
        }
        Ok(out.into_iter().collect())
    }

    /// Create a manual checkpoint. Fails if the id is taken.
    pub fn create(&self, id: &str, paths: &[String], note: &str) -> Result<Manifest> {
        if !valid_id(id) {
            bail!("invalid checkpoint id {id:?}: use letters, digits, '.', '_' and '-' (max 64)");
        }
        if self.manifests().join(format!("{id}.json")).exists() {
            bail!("a checkpoint named '{id}' already exists");
        }
        let rels = self.expand(paths)?;
        if rels.is_empty() {
            bail!("no files to save");
        }
        let files = rels
            .iter()
            .map(|r| self.snapshot(r))
            .collect::<Result<Vec<_>>>()?;
        let m = Manifest {
            version: MANIFEST_VERSION,
            id: id.into(),
            created: crate::store::now(),
            files,
            session: None,
            turn: None,
            note: note.into(),
        };
        self.save_manifest(&m)?;
        Ok(m)
    }

    /// Newest first.
    pub fn list(&self) -> Vec<Summary> {
        let Ok(rd) = std::fs::read_dir(self.manifests()) else {
            return vec![];
        };
        let mut v: Vec<Summary> = rd
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                let m = self.load(name.strip_suffix(".json")?).ok()?;
                Some(Summary {
                    id: m.id,
                    created: m.created,
                    session: m.session,
                    turn: m.turn,
                    note: m.note,
                    files: m.files.into_iter().map(|f| f.path).collect(),
                })
            })
            .collect();
        v.sort_by(|a, b| b.created.cmp(&a.created).then(b.id.cmp(&a.id)));
        v
    }

    /// What restoring `id` would do, without doing it.
    pub fn plan(&self, id: &str) -> Result<Plan> {
        let m = self.load(id)?;
        let mut items = vec![];
        let mut diff = String::new();
        let mut changed_paths = vec![];
        for f in &m.files {
            let cur = self.read_state(&f.path)?;
            let want = if f.exists {
                Some(self.get_blob(f.hash.as_deref().unwrap_or(""))?)
            } else {
                None
            };
            let action = match (&want, cur.exists) {
                (Some(w), true) if *w == cur.bytes => "unchanged",
                (Some(_), _) => "restore",
                (None, true) => "delete",
                (None, false) => "unchanged",
            };
            if action != "unchanged" {
                changed_paths.push(f.path.clone());
                let (old, new) = (
                    String::from_utf8(cur.bytes.clone()),
                    want.map(String::from_utf8).unwrap_or(Ok(String::new())),
                );
                match (old, new) {
                    (Ok(o), Ok(n)) => {
                        let d = crate::diff::unified(&f.path, &o, &n, DIFF_LINES);
                        if diff.lines().count() < DIFF_LINES {
                            diff.push_str(&d);
                            diff.push('\n');
                        }
                    }
                    _ => diff.push_str(&format!("{}: binary file, {action}\n", f.path)),
                }
            }
            items.push(PlanItem {
                path: f.path.clone(),
                action,
            });
        }
        let uncommitted = self.uncommitted(&changed_paths);
        Ok(Plan {
            id: m.id,
            items,
            diff,
            uncommitted,
        })
    }

    fn uncommitted(&self, paths: &[String]) -> Vec<String> {
        if paths.is_empty() {
            return vec![];
        }
        let out = std::process::Command::new("git")
            .args([
                "-c",
                "core.fsmonitor=false",
                "status",
                "--porcelain=v1",
                "--",
            ])
            .args(paths)
            .current_dir(&self.ctx.root)
            .stdin(std::process::Stdio::null())
            .output();
        match out {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter_map(|l| l.get(3..).map(|p| p.trim().to_string()))
                .collect(),
            _ => vec![],
        }
    }

    fn apply(&self, rel: &str, want: Option<(&[u8], Option<u32>)>) -> Result<()> {
        let p = self.target(rel)?;
        match want {
            None => match std::fs::remove_file(&p) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.into()),
            },
            Some((bytes, mode)) => {
                if let Some(parent) = p.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let tmp = p.with_file_name(format!(".rsch-restore-{}", std::process::id()));
                std::fs::write(&tmp, bytes)?;
                #[cfg(unix)]
                if let Some(m) = mode {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(m))?;
                }
                #[cfg(not(unix))]
                let _ = mode;
                std::fs::rename(&tmp, &p).inspect_err(|_| {
                    let _ = std::fs::remove_file(&tmp);
                })?;
                Ok(())
            }
        }
    }

    /// Restore a checkpoint. Does nothing unless `approved` is true.
    pub fn restore(&self, id: &str, approved: bool) -> Result<RestoreReport> {
        if !approved {
            bail!("restore needs approval: review the plan first, then approve it");
        }
        let m = self.load(id)?;
        let plan = self.plan(id)?;
        // Preflight: every saved copy must be readable and intact before anything is touched.
        let mut todo: Vec<(&FileEntry, Option<Vec<u8>>)> = vec![];
        for (f, item) in m.files.iter().zip(&plan.items) {
            if item.action == "unchanged" {
                continue;
            }
            let data = if f.exists {
                Some(self.get_blob(f.hash.as_deref().unwrap_or(""))?)
            } else {
                None
            };
            todo.push((f, data));
        }
        if todo.is_empty() {
            return Ok(RestoreReport {
                restored: vec![],
                deleted: vec![],
                undo_id: None,
            });
        }
        // Save the current state so the restore itself can be undone.
        let undo_id = format!(
            "undo-{}-{}",
            id.chars().take(40).collect::<String>(),
            crate::store::now()
        );
        let before: Vec<FileEntry> = todo
            .iter()
            .map(|(f, _)| self.snapshot(&f.path))
            .collect::<Result<_>>()?;
        self.save_manifest(&Manifest {
            version: MANIFEST_VERSION,
            id: undo_id.clone(),
            created: crate::store::now(),
            files: before.clone(),
            session: m.session.clone(),
            turn: None,
            note: format!("state before restoring '{id}'"),
        })?;

        let mut applied: Vec<usize> = vec![];
        for (i, (f, data)) in todo.iter().enumerate() {
            let res = self.apply(&f.path, data.as_deref().map(|d| (d, f.mode)));
            if let Err(e) = res {
                let mut failed = vec![];
                for &j in applied.iter().rev() {
                    let b = &before[j];
                    let old = if b.exists {
                        self.get_blob(b.hash.as_deref().unwrap_or("")).ok()
                    } else {
                        None
                    };
                    if self
                        .apply(&b.path, old.as_deref().map(|d| (d, b.mode)))
                        .is_err()
                    {
                        failed.push(b.path.clone());
                    }
                }
                return Err(if failed.is_empty() {
                    anyhow!(
                        "restore failed on {}: {e:#}. Everything was rolled back.",
                        f.path
                    )
                } else {
                    anyhow!("restore failed on {}: {e:#}. Rollback also failed for: {}. Restore '{undo_id}' to recover.", f.path, failed.join(", "))
                });
            }
            applied.push(i);
        }
        let (mut restored, mut deleted) = (vec![], vec![]);
        for (f, data) in &todo {
            if data.is_some() {
                restored.push(f.path.clone())
            } else {
                deleted.push(f.path.clone())
            }
        }
        Ok(RestoreReport {
            restored,
            deleted,
            undo_id: Some(undo_id),
        })
    }

    /// Keep the newest `keep` automatic checkpoints, delete the older ones, and drop saved copies nothing refers to.
    pub fn prune_auto(&self, keep: usize) -> Result<usize> {
        let autos: Vec<Summary> = self
            .list()
            .into_iter()
            .filter(|s| s.id.starts_with("auto-"))
            .collect();
        let mut removed = 0;
        for s in autos.iter().skip(keep) {
            if std::fs::remove_file(self.manifests().join(format!("{}.json", s.id))).is_ok() {
                removed += 1;
            }
        }
        if removed > 0 {
            self.gc_blobs();
        }
        Ok(removed)
    }

    fn gc_blobs(&self) {
        let mut live: BTreeSet<String> = BTreeSet::new();
        if let Ok(rd) = std::fs::read_dir(self.manifests()) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if let Some(id) = name.strip_suffix(".json") {
                    if let Ok(m) = self.load(id) {
                        live.extend(m.files.into_iter().filter_map(|f| f.hash));
                    }
                }
            }
        }
        if let Ok(rd) = std::fs::read_dir(self.blobs()) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if valid_hash(&name) && !live.contains(&name) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }
}

/// Records the state of each file the first time it is about to change during one user turn.
pub struct TurnRecorder {
    store: std::sync::Arc<CheckpointStore>,
    id: String,
    session: String,
    turn: u32,
    files: Mutex<Vec<FileEntry>>,
}

impl TurnRecorder {
    pub fn new(store: std::sync::Arc<CheckpointStore>, session: &str, turn: u32) -> Self {
        let short: String = session.chars().take(8).collect();
        let id = format!("auto-{short}-{turn:03}-{:04}", crate::store::now() % 10_000);
        Self {
            store,
            id,
            session: session.into(),
            turn,
            files: Mutex::new(vec![]),
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

impl WriteRecorder for TurnRecorder {
    fn before_write(&self, paths: &[PathBuf]) -> std::result::Result<(), String> {
        let mut files = self.files.lock().unwrap();
        let mut added = false;
        for p in paths {
            let rel = self.store.rel(p).map_err(|e| format!("{e:#}"))?;
            if files.iter().any(|f| f.path == rel) {
                continue; // keep the state from before the first change this turn
            }
            files.push(self.store.snapshot(&rel).map_err(|e| format!("{e:#}"))?);
            added = true;
        }
        if added {
            let m = Manifest {
                version: MANIFEST_VERSION,
                id: self.id.clone(),
                created: crate::store::now(),
                files: files.clone(),
                session: Some(self.session.clone()),
                turn: Some(self.turn),
                note: String::new(),
            };
            self.store.save_manifest(&m).map_err(|e| format!("{e:#}"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, tempfile::TempDir, CheckpointStore) {
        let ws = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let st = CheckpointStore::at(data.path().join("cp"), ws.path()).unwrap();
        (ws, data, st)
    }

    #[test]
    fn create_plan_restore_round_trip_with_undo() {
        let (ws, _d, st) = setup();
        std::fs::write(ws.path().join("a.txt"), "one\n").unwrap();
        std::fs::write(ws.path().join("b.txt"), "bee\n").unwrap();
        st.create(
            "before",
            &["a.txt".into(), "b.txt".into(), "new.txt".into()],
            "test",
        )
        .unwrap();
        std::fs::write(ws.path().join("a.txt"), "ONE CHANGED\n").unwrap();
        std::fs::write(ws.path().join("new.txt"), "agent made me\n").unwrap();
        // b.txt is untouched

        let plan = st.plan("before").unwrap();
        let act = |p: &str| plan.items.iter().find(|i| i.path == p).unwrap().action;
        assert_eq!(
            (act("a.txt"), act("b.txt"), act("new.txt")),
            ("restore", "unchanged", "delete")
        );
        assert!(
            plan.diff.contains("-ONE CHANGED") && plan.diff.contains("+one"),
            "{}",
            plan.diff
        );
        assert_eq!(plan.changes(), 2);
        // Planning changes nothing.
        assert_eq!(
            std::fs::read_to_string(ws.path().join("a.txt")).unwrap(),
            "ONE CHANGED\n"
        );

        assert!(
            st.restore("before", false).is_err(),
            "restore needs approval"
        );
        assert_eq!(
            std::fs::read_to_string(ws.path().join("a.txt")).unwrap(),
            "ONE CHANGED\n"
        );

        let rep = st.restore("before", true).unwrap();
        assert_eq!(rep.restored, vec!["a.txt"]);
        assert_eq!(rep.deleted, vec!["new.txt"]);
        assert_eq!(
            std::fs::read_to_string(ws.path().join("a.txt")).unwrap(),
            "one\n"
        );
        assert!(!ws.path().join("new.txt").exists());

        // The restore can itself be undone.
        let undo = rep.undo_id.unwrap();
        st.restore(&undo, true).unwrap();
        assert_eq!(
            std::fs::read_to_string(ws.path().join("a.txt")).unwrap(),
            "ONE CHANGED\n"
        );
        assert_eq!(
            std::fs::read_to_string(ws.path().join("new.txt")).unwrap(),
            "agent made me\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn keeps_file_mode() {
        use std::os::unix::fs::PermissionsExt;
        let (ws, _d, st) = setup();
        let p = ws.path().join("run.sh");
        std::fs::write(&p, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        st.create("m", &["run.sh".into()], "").unwrap();
        std::fs::write(&p, "changed").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        st.restore("m", true).unwrap();
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    #[test]
    fn corrupt_or_missing_copy_blocks_the_restore_before_anything_changes() {
        let (ws, _d, st) = setup();
        std::fs::write(ws.path().join("a.txt"), "A\n").unwrap();
        std::fs::write(ws.path().join("b.txt"), "B\n").unwrap();
        let m = st
            .create("c", &["a.txt".into(), "b.txt".into()], "")
            .unwrap();
        std::fs::write(ws.path().join("a.txt"), "A2\n").unwrap();
        std::fs::write(ws.path().join("b.txt"), "B2\n").unwrap();
        let h = m.files[1].hash.clone().unwrap();
        std::fs::write(st.blobs().join(&h), "tampered").unwrap();
        let e = st.restore("c", true).unwrap_err().to_string();
        assert!(e.contains("corrupt") || e.contains("checksum"), "{e}");
        assert_eq!(
            std::fs::read_to_string(ws.path().join("a.txt")).unwrap(),
            "A2\n",
            "a.txt must not be half-restored"
        );
        assert_eq!(
            std::fs::read_to_string(ws.path().join("b.txt")).unwrap(),
            "B2\n"
        );
        std::fs::remove_file(st.blobs().join(&h)).unwrap();
        assert!(st
            .restore("c", true)
            .unwrap_err()
            .to_string()
            .contains("missing"));
    }

    #[test]
    fn rejects_bad_ids_escaping_paths_symlinks_and_duplicates() {
        let (ws, _d, st) = setup();
        std::fs::write(ws.path().join("a.txt"), "x").unwrap();
        for bad in [
            "",
            "../x",
            "a/b",
            ".hidden",
            "a..b",
            &"x".repeat(65),
            "sp ace",
        ] {
            assert!(st.create(bad, &["a.txt".into()], "").is_err(), "{bad:?}");
            assert!(st.load(bad).is_err(), "{bad:?}");
        }
        assert!(st.create("ok", &["../outside".into()], "").is_err());
        assert!(st.create("ok", &["/etc/passwd".into()], "").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/hostname", ws.path().join("link")).unwrap();
            // A link that leaves the workspace is refused outright.
            assert!(st.create("sym", &["link".into()], "").is_err());
            // A link that stays inside is followed to the real file, so a restore never replaces the link.
            std::os::unix::fs::symlink("a.txt", ws.path().join("inner")).unwrap();
            let m = st.create("inner-link", &["inner".into()], "").unwrap();
            assert_eq!(m.files[0].path, "a.txt");
        }
        st.create("dup", &["a.txt".into()], "").unwrap();
        assert!(st
            .create("dup", &["a.txt".into()], "")
            .unwrap_err()
            .to_string()
            .contains("already exists"));
        assert!(st
            .load("nope")
            .unwrap_err()
            .to_string()
            .contains("no checkpoint"));
    }

    #[test]
    fn a_tampered_manifest_cannot_write_outside_the_workspace() {
        let (ws, _d, st) = setup();
        std::fs::write(ws.path().join("a.txt"), "x").unwrap();
        let m = st.create("t", &["a.txt".into()], "").unwrap();
        let hash = m.files[0].hash.clone();
        for evil in ["../escape.txt", "/tmp/escape.txt", "a//b"] {
            let mut bad = m.clone();
            bad.id = "evil".into();
            bad.files[0].path = evil.into();
            bad.files[0].hash = hash.clone();
            st.save_manifest(&bad).unwrap();
            assert!(st.restore("evil", true).is_err(), "{evil}");
        }
        assert!(!ws.path().parent().unwrap().join("escape.txt").exists());
    }

    #[test]
    fn directories_expand_and_respect_gitignore() {
        let (ws, _d, st) = setup();
        std::fs::create_dir_all(ws.path().join("src/deep")).unwrap();
        std::fs::write(ws.path().join("src/a.rs"), "a").unwrap();
        std::fs::write(ws.path().join("src/deep/b.rs"), "b").unwrap();
        std::fs::write(ws.path().join("src/skip.log"), "log").unwrap();
        std::fs::write(ws.path().join(".gitignore"), "*.log\n").unwrap();
        std::fs::create_dir(ws.path().join(".git")).unwrap(); // the ignore crate honours .gitignore inside a repo
        let m = st.create("dir", &["src".into()], "").unwrap();
        let paths: Vec<_> = m.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["src/a.rs", "src/deep/b.rs"]);
    }

    #[test]
    fn turn_recorder_keeps_the_state_from_before_the_first_change_and_prunes() {
        let (ws, _d, st) = setup();
        let st = std::sync::Arc::new(st);
        std::fs::write(ws.path().join("a.txt"), "original\n").unwrap();
        let rec = TurnRecorder::new(st.clone(), "11111111-1111-4111-8111-111111111111", 1);
        rec.before_write(&[ws.path().join("a.txt"), ws.path().join("fresh.txt")])
            .unwrap();
        std::fs::write(ws.path().join("a.txt"), "edit 1\n").unwrap();
        std::fs::write(ws.path().join("fresh.txt"), "new\n").unwrap();
        rec.before_write(&[ws.path().join("a.txt")]).unwrap(); // second touch must not overwrite the saved state
        std::fs::write(ws.path().join("a.txt"), "edit 2\n").unwrap();
        let rep = st.restore(rec.id(), true).unwrap();
        assert_eq!(
            std::fs::read_to_string(ws.path().join("a.txt")).unwrap(),
            "original\n"
        );
        assert!(!ws.path().join("fresh.txt").exists());
        assert_eq!(rep.deleted, vec!["fresh.txt"]);
        let s = st.list().into_iter().find(|s| s.id == rec.id()).unwrap();
        assert_eq!(
            (s.session.as_deref(), s.turn),
            (Some("11111111-1111-4111-8111-111111111111"), Some(1))
        );
        // Pruning keeps manual and undo checkpoints and only drops old automatic ones.
        for t in 2..6 {
            let r = TurnRecorder::new(st.clone(), "11111111-1111-4111-8111-111111111111", t);
            r.before_write(&[ws.path().join("a.txt")]).unwrap();
        }
        st.create("manual", &["a.txt".into()], "").unwrap();
        let before = st
            .list()
            .iter()
            .filter(|s| s.id.starts_with("auto-"))
            .count();
        assert!(before >= 4);
        st.prune_auto(2).unwrap();
        let ids: Vec<_> = st.list().into_iter().map(|s| s.id).collect();
        assert_eq!(ids.iter().filter(|i| i.starts_with("auto-")).count(), 2);
        assert!(ids.contains(&"manual".to_string()) && ids.iter().any(|i| i.starts_with("undo-")));
        assert!(
            st.plan("manual").is_ok(),
            "blobs still needed by kept checkpoints survive pruning"
        );
    }

    #[test]
    fn oversize_files_are_refused_not_skipped() {
        let (ws, _d, st) = setup();
        let f = std::fs::File::create(ws.path().join("big.bin")).unwrap();
        f.set_len(MAX_FILE_BYTES + 1).unwrap();
        let rec = TurnRecorder::new(
            std::sync::Arc::new(st),
            "22222222-2222-4222-8222-222222222222",
            1,
        );
        let e = rec.before_write(&[ws.path().join("big.bin")]).unwrap_err();
        assert!(e.contains("skip files over"), "{e}");
    }
}
