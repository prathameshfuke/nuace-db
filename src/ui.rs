//! `nuace-db ui`: a local, read-only web view of the history. Std-only HTTP on 127.0.0.1.

use crate::store::{self, container, Delta, Store};
use crate::{fmt_ts, invalid};
use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;

pub const PAGE: &str = include_str!("ui.html");

pub fn serve(root: &Path, port: u16, open: bool) -> io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let url = format!("http://127.0.0.1:{port}/");
    println!("nuace-db ui for {} at {url}  (Ctrl-C to stop)", root.display());
    if open {
        let _ = if cfg!(target_os = "macos") {
            Command::new("open").arg(&url).spawn()
        } else if cfg!(windows) {
            Command::new("cmd").args(["/C", "start", &url]).spawn()
        } else {
            Command::new("xdg-open").arg(&url).spawn()
        };
    }
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        if let Err(e) = handle(root, port, stream) {
            eprintln!("nuace-db ui: {e}");
        }
    }
    Ok(())
}

fn handle(root: &Path, port: u16, mut stream: TcpStream) -> io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let (mut host, mut ours) = (String::new(), false);
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h)? == 0 || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            if k.eq_ignore_ascii_case("host") {
                host = v.trim().to_string();
            }
            ours |= k.eq_ignore_ascii_case("x-nuace");
        }
    }
    // Only answer requests addressed to us: blocks DNS-rebinding pages from reading your prompts.
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return respond(&mut stream, "403 Forbidden", "text/plain", b"forbidden");
    }
    let target = request.split_whitespace().nth(1).unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    // Other websites can send requests to 127.0.0.1 but can't add a custom header without our
    // consent (CORS preflight), so this stops them asking, or swapping your LLM key and URL.
    if path.starts_with("/api/") && !ours {
        return respond(&mut stream, "403 Forbidden", "text/plain", b"forbidden");
    }
    let result = match path {
        "/" => return respond(&mut stream, "200 OK", "text/html; charset=utf-8", PAGE.as_bytes()),
        p => match api(root, p.trim_start_matches('/'), query) {
            Some(r) => r,
            None => return respond(&mut stream, "404 Not Found", "text/plain", b"not found"),
        },
    };
    match result {
        Ok(v) => respond(&mut stream, "200 OK", "application/json", v.to_string().as_bytes()),
        Err(e) => {
            let body = json!({"error": e.to_string()}).to_string();
            respond(&mut stream, "400 Bad Request", "application/json", body.as_bytes())
        }
    }
}

/// One API request, whatever carries it: the HTTP server above or the desktop app's protocol.
/// `path` is relative ("api/state"); `None` means no such route.
pub fn api(root: &Path, path: &str, query: &str) -> Option<io::Result<Value>> {
    let param = |k: &str| {
        query.split('&').filter_map(|kv| kv.split_once('=')).find(|(key, _)| *key == k).map(|(_, v)| decode(v))
    };
    Some(match path {
        "api/state" => state(root),
        "api/file" => file(root, &param("path").unwrap_or_default(), param("at").as_deref()),
        "api/ask" => crate::ask::ask(root, &param("q").unwrap_or_default()).map(|answer| json!({ "answer": answer })),
        // ponytail: the key rides in a query string to this local server only (never logged, no-store).
        "api/key" => crate::ask::save_llm(&param("url").unwrap_or_default(), &param("model").unwrap_or_default(), &param("key").unwrap_or_default())
            .map(|()| json!({ "saved": true })),
        _ => return None,
    })
}

fn respond(stream: &mut TcpStream, status: &str, kind: &str, body: &[u8]) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)
}

/// Percent-decode a query value.
pub fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%' && i + 2 < b.len())
            .then(|| std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()))
            .flatten();
        match (b[i], hex) {
            (_, Some(v)) => {
                out.push(v);
                i += 2;
            }
            (b'+', _) => out.push(b' '),
            (c, _) => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn delta_json(d: &Delta) -> Value {
    json!({"id": d.id, "kind": d.meta.kind, "thread": d.meta.thread, "tool": d.meta.tool,
           "file": d.meta.file, "ts": d.ts, "when": fmt_ts(d.ts.max(0) as u64), "lamport": d.lamport})
}

fn state(root: &Path) -> io::Result<Value> {
    let store = Store::open_read(root)?;
    let deltas: Vec<Value> = store.deltas().iter().filter(|d| d.is_edit()).map(delta_json).collect();
    Ok(json!({
        "repo": root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
        "threads": store.threads(),
        "messages": store.messages(),
        "deltas": deltas,
        "files": store.files(),
        "commits": store.commits(),
    }))
}

/// A file's text at a point in history (or now), each line tagged with the delta that wrote it.
fn file(root: &Path, path: &str, at: Option<&str>) -> io::Result<Value> {
    let store = Store::open_read(root)?;
    if !store.tracked(path) {
        return Err(invalid(&format!("{path} has no recorded history")));
    }
    let past;
    let doc = match at.filter(|a| !a.is_empty()) {
        Some(id) => {
            let d = store.find_delta(id).ok_or_else(|| invalid(&format!("unknown delta {id}")))?;
            past = store.fork_after(&d)?;
            &past
        }
        None => &store.doc,
    };
    let text = doc.get_text(container(path).as_str());
    let content = text.to_string();
    let lines: Vec<Value> = store::lines(&content)
        .iter()
        .zip(store::line_ops(&text))
        .map(|(line, ops)| {
            let d = store.line_owner(&ops);
            json!({"text": line, "delta": d.as_ref().map(|d| d.id.clone()),
                   "kind": d.as_ref().map(|d| d.meta.kind.clone()), "thread": d.as_ref().map(|d| d.meta.thread.clone())})
        })
        .collect();
    Ok(json!({"path": path, "at": at, "lines": lines}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::temp_repo;
    use crate::store::{agent_peer, Meta};

    #[test]
    fn serves_state_and_file_history() {
        assert_eq!(decode("src%2Fa%20b.rs"), "src/a b.rs");
        assert_eq!(decode("100%"), "100%");
        assert_eq!(decode("%é"), "%é");
        let root = temp_repo("ui");
        let s = Store::open(&root).unwrap();
        let meta = Meta { kind: "agent".into(), thread: "t1".into(), file: "a.txt".into(), ..Default::default() };
        s.record("a.txt", "one\n", agent_peer("t1"), &meta).unwrap();
        s.record("a.txt", "one\ntwo\n", agent_peer("t1"), &meta).unwrap();
        s.save().unwrap();
        drop(s);
        let st = state(&root).unwrap();
        let deltas = st["deltas"].as_array().unwrap();
        assert_eq!(deltas.len(), 2);
        let now = file(&root, "a.txt", None).unwrap();
        assert_eq!(now["lines"].as_array().unwrap().len(), 2);
        assert_eq!(now["lines"][1]["kind"], "agent");
        let then = file(&root, "a.txt", deltas[0]["id"].as_str()).unwrap();
        assert_eq!(then["lines"].as_array().unwrap().len(), 1);
        std::fs::remove_dir_all(&root).ok();
    }
}
