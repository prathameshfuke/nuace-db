//! Read-only questions about the history: why, log, threads, thread, search, show.

use crate::store::{self, container, short_id, Delta, Message, Store, Thread};
use crate::{fmt_ts, invalid};
use std::path::Path;
use std::{fs, io};

fn when(ts: i64) -> String {
    fmt_ts(ts.max(0) as u64)
}

pub fn short_thread(id: &str) -> String {
    id.chars().take(8).collect()
}

fn indent(s: &str) -> String {
    let s = s.trim();
    let s = if s.chars().count() > 600 { format!("{}…", s.chars().take(600).collect::<String>()) } else { s.to_string() };
    s.replace('\n', "\n            ")
}

fn title<'a>(threads: &'a [Thread], id: &str) -> &'a str {
    threads.iter().find(|t| t.id == id).map(|t| t.title.as_str()).unwrap_or("")
}

/// The latest message of `role` in a delta's thread at or before the delta.
pub fn context<'a>(messages: &'a [Message], d: &Delta, role: &str) -> Option<&'a Message> {
    messages.iter().filter(|m| m.thread == d.meta.thread && m.role == role && m.ts as i64 <= d.ts).last()
}

/// The deltas that wrote line `n` (1-based) of `file`, newest first, as shown on disk.
pub fn line_deltas(store: &Store, file: &str, n: usize) -> io::Result<Option<Vec<Delta>>> {
    let disk = fs::read_to_string(store.root.join(file))?;
    let disk_lines = store::lines(&disk);
    let line = *disk_lines.get(n.wrapping_sub(1)).ok_or_else(|| invalid("line out of range"))?;
    if !store.tracked(file) {
        return Ok(None);
    }
    let text = store.text(file);
    let content = text.to_string();
    let doc_lines = store::lines(&content);
    // The store can lag the disk (hand edits not recorded yet), so match the line by content.
    let idx = if doc_lines.get(n - 1) == Some(&line) {
        Some(n - 1)
    } else {
        doc_lines
            .iter()
            .enumerate()
            .filter(|(_, l)| !l.trim().is_empty() && l.trim() == line.trim())
            .min_by_key(|(i, _)| i.abs_diff(n - 1))
            .map(|(i, _)| i)
    };
    let Some(idx) = idx else { return Ok(Some(vec![])) };
    let mut deltas: Vec<Delta> = Vec::new();
    for op in store::line_ops(&text).into_iter().nth(idx).unwrap_or_default() {
        if let Some(d) = store.delta_of(op) {
            if !deltas.iter().any(|x| x.id == d.id) {
                deltas.push(d);
            }
        }
    }
    deltas.sort_by_key(|d| std::cmp::Reverse((d.lamport, d.peer)));
    Ok(Some(deltas))
}

pub fn why(root: &Path, file: &str, n: usize) -> io::Result<String> {
    if n == 0 {
        return Err(invalid("lines start at 1"));
    }
    let store = Store::open_read(root)?;
    let disk = fs::read_to_string(root.join(file))?;
    let line = store::lines(&disk).get(n - 1).map(|l| l.trim().to_string()).unwrap_or_default();
    let mut out = format!("{file}:{n}  {line}\n\n");
    let deltas = match line_deltas(&store, file, n)? {
        None => return Ok(out + "  No recorded history for this file yet.\n"),
        Some(d) if d.is_empty() && line.is_empty() => return Ok(out + "  Blank line.\n"),
        Some(d) if d.is_empty() => {
            return Ok(out + "  This line changed by hand after the last recorded edit; it's recorded on the next agent edit or commit.\n")
        }
        Some(d) => d,
    };
    let (threads, messages) = (store.threads(), store.messages());
    for d in &deltas {
        out += &describe(d, &threads, &messages);
    }
    Ok(out)
}

fn describe(d: &Delta, threads: &[Thread], messages: &[Message]) -> String {
    match d.meta.kind.as_str() {
        "agent" => {
            let mut s = format!(
                "  ◆ agent   thread {}  \"{}\"\n    delta   {}  {}  via {}\n",
                short_thread(&d.meta.thread),
                title(threads, &d.meta.thread),
                short_id(&d.id),
                when(d.ts),
                d.meta.tool
            );
            if let Some(p) = context(messages, d, "user") {
                s += &format!("    prompt  {}\n", indent(&p.text));
            }
            if let Some(r) = context(messages, d, "assistant") {
                s += &format!("    reason  {}\n", indent(&r.text));
            }
            s + "\n"
        }
        "human" => format!("  ◇ human   delta {}  {}  edited by hand\n\n", short_id(&d.id), when(d.ts)),
        _ => format!("  ○ base    delta {}  imported from git HEAD\n\n", short_id(&d.id)),
    }
}

