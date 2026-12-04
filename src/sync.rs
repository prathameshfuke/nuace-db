//! Git-native sync: the store's snapshot lives on `refs/nuace/db` in your normal remote.
//! Merging is the CRDT's job, so sync never conflicts and needs no server.

use crate::store::Store;
use crate::{git, git_bytes, git_in, other};
use std::io;
use std::path::Path;

const REF: &str = "refs/nuace/db";
const REMOTE_REF: &str = "refs/nuace/remotes/origin/db";

pub fn sync(root: &Path) -> io::Result<()> {
    let store = Store::open(root)?;
    let before = store.deltas().len();

    // A missing remote ref (nobody has synced yet) makes the fetch fail; that's fine.
    let remote = git(root, &["fetch", "-q", "origin", &format!("+{REF}:{REMOTE_REF}")])
        .ok()
        .and_then(|_| git(root, &["rev-parse", REMOTE_REF]).ok())
        .map(|s| s.trim().to_string());
    if let Some(r) = &remote {
        let bytes = git_bytes(root, &["cat-file", "blob", &format!("{r}:db.loro")], &[])?;
        store.doc.import(&bytes).map_err(other)?;
    }
    let pulled = store.deltas().len() - before;
    store.save()?;

    let blob = git(root, &["hash-object", "-w", &store.db_path().to_string_lossy()])?;
    let tree = git_in(root, &["mktree"], &format!("100644 blob {}\tdb.loro\n", blob.trim()))?;
    let tree = tree.trim();
    let local = git(root, &["rev-parse", "-q", "--verify", REF]).ok().map(|s| s.trim().to_string());
    let mut parents: Vec<String> = local.into_iter().chain(remote).collect();
    parents.dedup();
    let unchanged = parents.len() == 1
        && git(root, &["rev-parse", &format!("{}^{{tree}}", parents[0])]).is_ok_and(|t| t.trim() == tree);
    let head = if unchanged {
        parents[0].clone()
    } else {
        // internal bookkeeping commit: its own identity, so sync works where git has no user.name set
        let mut args = vec!["-c", "user.name=nuace-db", "-c", "user.email=nuace-db@localhost", "commit-tree", tree, "-m", "nuace-db sync"];
        for p in &parents {
            args.extend(["-p", p.as_str()]);
        }
        git(root, &args)?.trim().to_string()
    };
    git(root, &["update-ref", REF, &head])?;
    git(root, &["push", "-q", "origin", REF])?;
    println!("Synced with origin: {pulled} deltas pulled, {} in total.", store.deltas().len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::temp_repo;
    use crate::store::{agent_peer, Meta};

    #[test]
    fn two_clones_merge_through_the_remote() {
        let a = temp_repo("sync-a");
        let remote = a.with_file_name(format!("nuace-sync-remote-{}", std::process::id()));
        let b = a.with_file_name(format!("nuace-sync-b-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&remote);
        let _ = std::fs::remove_dir_all(&b);
        git(&a, &["init", "-q", "--bare", &remote.to_string_lossy()]).unwrap();
        git(&a, &["remote", "add", "origin", &remote.to_string_lossy()]).unwrap();
        git(&a, &["clone", "-q", &remote.to_string_lossy(), &b.to_string_lossy()]).unwrap();
        git(&b, &["config", "user.email", "b@example.com"]).unwrap();

        let edit = |root: &Path, file: &str, text: &str, session: &str| {
            let s = Store::open(root).unwrap();
            let meta = Meta { kind: "agent".into(), thread: session.into(), file: file.into(), ..Default::default() };
            s.record(file, text, agent_peer(session), &meta).unwrap();
            s.save().unwrap();
        };
        edit(&a, "x.txt", "from a\n", "sa");
        edit(&b, "y.txt", "from b\n", "sb");
        sync(&a).unwrap();
        sync(&b).unwrap();
        sync(&a).unwrap();
        for root in [&a, &b] {
            let s = Store::open_read(root).unwrap();
            assert_eq!(s.files(), ["x.txt", "y.txt"]);
            assert_eq!(s.text("y.txt").to_string(), "from b\n");
        }
        for d in [&a, &b, &remote] {
            std::fs::remove_dir_all(d).ok();
        }
    }
}
