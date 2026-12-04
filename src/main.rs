//! nuace-db: remember why AI agents wrote every line.
//!
//! Agent hooks append prompts and edits to `.git/nuace-db/pending.jsonl`.
//! The post-commit hook moves them onto the commit as a git note (`refs/notes/why`),
//! so the history travels with the repo. `git why <file>:<line>` finds the edit
//! that wrote a line and shows the prompt and reasoning behind it.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const NOTES_REF: &str = "refs/notes/why";
const REMOTE_NOTES_REF: &str = "refs/notes/remotes/origin/why";
const MAX_TEXT: usize = 100_000; // ponytail: huge Writes are truncated; store blobs if that bites
const MAX_REASON: usize = 4_000;
const HOOK_CMD: &str = "command -v nuace-db >/dev/null && nuace-db capture || true";

const USAGE: &str = "nuace-db: remember why AI agents wrote every line.

  nuace-db init                 set up this repo (agent hooks, post-commit hook, `git why`)
  git why <file>:<line>         show the prompt and reasoning behind a line
                                (same as: nuace-db why <file>:<line>)
  nuace-db sync                 share history with your team (git notes on origin)";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Record {
    Prompt { session: String, agent: String, ts: u64, text: String },
    Edit {
        session: String,
        agent: String,
        ts: u64,
        file: String,
        tool: String,
        added: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        reason: String,
    },
}

impl Record {
    fn ts(&self) -> u64 {
        match self {
            Record::Prompt { ts, .. } | Record::Edit { ts, .. } => *ts,
        }
    }
}

type Located = (Option<String>, Record); // (short commit, record); None = not committed yet

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args) {
        eprintln!("nuace-db: {e}");
        std::process::exit(1);
    }
}

fn run(args: &[String]) -> io::Result<()> {
    match args.first().map(String::as_str) {
        Some("init") => init(&repo_root(Path::new("."))?),
        Some("sync") => sync(&repo_root(Path::new("."))?),
        Some("capture") => {
            // Called from agent hooks: never fail the agent's tool call.
            let mut input = String::new();
            let res = io::stdin().read_to_string(&mut input).and_then(|_| capture(&input, now()));
            if let Err(e) = res {
                eprintln!("nuace-db capture: {e}");
            }
            Ok(())
        }
        Some("commit-hook") => commit_hook(&repo_root(Path::new("."))?),
        Some("why") => why(args.get(1).map(String::as_str).unwrap_or("")),
        _ => {
            println!("{USAGE}");
            Ok(())
        }
    }
}

// ---------- capture ----------

fn capture(input: &str, ts: u64) -> io::Result<()> {
    let ev: Value = serde_json::from_str(input).map_err(io::Error::other)?;
    let cwd = PathBuf::from(ev["cwd"].as_str().unwrap_or("."));
    let Ok(root) = repo_root(&cwd) else { return Ok(()) }; // not a git repo: nothing to record
    let session = ev["session_id"].as_str().unwrap_or("").to_string();
    let agent = "claude-code".to_string();
    let rec = match ev["hook_event_name"].as_str().unwrap_or("") {
        "UserPromptSubmit" => Record::Prompt {
            session,
            agent,
            ts,
            text: cap(ev["prompt"].as_str().unwrap_or(""), MAX_TEXT),
        },
        "PostToolUse" => {
            let input = &ev["tool_input"];
            let Some(path) = input["file_path"].as_str() else { return Ok(()) };
            let tool = ev["tool_name"].as_str().unwrap_or("");
            let added = match tool {
                "Write" => input["content"].as_str().unwrap_or("").to_string(),
                "Edit" => input["new_string"].as_str().unwrap_or("").to_string(),
                "MultiEdit" => input["edits"]
                    .as_array()
                    .map(|es| es.iter().filter_map(|e| e["new_string"].as_str()).collect::<Vec<_>>().join("\n"))
                    .unwrap_or_default(),
                _ => return Ok(()),
            };
            Record::Edit {
                session,
                agent,
                ts,
                file: rel_path(&root, &cwd.join(path)),
                tool: tool.to_string(),
                added: cap(&added, MAX_TEXT),
                reason: ev["transcript_path"].as_str().and_then(last_reason).map(|r| cap(&r, MAX_REASON)).unwrap_or_default(),
            }
        }
        _ => return Ok(()),
    };
    let path = pending_path(&root)?;
    fs::create_dir_all(path.parent().unwrap())?;
    let line = serde_json::to_string(&rec)? + "\n";
    OpenOptions::new().create(true).append(true).open(path)?.write_all(line.as_bytes())
}

/// Latest text the assistant wrote before the edit: its stated reasoning.
// ponytail: reads the whole transcript per edit and takes the last assistant text;
// track a byte offset per session if transcripts get large.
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

// ---------- commit ----------

fn commit_hook(root: &Path) -> io::Result<()> {
    let pending = pending_path(root)?;
    let taken = pending.with_extension("committing");
    match fs::rename(&pending, &taken) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    }
    let res = git(root, &["notes", "--ref", NOTES_REF, "append", "-F", &taken.to_string_lossy(), "HEAD"]);
    if let Err(e) = res {
        // put the records back so nothing is lost
        let data = fs::read(&taken)?;
        OpenOptions::new().create(true).append(true).open(&pending)?.write_all(&data)?;
        fs::remove_file(&taken)?;
        return Err(e);
    }
    fs::remove_file(&taken)
}

