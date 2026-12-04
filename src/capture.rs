//! Recording: Claude Code hooks, the git post-commit hook, and `init`.
//!
//! PreToolUse saves anything changed by hand as a *human* delta, so PostToolUse can credit the
//! agent with exactly its own edit. Prompts and the agent's stated reasoning become messages in
//! the session's thread.

use crate::store::{agent_peer, Message, Meta, Store};
use crate::{cap, git, invalid, now, other, rel_path, repo_root};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::{fs, io};

const EDIT_TOOLS: &str = "Edit|Write|MultiEdit|NotebookEdit";
const HOOK_CMD: &str = "command -v nuace-db >/dev/null && nuace-db capture || true";
const MAX_TEXT: usize = 100_000;
const MAX_REASON: usize = 8_000;
const AGENT: &str = "claude-code";

pub fn capture(input: &str) -> io::Result<()> {
    let ev: Value = serde_json::from_str(input).map_err(other)?;
    let cwd = PathBuf::from(ev["cwd"].as_str().unwrap_or("."));
    let Ok(root) = repo_root(&cwd) else { return Ok(()) }; // not a git repo
    if !Store::exists(&root) {
        return Ok(()); // `nuace-db init` hasn't been run here
    }
    let session = ev["session_id"].as_str().unwrap_or("unknown");
    let store = Store::open(&root)?;
    match ev["hook_event_name"].as_str().unwrap_or("") {
        "UserPromptSubmit" => {
            let prompt = ev["prompt"].as_str().unwrap_or("");
            store.upsert_thread(session, AGENT, Some(prompt))?;
            let msg = Message { thread: session.into(), role: "user".into(), text: cap(prompt, MAX_TEXT), ts: now() };
            store.add_message(&msg, agent_peer(session))?;
        }
        "PreToolUse" => {
            let Some(file) = edit_target(&root, &cwd, &ev) else { return Ok(()) };
            let human = Meta { kind: "human".into(), ..Default::default() };
            store.sync_file(&file, store.human_peer()?, human)?;
        }
        "PostToolUse" => {
            let Some(file) = edit_target(&root, &cwd, &ev) else { return Ok(()) };
            store.upsert_thread(session, AGENT, None)?;
            if let Some(reason) = ev["transcript_path"].as_str().and_then(last_reason) {
                let reason = cap(&reason, MAX_REASON);
                let known = store
                    .messages()
                    .iter()
                    .rev()
                    .find(|m| m.thread == session && m.role == "assistant")
                    .is_some_and(|m| m.text == reason);
                if !known {
                    let msg = Message { thread: session.into(), role: "assistant".into(), text: reason, ts: now() };
                    store.add_message(&msg, agent_peer(session))?;
                }
            }
            let tool = ev["tool_name"].as_str().unwrap_or("").to_string();
            let meta = Meta { kind: "agent".into(), thread: session.into(), tool, ..Default::default() };
            store.sync_file(&file, agent_peer(session), meta)?;
        }
        _ => return Ok(()),
    }
    store.save()
}

/// The repo-relative file an edit tool touches, unless it's outside the repo or git-ignored.
fn edit_target(root: &Path, cwd: &Path, ev: &Value) -> Option<String> {
    let tool = ev["tool_name"].as_str()?;
    if !EDIT_TOOLS.split('|').any(|t| t == tool) {
        return None;
    }
    let input = &ev["tool_input"];
    let path = input["file_path"].as_str().or_else(|| input["notebook_path"].as_str())?;
    let rel = rel_path(root, &cwd.join(path));
    if rel.is_empty() || rel.starts_with('/') || rel.starts_with("..") || Path::new(&rel).is_absolute() {
        return None;
    }
    // Ignored files (.env, build output) stay private: never recorded.
    if git(root, &["check-ignore", "-q", &rel]).is_ok() {
        return None;
    }
    Some(rel)
}

/// The latest text the assistant wrote before the edit: its stated reasoning.
// ponytail: reads the whole transcript per edit; track a byte offset per session if transcripts get huge.
fn last_reason(transcript: &str) -> Option<String> {
    let data = fs::read_to_string(transcript).ok()?;
    data.lines().rev().find_map(|l| {
        let v: Value = serde_json::from_str(l).ok()?;
        if v["type"] != "assistant" {
            return None;
        }
        let text: Vec<&str> = v["message"]["content"]
            .as_array()?
            .iter()
            .filter(|c| c["type"] == "text")
            .filter_map(|c| c["text"].as_str())
            .collect();
        let text = text.join("\n");
        (!text.trim().is_empty()).then_some(text)
    })
}

/// git post-commit: record hand edits made before the commit, then mark the commit's version.
pub fn commit_hook(root: &Path) -> io::Result<()> {
    if !Store::exists(root) {
        return Ok(());
    }
    let store = Store::open(root)?;
    let human = store.human_peer()?;
    for file in store.files() {
        store.sync_file(&file, human, Meta { kind: "human".into(), ..Default::default() })?;
    }
    let sha = git(root, &["rev-parse", "HEAD"])?;
    let subject = git(root, &["log", "-1", "--format=%s"])?;
    store.mark_commit(sha.trim(), subject.trim(), human)?;
    store.save()
}

