//! nuace-db: version control for the work between commits.
//!
//! Every edit, by a person or an AI agent, becomes a *delta* with a permanent id, stored in a
//! CRDT (Loro) next to your git repo and linked to the conversation that produced it.
//! Git keeps commits; nuace-db keeps everything in between.

pub mod ask;
pub mod capture;
pub mod mcp;
pub mod query;
pub mod store;
pub mod sync;
pub mod ui;

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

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
