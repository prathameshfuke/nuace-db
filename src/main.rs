//! nuace-db: version control for the work between commits.
//!
//! Every edit, by a person or an AI agent, becomes a *delta* with a permanent id, stored in a
//! CRDT (Loro) next to your git repo and linked to the conversation that produced it.
//! Git keeps commits; nuace-db keeps everything in between.

mod capture;
mod mcp;
mod query;
mod store;
mod sync;
mod ui;

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};
use std::fs;

const USAGE: &str = "nuace-db: version control for the work between commits.

Setup
  nuace-db init                 start recording agent sessions and edits in this repo
Ask
  git why <file>:<line>         who wrote a line, in which conversation, and why
  nuace-db log [file]           every recorded delta, newest first
  nuace-db threads              agent sessions recorded in this repo
  nuace-db thread <id>          one session: prompts, reasoning and edits in order
  nuace-db search <words>       search every conversation
  nuace-db show <delta> [file]  a file exactly as it was right after a delta
See
  nuace-db ui [--port N]        open the visual timeline in your browser
Share
  nuace-db sync                 merge history with origin (refs/nuace/db), no server needed
Agents
  nuace-db mcp                  MCP server with why / search / thread / log tools";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args) {
        eprintln!("nuace-db: {e}");
        std::process::exit(1);
    }
}

fn run(args: &[String]) -> io::Result<()> {
    let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    let root = || repo_root(&user_dir()?);
    let out = |s: String| -> io::Result<()> {
        print!("{s}");
        Ok(())
    };
    let opt_file = |r: &Path, i: usize| -> io::Result<Option<String>> {
        if arg(i).is_empty() { Ok(None) } else { rel_arg(r, arg(i)).map(Some) }
    };
    match arg(0) {
        "init" => capture::init(&root()?),
        "capture" => {
            // Called from agent hooks: never fail the agent's tool call.
            let mut input = String::new();
            if let Err(e) = io::stdin().read_to_string(&mut input).and_then(|_| capture::capture(&input)) {
                eprintln!("nuace-db capture: {e}");
            }
            Ok(())
        }
        "commit-hook" => capture::commit_hook(&repo_root(Path::new("."))?),
        "why" => {
            let r = root()?;
            let (path, n) = arg(1).rsplit_once(':').ok_or_else(|| invalid("usage: git why <file>:<line>"))?;
            let n: usize = n.parse().map_err(|_| invalid("usage: git why <file>:<line>"))?;
            out(query::why(&r, &rel_arg(&r, path)?, n)?)
        }
        "log" => {
            let r = root()?;
            out(query::log(&r, opt_file(&r, 1)?.as_deref(), 100)?)
        }
        "threads" => out(query::threads(&root()?)?),
        "thread" => out(query::thread(&root()?, arg(1))?),
        "search" => out(query::search(&root()?, &args[1..].join(" "))?),
        "show" => {
            let r = root()?;
            out(query::show(&r, arg(1), opt_file(&r, 2)?.as_deref())?)
        }
        "sync" => sync::sync(&root()?),
        "ui" => {
            let port = match arg(1) {
                "--port" => arg(2).parse().map_err(|_| invalid("--port needs a number"))?,
                _ => 7420,
            };
            ui::serve(&root()?, port, !args.iter().any(|a| a == "--no-open"))
        }
        "mcp" => mcp::serve(&root()?),
        "version" | "--version" | "-V" => out(format!("nuace-db {}\n", env!("CARGO_PKG_VERSION"))),
        _ => out(format!("{USAGE}\n")),
    }
}

// ---------- shared helpers ----------

/// Where the user ran the command. `git why` is a shell alias, which git runs from the
/// repo root, with GIT_PREFIX set to the subfolder the user was in.
fn user_dir() -> io::Result<PathBuf> {
    Ok(std::env::current_dir()?.join(std::env::var("GIT_PREFIX").unwrap_or_default()))
}

fn rel_arg(root: &Path, path: &str) -> io::Result<String> {
    Ok(rel_path(root, &user_dir()?.join(path)))
}

pub fn git(dir: &Path, args: &[&str]) -> io::Result<String> {
    git_bytes(dir, args, &[]).map(|b| String::from_utf8_lossy(&b).into_owned())
}

pub fn git_in(dir: &Path, args: &[&str], input: &str) -> io::Result<String> {
    git_bytes(dir, args, input.as_bytes()).map(|b| String::from_utf8_lossy(&b).into_owned())
}

pub fn git_bytes(dir: &Path, args: &[&str], input: &[u8]) -> io::Result<Vec<u8>> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input)); // avoid pipe deadlock
    let out = child.wait_with_output()?;
    let _ = writer.join();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(io::Error::other(format!("git {}: {}", args.join(" "), err.trim())));
    }
    Ok(out.stdout)
}

/// `fs::canonicalize` without Windows' `\\?\` prefix, which git can't read.
pub fn canon(p: impl AsRef<Path>) -> io::Result<PathBuf> {
    let p = fs::canonicalize(p)?;
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(s) if !s.starts_with("UNC\\") => Ok(PathBuf::from(s)),
        _ => Ok(p),
    }
}

pub fn repo_root(dir: &Path) -> io::Result<PathBuf> {
    canon(git(dir, &["rev-parse", "--show-toplevel"])?.trim())
}

/// `p` relative to `root`, with '/' separators. Works for files that don't exist yet.
pub fn rel_path(root: &Path, p: &Path) -> String {
    let abs = canon(p)
        .or_else(|_| {
            let parent = p.parent().ok_or_else(|| io::Error::other("no parent"))?;
            Ok::<_, io::Error>(canon(parent)?.join(p.file_name().unwrap_or_default()))
        })
        .unwrap_or_else(|_| p.to_path_buf());
    abs.strip_prefix(root).unwrap_or(&abs).to_string_lossy().replace('\\', "/")
}

/// FNV-1a: a hash that stays the same across Rust versions and machines.
pub fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

pub fn cap(s: &str, max: usize) -> String {
    let mut i = s.len().min(max);
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    s[..i].to_string()
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.to_string())
}

pub fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

/// Unix seconds to "YYYY-MM-DD HH:MM UTC" (Howard Hinnant's civil_from_days).
pub fn fmt_ts(ts: u64) -> String {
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
}
