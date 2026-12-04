//! The delta store: one Loro CRDT document per repository.
//!
//! Every recorded edit is one Loro *change* (a "delta") with a stable id (peer + counter),
//! a Lamport clock, a timestamp, and JSON metadata in its commit message. File text lives in
//! root text containers, so any character can be traced back to the delta that inserted it.

use crate::{fnv, git, git_bytes, now, other};
use loro::cursor::Side;
use loro::{ChangeMeta, ExportMode, Frontiers, LoroDoc, LoroText, ToJson, UpdateOptions, ID};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{fs, io, thread};

/// What a delta did and who it belongs to. Stored as the Loro change's commit message.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Meta {
    /// base (imported from git), agent, human, message, thread, commit
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub thread: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tool: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct Delta {
    pub id: String,
    pub peer: u64,
    pub counter: i32,
    pub len: usize,
    pub lamport: u32,
    pub ts: i64,
    #[serde(flatten)]
    pub meta: Meta,
}

impl Delta {
    fn from_change(c: &ChangeMeta) -> Delta {
        let meta = c.message.as_deref().and_then(|m| serde_json::from_str(m).ok()).unwrap_or_default();
        Delta {
            id: delta_id(c.id),
            peer: c.id.peer,
            counter: c.id.counter,
            len: c.len,
            lamport: c.lamport,
            ts: c.timestamp,
            meta,
        }
    }
    /// Id of the last op in this delta: the version "right after" it.
    pub fn end(&self) -> ID {
        ID::new(self.peer, self.counter + self.len.max(1) as i32 - 1)
    }
    pub fn is_edit(&self) -> bool {
        matches!(self.meta.kind.as_str(), "base" | "agent" | "human")
    }
}

pub fn delta_id(id: ID) -> String {
    format!("{:x}.{}", id.peer, id.counter)
}

