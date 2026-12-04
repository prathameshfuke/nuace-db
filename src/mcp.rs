//! MCP server over stdio, so agents can ask the history directly.

use crate::query;
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::Path;

const INSTRUCTIONS: &str = "nuace-db records every edit in this repo with the conversation that \
produced it. Before changing code you didn't write, call `why` on the lines you're about to change \
to see the original prompt and reasoning. Use `search` to find past decisions and `thread` to read \
a past session.";

pub fn serve(root: &Path) -> io::Result<()> {
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<Value>(&line) {
            Ok(req) => handle(root, &req),
            Err(e) => Some(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": e.to_string()}})),
        };
        if let Some(r) = resp {
            writeln!(out, "{r}")?;
            out.flush()?;
        }
    }
    Ok(())
}

fn handle(root: &Path, req: &Value) -> Option<Value> {
    let id = req.get("id")?.clone(); // notifications get no reply
    let params = &req["params"];
    let result = match req["method"].as_str().unwrap_or("") {
        "initialize" => Ok(json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "nuace-db", "version": env!("CARGO_PKG_VERSION")},
            "instructions": INSTRUCTIONS,
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => Ok(call(root, params["name"].as_str().unwrap_or(""), &params["arguments"])),
        m => Err(json!({"code": -32601, "message": format!("method not found: {m}")})),
    };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e}),
    })
}

fn tools() -> Value {
    json!([
        {"name": "why", "description": "Who wrote a line, in which conversation, with the prompt and reasoning behind it.",
         "inputSchema": {"type": "object", "properties": {
            "file": {"type": "string", "description": "Path relative to the repo root"},
            "line": {"type": "integer", "description": "1-based line number"}}, "required": ["file", "line"]}},
        {"name": "search", "description": "Search every recorded conversation (prompts and agent reasoning).",
         "inputSchema": {"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}},
        {"name": "thread", "description": "Read one recorded agent session: prompts, reasoning and edits in order.",
         "inputSchema": {"type": "object", "properties": {"id": {"type": "string", "description": "Thread id or prefix"}}, "required": ["id"]}},
        {"name": "log", "description": "Recent edits (deltas), optionally for one file.",
         "inputSchema": {"type": "object", "properties": {"file": {"type": "string"}, "limit": {"type": "integer"}}}}
    ])
}

fn call(root: &Path, name: &str, a: &Value) -> Value {
    let s = |k: &str| a[k].as_str().unwrap_or("");
    let res = match name {
        "why" => query::why(root, s("file"), a["line"].as_u64().unwrap_or(0) as usize),
        "search" => query::search(root, s("query")),
        "thread" => query::thread(root, s("id")),
        "log" => query::log(root, a["file"].as_str(), a["limit"].as_u64().unwrap_or(30) as usize),
        _ => Err(io::Error::other(format!("unknown tool: {name}"))),
    };
    match res {
        Ok(text) => json!({"content": [{"type": "text", "text": text}]}),
        Err(e) => json!({"content": [{"type": "text", "text": e.to_string()}], "isError": true}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaks_mcp() {
        let root = Path::new(".");
        assert!(handle(root, &json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).is_none());
        let init = handle(root, &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}})).unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "nuace-db");
        let list = handle(root, &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})).unwrap();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 4);
        let bad = handle(root, &json!({"jsonrpc": "2.0", "id": 3, "method": "nope"})).unwrap();
        assert_eq!(bad["error"]["code"], -32601);
    }
}
