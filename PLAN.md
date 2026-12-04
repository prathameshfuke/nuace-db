# nuace-db build plan

Goal: an open-source, local-first take on the DeltaDB idea (operation-level version control for
humans + AI agents), in Rust, git-compatible, with great visuals. Built from Zed's public
descriptions and CRDT research (Eg-walker / Fugue via Loro). No Zed code is used. Their plugin is AGPL.

## Architecture
- **Store**: one Loro CRDT doc per repo at `.git/nuace-db/db.loro`, guarded by a lock file.
  - `files` map: repo path -> LoroText (full edit history of every touched file)
  - `threads` map: session id -> {agent, title, created}
  - `messages` list: {thread, role, text, ts}
  - `commits` map: git sha -> {frontiers, ts, subject}
- **Delta** = one Loro change. Its commit message is JSON `{kind, thread, tool, file}`.
  kind is `base` (imported from git), `agent`, or `human`. Actor = Loro peer id:
  hash(session) for agents, hash(git email) for humans, a fixed id for base imports.
- **Anchors**: `LoroText::get_cursor(pos)` gives the op id that inserted a char, and
  `doc.get_change(id)` gives its delta. Exact per-character provenance that survives any edit.
- **Capture** (Claude Code hooks): UserPromptSubmit -> message; PreToolUse(Edit|Write|MultiEdit)
  -> diff disk into the doc as a *human* delta; PostToolUse -> diff disk into the doc as an *agent*
  delta, plus the assistant's latest reasoning from the transcript; post-commit -> human sync +
  commit marker.
- **Sync**: the doc snapshot lives on `refs/nuace/db` (blob -> tree -> commit). Fetch the remote
  ref, import it (the CRDT merges automatically), commit with both parents, push. No server.
- **Query**: `git why f:l`, `log`, `threads`, `thread <id>`, `search`, `show <delta> <file>`.
- **MCP server** (`nuace-db mcp`): tools why / search / thread for agents.
- **UI** (`nuace-db ui`): local web app on std TcpListener. Threads sidebar, conversation
  interleaved with deltas, file view tinted by thread, replay slider (time travel), click a
  line to see its conversation.
- **Landing page**: `docs/index.html` (GitHub Pages) + README hero SVG.

## Checklist (update as you go)
- [x] MVP v0.1 (git notes) shipped and pushed
- [x] Engine on Loro (store, deltas, anchors) + tests
- [x] Capture hooks (prompt, pre/post edit, commit) + init
- [x] CLI: why, log, threads, thread, search, show
- [x] Git-native sync via refs/nuace/db
- [x] MCP server
- [x] UI: timeline, replay, provenance
- [x] Landing page + README visuals
- [x] End-to-end check script, release workflow green, released v0.2.2

## Rules
- Commits authored as Prathamesh Phuke (repo-local config). No AI attribution anywhere.
- Push with the prathameshfuke credential (repo-local credential username is set).

## Resume notes (verified against loro 1.20 source)
- `doc.set_change_merge_interval(-1)` is required: the default merges changes within 1000 s into one delta.
- `doc.set_record_timestamp(true)`; `ChangeMeta { id, lamport, timestamp, message, deps, len }`.
- Root container names can't contain `/`: use `doc.get_text(format!("file:{}", path.replace('/', "\u{1f}")))`.
- Provenance: `text.get_cursor(pos, loro::cursor::Side::Middle)?.id` -> op ID -> `doc.get_change(id)`.
- Each delta: `doc.set_peer_id(peer)` -> `text.update(new, UpdateOptions::default())` -> `set_next_commit_message(json)` -> `commit()`.
- Peers: mask to 53 bits (JS-safe). Agent = fnv("agent:"+session); human = fnv("human:"+email+clone-id); base = fnv("base:"+path+blob).
- Enumerate deltas: `doc.travel_change_ancestors(&oplog_frontiers ids, &mut |c| ...)`.
- Time travel: `doc.fork_at(&Frontiers::from_id(ID::new(peer, counter + len - 1)))`.
- Persist: `doc.export(ExportMode::Snapshot)`, `LoroDoc::from_snapshot`; frontiers `encode()/decode()`.
- Values: `use loro::ToJson; value.to_json_value()`. Store threads/messages/commits as JSON strings.
- Next step: write src/store.rs, capture.rs, query.rs, sync.rs, mcp.rs, then ui.rs + ui.html (see Architecture).