fn sync(root: &Path) -> io::Result<()> {
    // A missing remote ref (first sync) makes fetch fail; that's fine.
    if git(root, &["fetch", "origin", &format!("+{NOTES_REF}:{REMOTE_NOTES_REF}")]).is_ok() {
        git(root, &["notes", "--ref", NOTES_REF, "merge", "-s", "cat_sort_uniq", REMOTE_NOTES_REF])?;
    }
    git(root, &["push", "origin", NOTES_REF])?;
    println!("nuace-db history synced with origin");
    Ok(())
}

// ---------- query ----------

fn why(target: &str) -> io::Result<()> {
    let usage = || invalid("usage: git why <file>:<line>");
    let (path, n) = target.rsplit_once(':').ok_or_else(usage)?;
    let n: usize = n.parse().map_err(|_| usage())?;
    // `git why` is a shell alias, which git runs from the repo root; GIT_PREFIX is where the user was.
    let cwd = std::env::current_dir()?.join(std::env::var("GIT_PREFIX").unwrap_or_default());
    let root = repo_root(&cwd)?;
    let text = fs::read_to_string(cwd.join(path))?;
    let line = n.checked_sub(1).and_then(|i| text.lines().nth(i)).ok_or_else(|| invalid("line out of range"))?;
    let records = load_records(&root)?;
    match explain(&records, &rel_path(&root, &cwd.join(path)), line) {
        Some(out) => print!("{out}"),
        None => println!("No agent history for this line. Try: git blame -L {n},{n} {path}"),
    }
    Ok(())
}

fn load_records(root: &Path) -> io::Result<Vec<Located>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for notes in [NOTES_REF, REMOTE_NOTES_REF] {
        let list = git(root, &["notes", "--ref", notes, "list"])?;
        let commits: String = list.lines().filter_map(|l| l.split_whitespace().nth(1)).map(|c| format!("{c}\n")).collect();
        if commits.is_empty() {
            continue;
        }
        let notes_arg = format!("--notes={notes}");
        // Newest commits first, so after amend/rebase (which copy notes) the rewritten commit wins.
        // ponytail: two rewrites in the same second tie; filter out unreachable commits if that bites.
        let log = git_in(root, &["log", "--no-walk", "--stdin", &notes_arg, "--format=%x1e%H%n%N"], &commits)?;
        for chunk in log.split('\x1e').skip(1) {
            let (commit, body) = chunk.split_once('\n').unwrap_or((chunk, ""));
            for line in body.lines().filter(|l| seen.insert(l.to_string())) {
                if let Ok(rec) = serde_json::from_str(line) {
                    out.push((Some(commit.chars().take(7).collect()), rec));
                }
            }
        }
    }
    match fs::read_to_string(pending_path(root)?) {
        Ok(s) => out.extend(s.lines().filter_map(|l| serde_json::from_str(l).ok()).map(|r| (None, r))),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        Err(_) => {}
    }
    Ok(out)
}

/// Find the most recent agent edit that wrote `line` and describe it.
// ponytail: matches by line content, so it survives moves but not later rewrites,
// and identical lines resolve to the newest edit. Op-level ids come with the CRDT log.
fn explain(records: &[Located], file: &str, line: &str) -> Option<String> {
    let target = line.trim();
    if target.is_empty() {
        return None;
    }
    let newest = |same_file: bool| {
        records
            .iter()
            .filter(|(_, r)| match r {
                Record::Edit { file: f, added, .. } => (!same_file || f == file) && added.lines().any(|l| l.trim() == target),
                _ => false,
            })
            .max_by_key(|(_, r)| r.ts())
    };
    let (commit, edit) = newest(true).or_else(|| newest(false))?;
    let Record::Edit { session, agent, ts, file: f, tool, reason, .. } = edit else { return None };
    let prompt = records
        .iter()
        .filter_map(|(_, r)| match r {
            Record::Prompt { session: s, ts: t, text, .. } if s == session && t <= ts => Some((*t, text)),
            _ => None,
        })
        .max_by_key(|(t, _)| *t)
        .map(|(_, text)| text.as_str());

    let indent = |s: &str| s.trim().replace('\n', "\n          ");
    let mut out = format!("{file}  {target}\n");
    out += &format!("  agent   {agent} (session {})\n", session.chars().take(8).collect::<String>());
    out += &format!("  when    {}\n", fmt_ts(*ts));
    out += &format!("  commit  {}\n", commit.as_deref().unwrap_or("not committed yet"));
    if f != file {
        out += &format!("  file    written in {f} via {tool}\n");
    }
    if let Some(p) = prompt {
        out += &format!("  prompt  {}\n", indent(p));
    }
    if !reason.is_empty() {
        out += &format!("  reason  {}\n", indent(reason));
    }
    Some(out)
}

// ---------- init ----------