pub fn init(root: &Path) -> io::Result<()> {
    Store::open(root)?.save()?; // creates .git/nuace-db/db.loro: this repo now records
    git(root, &["config", "alias.why", "!nuace-db why"])?;

    let hooks = root.join(git(root, &["rev-parse", "--git-path", "hooks"])?.trim()); // honours core.hooksPath
    fs::create_dir_all(&hooks)?;
    let hook = hooks.join("post-commit");
    let mut body = fs::read_to_string(&hook).unwrap_or_else(|_| "#!/bin/sh\n".into());
    if !body.contains("nuace-db commit-hook") {
        body += "\ncommand -v nuace-db >/dev/null && nuace-db commit-hook\n";
        fs::write(&hook, &body)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
    }

    let settings = root.join(".claude/settings.json");
    let mut cfg: Value = match fs::read_to_string(&settings) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| invalid(&format!("{}: {e}", settings.display())))?,
        Err(_) => json!({}),
    };
    if !cfg.is_object() || !(cfg["hooks"].is_null() || cfg["hooks"].is_object()) {
        return Err(invalid(&format!("{} has an unexpected shape", settings.display())));
    }
    for (event, matcher) in [("UserPromptSubmit", None), ("PreToolUse", Some(EDIT_TOOLS)), ("PostToolUse", Some(EDIT_TOOLS))] {
        let list = &mut cfg["hooks"][event];
        if list.is_null() {
            *list = json!([]);
        }
        let arr = list.as_array_mut().ok_or_else(|| invalid(&format!("hooks.{event} is not an array")))?;
        arr.retain(|e| !e.to_string().contains("git-why capture")); // v0.1 hooks
        if !arr.iter().any(|e| e.to_string().contains("nuace-db capture")) {
            let mut entry = json!({ "hooks": [{ "type": "command", "command": HOOK_CMD }] });
            if let Some(m) = matcher {
                entry["matcher"] = json!(m);
            }
            arr.push(entry);
        }
    }
    fs::create_dir_all(settings.parent().unwrap())?;
    fs::write(&settings, serde_json::to_string_pretty(&cfg)? + "\n")?;

    println!("nuace-db is recording in {}", root.display());
    println!("  - Claude Code hooks   .claude/settings.json (commit it so teammates record too)");
    println!("  - post-commit hook    marks each commit's version in the delta history");
    println!("  - git why             `git why <file>:<line>`");
    println!("Start a new agent session, let it edit, then try `git why` or `nuace-db ui`.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query;
    use crate::store::tests::temp_repo;

    fn hook(v: Value) {
        capture(&v.to_string()).unwrap();
    }

    #[test]
    fn records_a_session_and_answers_why() {
        let root = temp_repo("capture");
        fs::write(root.join("auth.rs"), "fn login() {}\n").unwrap();
        git(&root, &["add", "."]).unwrap();
        git(&root, &["commit", "-qm", "init"]).unwrap();
        init(&root).unwrap();

        let transcript = root.join(".git/t.jsonl");
        fs::write(&transcript, r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Reject expired tokens early."}]}}"#).unwrap();
        let file = root.join("auth.rs");
        let edit = |event: &str| {
            json!({"hook_event_name": event, "session_id": "sess-1", "cwd": root, "tool_name": "Edit",
                   "transcript_path": transcript, "tool_input": {"file_path": file}})
        };

        hook(json!({"hook_event_name": "UserPromptSubmit", "session_id": "sess-1", "cwd": root, "prompt": "reject expired tokens"}));
        // a hand edit before the agent runs
        fs::write(&file, "// auth\nfn login() {}\n").unwrap();
        hook(edit("PreToolUse"));
        fs::write(&file, "// auth\nfn login() {\n    if expired() { return Err(401) }\n}\n").unwrap();
        hook(edit("PostToolUse"));

        let out = query::why(&root, "auth.rs", 3).unwrap();
        assert!(out.contains("agent") && out.contains("reject expired tokens") && out.contains("Reject expired tokens early."), "{out}");
        let out = query::why(&root, "auth.rs", 1).unwrap();
        assert!(out.contains("human") && !out.contains("agent"), "{out}");
        let out = query::why(&root, "auth.rs", 2).unwrap();
        assert!(out.contains("base") || out.contains("agent"), "{out}");

        git(&root, &["commit", "-qam", "expired tokens"]).unwrap();
        commit_hook(&root).unwrap();
        let store = Store::open_read(&root).unwrap();
        assert_eq!(store.commits().len(), 1);
        assert_eq!(store.threads()[0].title, "reject expired tokens");
        assert!(query::log(&root, Some("auth.rs"), 10).unwrap().contains("agent"));
        assert!(query::search(&root, "EXPIRED").unwrap().contains("reject expired tokens"));
        fs::remove_dir_all(&root).ok();
    }
}