pub fn log(root: &Path, file: Option<&str>, limit: usize) -> io::Result<String> {
    let store = Store::open_read(root)?;
    let threads = store.threads();
    let edits: Vec<Delta> =
        store.deltas().into_iter().rev().filter(|d| d.is_edit() && file.is_none_or(|f| d.meta.file == f)).collect();
    if edits.is_empty() {
        return Ok("No recorded edits yet.\n".into());
    }
    let mut out = String::new();
    for d in edits.iter().take(limit) {
        let who = if d.meta.kind == "agent" { format!("\"{}\"", title(&threads, &d.meta.thread)) } else { String::new() };
        out += &format!("{:<14} {}  {:<5}  {:<32} {}\n", short_id(&d.id), when(d.ts), d.meta.kind, d.meta.file, who);
    }
    if edits.len() > limit {
        out += &format!("… {} older deltas\n", edits.len() - limit);
    }
    Ok(out)
}

pub fn threads(root: &Path) -> io::Result<String> {
    let store = Store::open_read(root)?;
    let (threads, messages, deltas) = (store.threads(), store.messages(), store.deltas());
    if threads.is_empty() {
        return Ok("No agent sessions recorded yet.\n".into());
    }
    let mut out = String::new();
    for t in threads.iter().rev() {
        let msgs = messages.iter().filter(|m| m.thread == t.id).count();
        let edits = deltas.iter().filter(|d| d.meta.kind == "agent" && d.meta.thread == t.id).count();
        out += &format!("{}  {}  {:>3} messages {:>3} edits  {}\n", short_thread(&t.id), fmt_ts(t.created), msgs, edits, t.title);
    }
    Ok(out)
}

pub fn find_thread(store: &Store, prefix: &str) -> io::Result<Thread> {
    let hits: Vec<Thread> = store.threads().into_iter().filter(|t| t.id.starts_with(prefix)).collect();
    match hits.len() {
        1 => Ok(hits.into_iter().next().unwrap()),
        0 => Err(invalid(&format!("no thread starting with '{prefix}' (see `nuace-db threads`)"))),
        _ => Err(invalid(&format!("'{prefix}' matches {} threads; use more characters", hits.len()))),
    }
}

pub fn thread(root: &Path, prefix: &str) -> io::Result<String> {
    let store = Store::open_read(root)?;
    let t = find_thread(&store, prefix)?;
    let mut items: Vec<(i64, u8, String)> = Vec::new();
    for m in store.messages().iter().filter(|m| m.thread == t.id) {
        let who = if m.role == "user" { "you  " } else { "agent" };
        items.push((m.ts as i64, 0, format!("{who}   {}", indent(&m.text))));
    }
    for d in store.deltas().iter().filter(|d| d.meta.kind == "agent" && d.meta.thread == t.id) {
        items.push((d.ts, 1, format!("  ✎ {} {}   delta {}", d.meta.tool, d.meta.file, short_id(&d.id))));
    }
    items.sort_by_key(|(ts, order, _)| (*ts, *order));
    let mut out = format!("Thread {}  \"{}\"  ({}, started {})\n\n", short_thread(&t.id), t.title, t.agent, fmt_ts(t.created));
    for (ts, _, line) in items {
        out += &format!("  {}  {line}\n", &when(ts)[11..16]);
    }
    Ok(out)
}

pub fn search(root: &Path, query: &str) -> io::Result<String> {
    let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if terms.is_empty() {
        return Err(invalid("usage: nuace-db search <words>"));
    }
    let store = Store::open_read(root)?;
    let threads = store.threads();
    let mut out = String::new();
    for m in store.messages() {
        let lower = m.text.to_lowercase();
        if !terms.iter().all(|t| lower.contains(t.as_str())) {
            continue;
        }
        let line = m.text.lines().find(|l| l.to_lowercase().contains(terms[0].as_str())).unwrap_or("");
        let snippet: String = line.trim().chars().take(160).collect();
        out += &format!("{}  \"{}\"  {}: {snippet}\n", short_thread(&m.thread), title(&threads, &m.thread), m.role);
    }
    if out.is_empty() {
        out = format!("Nothing matches \"{query}\".\n");
    }
    Ok(out)
}

pub fn show(root: &Path, delta: &str, file: Option<&str>) -> io::Result<String> {
    let store = Store::open_read(root)?;
    let d = store
        .find_delta(delta)
        .ok_or_else(|| invalid(&format!("no single delta matches '{delta}' (see `nuace-db log`)")))?;
    let file = file.unwrap_or(&d.meta.file);
    if file.is_empty() {
        return Err(invalid("this delta isn't a file edit; name a file: nuace-db show <delta> <file>"));
    }
    let past = store.fork_after(&d)?;
    Ok(past.get_text(container(file).as_str()).to_string())
}