fn init(root: &Path) -> io::Result<()> {
    git(root, &["config", "notes.rewriteRef", NOTES_REF])?; // keep notes across amend/rebase
    git(root, &["config", "alias.why", "!nuace-db why"])?; // `git why <file>:<line>`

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
    for (event, matcher) in [("UserPromptSubmit", None), ("PostToolUse", Some("Edit|Write|MultiEdit"))] {
        let list = &mut cfg["hooks"][event];
        if list.is_null() {
            *list = json!([]);
        }
        let arr = list.as_array_mut().ok_or_else(|| invalid(&format!("hooks.{event} is not an array")))?;
        if !serde_json::to_string(arr)?.contains("nuace-db capture") {
            let mut entry = json!({ "hooks": [{ "type": "command", "command": HOOK_CMD }] });
            if let Some(m) = matcher {
                entry["matcher"] = json!(m);
            }
            arr.push(entry);
        }
    }
    fs::create_dir_all(settings.parent().unwrap())?;
    fs::write(&settings, serde_json::to_string_pretty(&cfg)? + "\n")?;

    println!("nuace-db is set up in {}", root.display());
    println!("  - Claude Code hooks   .claude/settings.json (commit it so teammates capture too)");
    println!("  - post-commit hook    attaches prompts and reasoning to each commit");
    println!("Next: let your agent edit, commit, then run `git why <file>:<line>`.");
    Ok(())
}

// ---------- helpers ----------

fn git(dir: &Path, args: &[&str]) -> io::Result<String> {
    git_in(dir, args, "")
}

fn git_in(dir: &Path, args: &[&str], input: &str) -> io::Result<String> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_owned();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes())); // avoid pipe deadlock
    let out = child.wait_with_output()?;
    let _ = writer.join();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(io::Error::other(format!("git {}: {}", args.join(" "), err.trim())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn repo_root(dir: &Path) -> io::Result<PathBuf> {
    fs::canonicalize(git(dir, &["rev-parse", "--show-toplevel"])?.trim())
}

fn pending_path(root: &Path) -> io::Result<PathBuf> {
    Ok(root.join(git(root, &["rev-parse", "--git-path", "nuace-db/pending.jsonl"])?.trim()))
}

fn rel_path(root: &Path, p: &Path) -> String {
    let abs = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    abs.strip_prefix(root).unwrap_or(&abs).to_string_lossy().replace('\\', "/")
}

fn cap(s: &str, max: usize) -> String {
    let mut i = s.len().min(max);
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    s[..i].to_string()
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.to_string())
}

/// Unix seconds to "YYYY-MM-DD HH:MM UTC" (Howard Hinnant's civil_from_days).
fn fmt_ts(ts: u64) -> String {
    let (z, secs) = ((ts / 86_400) as i64 + 719_468, ts % 86_400);
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", secs / 3600, secs % 3600 / 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_dates() {
        assert_eq!(fmt_ts(0), "1970-01-01 00:00 UTC");
        assert_eq!(fmt_ts(1_700_000_000), "2023-11-14 22:13 UTC");
        assert_eq!(fmt_ts(951_782_400), "2000-02-29 00:00 UTC");
    }

    #[test]
    fn capture_commit_explain_roundtrip() {
        let dir = std::env::temp_dir().join(format!("nuace-db-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]).unwrap();
        git(&dir, &["config", "user.email", "test@example.com"]).unwrap();
        git(&dir, &["config", "user.name", "test"]).unwrap();
        let root = repo_root(&dir).unwrap();
        let file = root.join("greet.rs");

        let ev = |v: Value, ts| capture(&v.to_string(), ts).unwrap();
        ev(json!({"hook_event_name": "UserPromptSubmit", "session_id": "s1", "cwd": root, "prompt": "add a greeting"}), 100);
        fs::write(&file, "fn main() {\n    println!(\"hi\");\n}\n").unwrap();
        ev(json!({"hook_event_name": "PostToolUse", "session_id": "s1", "cwd": root, "tool_name": "Write",
                  "tool_input": {"file_path": file, "content": "fn main() {\n    println!(\"hi\");\n}\n"}}), 101);
        // a non-edit tool is ignored
        ev(json!({"hook_event_name": "PostToolUse", "session_id": "s1", "cwd": root, "tool_name": "Bash", "tool_input": {}}), 102);

        let pending = load_records(&root).unwrap();
        assert_eq!(pending.len(), 2);
        assert!(explain(&pending, "greet.rs", "println!(\"hi\");").unwrap().contains("not committed yet"));

        git(&root, &["add", "."]).unwrap();
        git(&root, &["commit", "-qm", "greet"]).unwrap();
        commit_hook(&root).unwrap();
        assert!(!pending_path(&root).unwrap().exists());

        let recs = load_records(&root).unwrap();
        let out = explain(&recs, "greet.rs", "  println!(\"hi\");").unwrap();
        assert!(out.contains("add a greeting"), "{out}");
        assert!(!out.contains("not committed yet"), "{out}");
        assert!(explain(&recs, "greet.rs", "not a line").is_none());

        fs::remove_dir_all(&dir).ok();
    }
}
