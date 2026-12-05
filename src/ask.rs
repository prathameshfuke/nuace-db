//! `ask`: answer a plain-language question about the history with an LLM.
//!
//! The history (sessions, prompts, reasoning, edits, commits) goes to any OpenAI-style chat API.
//! Each user brings their own key: NUACE_LLM_KEY with NUACE_LLM_URL and NUACE_LLM_MODEL, or SARVAM_API_KEY alone.
//! Calls go through the system `curl`, so the binary stays small.

use crate::store::Store;
use crate::{cap, fmt_ts, invalid, other, query};
use serde_json::{json, Value};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{env, fs};

const SARVAM_URL: &str = "https://api.sarvam.ai/v1/chat/completions";
const SARVAM_MODEL: &str = "sarvam-105b";
// ponytail: newest history first, cut at this size; add retrieval when repos outgrow it.
const MAX_CONTEXT: usize = 60_000;

const SYSTEM: &str = "You answer questions about a code repository using its recorded history from nuace-db: \
agent sessions (threads) with the user's prompts and the agent's reasoning, every edit (delta), and git commits. \
Answer only from the history given. When you state a fact, cite the thread id (8 characters) or delta id exactly as written. \
If the history doesn't contain the answer, say so plainly. Be brief: a few sentences or a short list, plain text, no headings.";

const NO_KEY: &str = "ask needs your own LLM API key (nuace-db ships with none).
Using Claude Code, Cursor or Codex? Skip this: run `claude mcp add nuace-db -- nuace-db mcp` and ask your agent instead.
Otherwise, for any OpenAI-style API, set NUACE_LLM_URL, NUACE_LLM_MODEL and NUACE_LLM_KEY with `nuace-db config NAME VALUE`
(a Sarvam key also works alone: nuace-db config SARVAM_API_KEY <key>).";

pub fn ask(root: &Path, question: &str) -> io::Result<String> {
    let question = question.trim();
    if question.is_empty() {
        return Err(invalid("usage: nuace-db ask <question>"));
    }
    let (url, key, model) = provider()?;
    let user = format!("Question: {question}\n\nHistory:\n{}", history(root, question)?);
    complete(&url, &key, &model, &user)
}

/// The history as text, the parts most likely to matter first.
fn history(root: &Path, question: &str) -> io::Result<String> {
    let store = Store::open_read(root)?;
    let mut out = String::new();
    // Lines the question names, as `file:line`.
    for word in question.split_whitespace() {
        let word = word.trim_matches(|c: char| !c.is_alphanumeric() && !"/._-:".contains(c)).trim_end_matches(':');
        let Some((file, n)) = word.rsplit_once(':') else { continue };
        if let (Ok(n), true) = (n.parse::<usize>(), store.tracked(file)) {
            out += &format!("## git why {file}:{n}\n{}\n", query::why(root, file, n)?);
        }
    }
    out += &format!("## Recent edits (newest first)\n{}\n", query::log(root, None, 200)?);
    let commits = store.commits();
    if !commits.is_empty() {
        out += "## Commits (newest first)\n";
        for c in commits.iter().rev() {
            out += &format!("{}  {}  {}\n", &c.sha[..c.sha.len().min(8)], fmt_ts(c.ts), c.subject);
        }
        out += "\n";
    }
    for t in store.threads().iter().rev() {
        out += &format!("## {}\n", query::thread(root, &t.id)?);
        if out.len() > MAX_CONTEXT {
            break;
        }
    }
    Ok(cap(&out, MAX_CONTEXT))
}

fn provider() -> io::Result<(String, String, String)> {
    if let Some(key) = setting("NUACE_LLM_KEY") {
        let need = |k: &str| setting(k).ok_or_else(|| invalid(&format!("NUACE_LLM_KEY is set, so {k} is needed too")));
        return Ok((need("NUACE_LLM_URL")?, key, need("NUACE_LLM_MODEL")?));
    }
    let key = setting("SARVAM_API_KEY").ok_or_else(|| invalid(NO_KEY))?;
    Ok((SARVAM_URL.into(), key, setting("NUACE_LLM_MODEL").unwrap_or_else(|| SARVAM_MODEL.into())))
}

