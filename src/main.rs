//! nuace-db: version control for the work between commits.
//!
//! Every edit, by a person or an AI agent, becomes a *delta* with a permanent id, stored in a
//! CRDT (Loro) next to your git repo and linked to the conversation that produced it.
//! Git keeps commits; nuace-db keeps everything in between.

use nuace_db::{ask, capture, invalid, mcp, query, rel_path, repo_root, sync, ui};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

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
  nuace-db ask <question>       ask about the history in plain words (uses an LLM)
See
  nuace-db ui [--port N]        open the visual timeline in your browser
Share
  nuace-db sync                 merge history with origin (refs/nuace/db), no server needed
Agents
  nuace-db mcp                  MCP server with why / search / thread / log tools
Settings
  nuace-db config NAME VALUE    save a setting, e.g. nuace-db config SARVAM_API_KEY <key>";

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
        "ask" => out(ask::ask(&root()?, &args[1..].join(" "))?),
        "config" => ask::set(arg(1), arg(2)),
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


/// Where the user ran the command. `git why` is a shell alias, which git runs from the
/// repo root, with GIT_PREFIX set to the subfolder the user was in.
fn user_dir() -> io::Result<PathBuf> {
    Ok(std::env::current_dir()?.join(std::env::var("GIT_PREFIX").unwrap_or_default()))
}

fn rel_arg(root: &Path, path: &str) -> io::Result<String> {
    Ok(rel_path(root, &user_dir()?.join(path)))
}