/// Short display form: first 6 hex digits of the actor + counter. `find_delta` accepts it.
pub fn short_id(id: &str) -> String {
    match id.split_once('.') {
        Some((p, c)) => format!("{}.{c}", &p[..p.len().min(6)]),
        None => id.to_string(),
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Thread {
    #[serde(default)]
    pub id: String,
    pub agent: String,
    pub title: String,
    pub created: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Message {
    pub thread: String,
    pub role: String,
    pub text: String,
    pub ts: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CommitMark {
    #[serde(default)]
    pub sha: String,
    pub frontiers: String,
    pub ts: u64,
    pub subject: String,
}

/// Loro root container names can't contain '/'.
pub fn container(file: &str) -> String {
    format!("file:{}", file.replace('/', "\u{1f}"))
}

/// Loro peer ids are kept to 53 bits so they survive JavaScript numbers in the UI.
pub fn peer(seed: &str) -> u64 {
    (fnv(seed) & ((1 << 53) - 1)).max(1)
}

pub fn agent_peer(session: &str) -> u64 {
    peer(&format!("agent:{session}"))
}

pub fn db_dir(root: &Path) -> io::Result<PathBuf> {
    Ok(root.join(git(root, &["rev-parse", "--git-path", "nuace-db"])?.trim()))
}

pub struct Store {
    pub root: PathBuf,
    dir: PathBuf,
    pub doc: LoroDoc,
    lock: Option<Lock>,
}

struct Lock(PathBuf);
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn acquire(path: &Path) -> io::Result<Lock> {
    for _ in 0..500 {
        match fs::OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(_) => return Ok(Lock(path.to_path_buf())),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                // A crashed writer leaves its lock behind; real writers finish in well under a minute.
                let age = fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
                if age.is_some_and(|a| a > Duration::from_secs(60)) {
                    let _ = fs::remove_file(path);
                } else {
                    thread::sleep(Duration::from_millis(20));
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("timed out waiting for the nuace-db lock"))
}

impl Store {
    /// True once `nuace-db init` has run in this repo.
    pub fn exists(root: &Path) -> bool {
        db_dir(root).map(|d| d.join("db.loro").exists()).unwrap_or(false)
    }

    /// Open for writing (takes the repo lock).
    pub fn open(root: &Path) -> io::Result<Store> {
        Self::load(root, true)
    }

    /// Open a read-only view; never blocks writers.
    pub fn open_read(root: &Path) -> io::Result<Store> {
        Self::load(root, false)
    }

    fn load(root: &Path, write: bool) -> io::Result<Store> {
        let dir = db_dir(root)?;
        fs::create_dir_all(&dir)?;
        let lock = if write { Some(acquire(&dir.join("lock"))?) } else { None };
        let doc = match fs::read(dir.join("db.loro")) {
            Ok(b) => LoroDoc::from_snapshot(&b).map_err(other)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => LoroDoc::new(),
            Err(e) => return Err(e),
        };
        doc.set_record_timestamp(true);
        doc.set_change_merge_interval(-1); // never merge two recorded edits into one delta
        Ok(Store { root: root.to_path_buf(), dir, doc, lock })
    }

    pub fn db_path(&self) -> PathBuf {
        self.dir.join("db.loro")
    }

    pub fn save(&self) -> io::Result<()> {
        if self.lock.is_none() {
            return Err(io::Error::other("store opened read-only"));
        }
        self.doc.commit();
        let bytes = self.doc.export(ExportMode::Snapshot).map_err(other)?;
        let tmp = self.dir.join("db.loro.tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, self.db_path())
    }

    /// A random id per clone, so two machines never share a human peer id.
    fn clone_id(&self) -> io::Result<String> {
        let path = self.dir.join("clone-id");
        if let Ok(id) = fs::read_to_string(&path) {
            return Ok(id.trim().to_string());
        }
        let id = format!("{:x}", fnv(&format!("{:?}{}", std::time::SystemTime::now(), std::process::id())));
        fs::write(&path, &id)?;
        Ok(id)
    }

    pub fn human_peer(&self) -> io::Result<u64> {
        let email = git(&self.root, &["config", "user.email"]).unwrap_or_default();
        Ok(peer(&format!("human:{}:{}", email.trim(), self.clone_id()?)))
    }

    /// Run `f` as one delta authored by `peer`.
    fn write(&self, peer: u64, meta: &Meta, f: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        self.doc.commit();
        self.doc.set_peer_id(peer).map_err(other)?;
        f()?;
        self.doc.set_next_commit_message(&serde_json::to_string(meta)?);
        self.doc.commit();
        Ok(())
    }

    // ---------- files ----------

    pub fn text(&self, file: &str) -> LoroText {
        self.doc.get_text(container(file).as_str())
    }

    pub fn tracked(&self, file: &str) -> bool {
        self.doc.get_map("files").get(file).is_some()
    }

    pub fn files(&self) -> Vec<String> {
        let mut files: Vec<String> = self.doc.get_map("files").keys().map(|k| k.to_string()).collect();
        files.sort();
        files
    }

    /// Record `content` as the new state of `file`, as one delta by `peer`. False if nothing changed.
    pub fn record(&self, file: &str, content: &str, peer: u64, meta: &Meta) -> io::Result<bool> {
        let text = self.text(file);
        let files = self.doc.get_map("files");
        let known = files.get(file).is_some();
        if known && text.to_string() == content {
            return Ok(false);
        }
        self.write(peer, meta, || {
            text.update(content, UpdateOptions::default()).map_err(|e| other(format!("{e:?}")))?;
            if !known {
                files.insert(file, true).map_err(other)?;
            }
            Ok(())
        })?;
        Ok(true)
    }

    /// The first time a file is touched, import its text at git HEAD as a "base" delta.
    // ponytail: two clones importing the same base before syncing get the same op ids (deterministic
    // peer), so the merge dedups them; a Lamport mismatch only affects ordering of concurrent inserts.
    pub fn ensure_base(&self, file: &str) -> io::Result<()> {
        if self.tracked(file) {
            return Ok(());
        }
        let blob = git(&self.root, &["rev-parse", "-q", "--verify", &format!("HEAD:{file}")])
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let content = if blob.is_empty() {
            String::new()
        } else {
            String::from_utf8(git_bytes(&self.root, &["cat-file", "blob", &blob], &[])?).unwrap_or_default()
        };
        let meta = Meta { kind: "base".into(), file: file.into(), ..Default::default() };
        self.record(file, &content, peer(&format!("base:{file}:{blob}")), &meta)?;
        Ok(())
    }

    /// Bring the store in line with the file on disk. Binary files are skipped.
    pub fn sync_file(&self, file: &str, peer: u64, meta: Meta) -> io::Result<bool> {
        let content = match fs::read(self.root.join(file)) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(s) => s,
                Err(_) => return Ok(false),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        self.ensure_base(file)?;
        self.record(file, &content, peer, &Meta { file: file.into(), ..meta })
    }

    // ---------- threads, messages, commits ----------

    fn json_map<T: serde::de::DeserializeOwned>(&self, name: &str) -> Vec<(String, T)> {
        let Value::Object(map) = self.doc.get_map(name).get_deep_value().to_json_value() else { return vec![] };
        map.into_iter()
            .filter_map(|(k, v)| Some((k, serde_json::from_str(v.as_str()?).ok()?)))
            .collect()
    }

    pub fn threads(&self) -> Vec<Thread> {
        let mut threads: Vec<Thread> =
            self.json_map::<Thread>("threads").into_iter().map(|(id, t)| Thread { id, ..t }).collect();
        threads.sort_by_key(|t| t.created);
        threads
    }

    pub fn thread(&self, id: &str) -> Option<Thread> {
        self.threads().into_iter().find(|t| t.id == id)
    }

    /// Create the thread for an agent session, titled by its first prompt.
    pub fn upsert_thread(&self, id: &str, agent: &str, prompt: Option<&str>) -> io::Result<()> {
        let title = |p: &str| p.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().chars().take(80).collect();
        let thread = match (self.thread(id), prompt) {
            (Some(t), Some(p)) if t.title.is_empty() => Thread { title: title(p), id: String::new(), ..t },
            (Some(_), _) => return Ok(()),
            (None, p) => Thread {
                id: String::new(),
                agent: agent.into(),
                title: p.map(title).unwrap_or_default(),
                created: now(),
            },
        };
        let meta = Meta { kind: "thread".into(), thread: id.into(), ..Default::default() };
        self.write(agent_peer(id), &meta, || {
            self.doc.get_map("threads").insert(id, serde_json::to_string(&thread)?).map_err(other)
        })
    }

    pub fn messages(&self) -> Vec<Message> {
        self.doc
            .get_list("messages")
            .to_vec()
            .iter()
            .filter_map(|v| serde_json::from_str(v.to_json_value().as_str()?).ok())
            .collect()
    }

    pub fn add_message(&self, m: &Message, peer: u64) -> io::Result<()> {
        let meta = Meta { kind: "message".into(), thread: m.thread.clone(), ..Default::default() };
        self.write(peer, &meta, || self.doc.get_list("messages").push(serde_json::to_string(m)?).map_err(other))
    }

    pub fn commits(&self) -> Vec<CommitMark> {
        let mut commits: Vec<CommitMark> =
            self.json_map::<CommitMark>("commits").into_iter().map(|(sha, c)| CommitMark { sha, ..c }).collect();
        commits.sort_by_key(|c| c.ts);
        commits
    }

    /// Remember which version of the store a git commit corresponds to.
    pub fn mark_commit(&self, sha: &str, subject: &str, peer: u64) -> io::Result<()> {
        let frontiers: String = self.doc.oplog_frontiers().encode().iter().map(|b| format!("{b:02x}")).collect();
        let mark = CommitMark { sha: String::new(), frontiers, ts: now(), subject: subject.into() };
        let meta = Meta { kind: "commit".into(), ..Default::default() };
        self.write(peer, &meta, || {
            self.doc.get_map("commits").insert(sha, serde_json::to_string(&mark)?).map_err(other)
        })
    }

    // ---------- history ----------

    /// Every delta, oldest first (by Lamport clock, then actor).
    pub fn deltas(&self) -> Vec<Delta> {
        let heads: Vec<ID> = self.doc.oplog_frontiers().iter().collect();
        let mut by_id = BTreeMap::new();
        let _ = self.doc.travel_change_ancestors(&heads, &mut |c| {
            let d = Delta::from_change(&c);
            by_id.insert(d.id.clone(), d);
            ControlFlow::Continue(())
        });
        let mut out: Vec<Delta> = by_id.into_values().collect();
        out.sort_by_key(|d| (d.lamport, d.peer));
        out
    }

    /// Resolve a full or short delta id.
    pub fn find_delta(&self, id: &str) -> Option<Delta> {
        let (p, c) = id.split_once('.')?;
        let mut hits = self.deltas().into_iter().filter(|d| d.counter.to_string() == c && format!("{:x}", d.peer).starts_with(p));
        let first = hits.next()?;
        hits.next().is_none().then_some(first)
    }

    pub fn delta_of(&self, op: ID) -> Option<Delta> {
        self.doc.get_change(op).map(|c| Delta::from_change(&c))
    }

    /// The delta that wrote most of a line's characters; a tie goes to the newer one.
    pub fn line_owner(&self, ops: &[ID]) -> Option<Delta> {
        let mut tally: Vec<(Delta, usize)> = Vec::new();
        for &op in ops {
            let Some(d) = self.delta_of(op) else { continue };
            match tally.iter_mut().find(|(x, _)| x.id == d.id) {
                Some(t) => t.1 += 1,
                None => tally.push((d, 1)),
            }
        }
        tally.into_iter().max_by_key(|(d, n)| (*n, d.lamport, d.peer)).map(|(d, _)| d)
    }

    /// The store as it was right after `delta`.
    pub fn fork_after(&self, delta: &Delta) -> io::Result<LoroDoc> {
        self.doc.fork_at(&Frontiers::from_id(delta.end())).map_err(other)
    }
}

/// Lines of a text, without the empty line after a trailing newline.
pub fn lines(s: &str) -> Vec<&str> {
    let mut v: Vec<&str> = s.split('\n').collect();
    if s.ends_with('\n') {
        v.pop();
    }
    v
}

/// For each line, the op ids of its non-blank characters, in order.
pub fn line_ops(text: &LoroText) -> Vec<Vec<ID>> {
    let s = text.to_string();
    let mut pos = 0;
    lines(&s)
        .into_iter()
        .map(|line| {
            let ids = line
                .chars()
                .enumerate()
                .filter(|(_, c)| !c.is_whitespace())
                .filter_map(|(i, _)| text.get_cursor(pos + i, Side::Middle).and_then(|c| c.id))
                .collect();
            pos += line.chars().count() + 1;
            ids
        })
        .collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn temp_repo(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nuace-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]).unwrap();
        git(&dir, &["config", "user.email", "test@example.com"]).unwrap();
        git(&dir, &["config", "user.name", "Test"]).unwrap();
        fs::canonicalize(&dir).unwrap()
    }

    #[test]
    fn a_line_belongs_to_whoever_wrote_most_of_it() {
        let root = temp_repo("owner");
        let s = Store::open(&root).unwrap();
        let agent = Meta { kind: "agent".into(), thread: "s1".into(), file: "a.rs".into(), ..Default::default() };
        let human = Meta { kind: "human".into(), file: "a.rs".into(), ..Default::default() };
        s.ensure_base("a.rs").unwrap();
        s.record("a.rs", "let x = 1;\nlet total = price * qty;\n", agent_peer("s1"), &agent).unwrap();
        // the person keeps the first word of line 1 but rewrites the rest; line 2 gets a small tweak
        s.record("a.rs", "let retries_before_giving_up = compute();\nlet total = price * qty * 2;\n", peer("human:x"), &human)
            .unwrap();
        let kinds: Vec<String> =
            line_ops(&s.text("a.rs")).iter().map(|ops| s.line_owner(ops).unwrap().meta.kind).collect();
        assert_eq!(kinds, ["human", "agent"]);
    }

    #[test]
    fn attributes_each_line_to_its_delta_and_travels_in_time() {
        let root = temp_repo("store");
        let s = Store::open(&root).unwrap();
        let agent = Meta { kind: "agent".into(), thread: "s1".into(), file: "a.rs".into(), ..Default::default() };
        let human = Meta { kind: "human".into(), file: "a.rs".into(), ..Default::default() };

        s.ensure_base("a.rs").unwrap();
        assert!(s.record("a.rs", "fn a() {}\n", agent_peer("s1"), &agent).unwrap());
        assert!(!s.record("a.rs", "fn a() {}\n", agent_peer("s1"), &agent).unwrap(), "no-op edit");
        assert!(s.record("a.rs", "// hi\nfn a() {}\n", peer("human:x"), &human).unwrap());
        s.save().unwrap();
        drop(s);

        let s = Store::open_read(&root).unwrap();
        let text = s.text("a.rs");
        let kinds: Vec<String> =
            line_ops(&text).iter().map(|ops| s.line_owner(ops).unwrap().meta.kind).collect();
        assert_eq!(kinds, ["human", "agent"]);

        let edits: Vec<Delta> = s.deltas().into_iter().filter(|d| d.is_edit()).collect();
        assert_eq!(edits.iter().map(|d| d.meta.kind.as_str()).collect::<Vec<_>>(), ["base", "agent", "human"]);
        let past = s.fork_after(&edits[1]).unwrap();
        assert_eq!(past.get_text(container("a.rs").as_str()).to_string(), "fn a() {}\n");
        assert_eq!(s.find_delta(&short_id(&edits[1].id)).unwrap().id, edits[1].id);
        fs::remove_dir_all(&root).ok();
    }
}