fn complete(url: &str, key: &str, model: &str, user: &str) -> io::Result<String> {
    let body = json!({
        "model": model,
        "messages": [{ "role": "system", "content": SYSTEM }, { "role": "user", "content": user }],
        "max_tokens": 4000, // reasoning models spend part of this thinking
    });
    // Everything goes over stdin as a curl config: the key never shows up in `ps`, nothing touches disk.
    let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let config = format!(
        "url = {}\nheader = {}\nheader = \"content-type: application/json\"\ndata-binary = {}\n",
        quote(url),
        quote(&format!("Authorization: Bearer {key}")),
        quote(&body.to_string())
    );
    let mut child = Command::new("curl")
        .args(["-sS", "--max-time", "180", "-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| other(format!("ask needs curl: {e}")))?;
    child.stdin.take().unwrap().write_all(config.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(other(format!("couldn't reach {url}: {}", String::from_utf8_lossy(&out.stderr).trim())));
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let v: Value = serde_json::from_str(&raw).map_err(|_| other(format!("unexpected reply: {}", cap(&raw, 300))))?;
    if let Some(msg) = v["error"]["message"].as_str().or(v["error"].as_str()) {
        return Err(other(format!("{model}: {msg}")));
    }
    let text = v["choices"][0]["message"]["content"].as_str().ok_or_else(|| other(format!("no answer in: {}", cap(&raw, 300))))?;
    let text = text.rsplit_once("</think>").map_or(text, |(_, after)| after); // models that think inline
    Ok(text.trim().to_string() + "\n")
}

// ---------- settings: environment first, then ~/.config/nuace-db/env ----------

fn config_file() -> Option<PathBuf> {
    let home = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE"))?;
    Some(PathBuf::from(home).join(".config/nuace-db/env"))
}

fn setting(name: &str) -> Option<String> {
    let from_env = env::var(name).ok().filter(|v| !v.trim().is_empty());
    from_env.or_else(|| {
        let text = fs::read_to_string(config_file()?).ok()?;
        text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix('=').map(|v| v.trim().to_string()))
    })
}

/// The timeline's "use your own key" form: an OpenAI-style endpoint, model and key, saved like `config`.
pub fn save_llm(url: &str, model: &str, key: &str) -> io::Result<()> {
    let (url, model, key) = (url.trim(), model.trim(), key.trim());
    let local = ["http://localhost", "http://127.0.0.1"].iter().any(|p| url.starts_with(p)); // e.g. Ollama
    if !(url.starts_with("https://") || local) {
        return Err(invalid("the API URL must start with https:// (or http://localhost for a local model)"));
    }
    if model.is_empty() || key.is_empty() || key.contains(char::is_whitespace) {
        return Err(invalid("fill in the model and the API key"));
    }
    set("NUACE_LLM_URL", url)?;
    set("NUACE_LLM_MODEL", model)?;
    set("NUACE_LLM_KEY", key)
}

/// `nuace-db config NAME VALUE`: save a setting for every repo, readable only by you.
pub fn set(name: &str, value: &str) -> io::Result<()> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') {
        return Err(invalid("usage: nuace-db config NAME VALUE   (e.g. nuace-db config NUACE_LLM_KEY <key>)"));
    }
    let file = config_file().ok_or_else(|| invalid("no home folder"))?;
    fs::create_dir_all(file.parent().unwrap())?;
    let old = fs::read_to_string(&file).unwrap_or_default();
    let mut lines: Vec<String> = old.lines().filter(|l| !l.starts_with(&format!("{name}="))).map(String::from).collect();
    if !value.is_empty() {
        lines.push(format!("{name}={}", value.trim()));
    }
    fs::write(&file, lines.join("\n") + "\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
    }
    println!("Saved {name} in {}", file.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::capture;
    use crate::store::tests::temp_repo;

    #[test]
    fn key_form_rejects_unsafe_or_empty_settings() {
        // Plain http to a remote host would send the key and history in the clear.
        assert!(save_llm("http://evil.example/v1", "m", "k").is_err());
        assert!(save_llm("https://api.openai.com/v1/chat/completions", "m", "").is_err());
        assert!(save_llm("https://api.openai.com/v1/chat/completions", "", "k").is_err());
        assert!(save_llm("ftp://x", "m", "k").is_err());
    }

    #[test]
    fn history_includes_why_for_named_lines_and_the_session() {
        let root = temp_repo("ask");
        let (cwd, file) = (root.to_str().unwrap().to_string(), root.join("auth.rs"));
        fs::write(&file, "fn login() {}\n").unwrap();
        crate::git(&root, &["add", "."]).unwrap();
        crate::git(&root, &["commit", "-qm", "init"]).unwrap();
        crate::capture::init(&root).unwrap();
        let ev = |event: &str, extra: Value| {
            let mut v = json!({ "hook_event_name": event, "session_id": "s1", "cwd": cwd });
            v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            capture(&v.to_string()).unwrap();
        };
        let edit = json!({ "tool_name": "Edit", "tool_input": { "file_path": file } });
        ev("UserPromptSubmit", json!({ "prompt": "Reject expired tokens" }));
        ev("PreToolUse", edit.clone());
        fs::write(&file, "fn login() { check_expiry(); }\n").unwrap();
        ev("PostToolUse", edit);

        let h = history(&root, "why does auth.rs:1 check expiry?").unwrap();
        assert!(h.contains("## git why auth.rs:1"), "{h}");
        assert!(h.contains("Reject expired tokens"), "{h}");
        assert!(h.contains("Recent edits"), "{h}");
        assert!(!history(&root, "nothing named here").unwrap().contains("## git why"));
    }
}
