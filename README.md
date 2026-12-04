# nuace-db

**`git blame` tells you who. `git why` tells you why.**

AI agents now write a big share of the code in most repos, and the reasoning behind each line disappears as soon as the chat window closes. `nuace-db` records the prompt and the agent's reasoning for every edit and stores them **in git itself** (as git notes), so the "why" travels with the repo, survives rebases, and works on any git host.

```
$ git why src/auth.rs:42
src/auth.rs  let claims = verify_jwt(&token, &keys)?;
  agent   claude-code (session 3f2a9c1e)
  when    2026-12-05 14:03 UTC
  commit  a1b2c3d
  prompt  login should reject expired tokens instead of just logging them
  reason  I'll verify the JWT before creating the session so expired or
          forged tokens fail fast with a 401.
```

- **No server and no account.** Everything lives in your repo's git data.
- **One small binary.** About 400 KB, written in Rust with two dependencies; it runs only when a hook fires.
- **Invisible to teammates who don't use it.** The repo stays a normal git repo.

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/prathameshfuke/nuace-db/main/install.sh | sh
```

or `cargo install --git https://github.com/prathameshfuke/nuace-db`.

## Set up a repo

```bash
cd your-repo
nuace-db init
```

`init` makes three changes:
- **Claude Code hooks** in `.claude/settings.json`. Commit that file so your teammates' agents record too.
- **A `post-commit` hook.**
- **The `git why` command**, added as a repo-local git alias.

From then on, every prompt and agent edit is recorded, and each commit carries its history as a git note.

## Use

| Command | What it does |
|---|---|
| `git why <file>:<line>` | The prompt, reasoning, agent, and commit behind a line |
| `nuace-db sync` | Fetch, merge and push the team's history (`refs/notes/why`) |

Agents can run `git why` too: tell yours to check it before changing code it didn't write.

## How it works

1. Claude Code hooks (`UserPromptSubmit`, `PostToolUse` on Edit/Write/MultiEdit) pipe events to `nuace-db capture`, which appends them to `.git/nuace-db/pending.jsonl`.
2. On commit, the pending records become a git note on that commit under `refs/notes/why`. `notes.rewriteRef` keeps notes attached through amend and rebase.
3. `git why` finds the newest agent edit that wrote the line and shows the prompt that triggered it.

## Status and roadmap

MVP. Today:
- **Claude Code only.** Codex and Cursor hooks are next.
- **Lines are matched by content.** That survives moves, but not later rewrites.

Next:
- **Operation-level history.** Every edit gets a stable ID, backed by a CRDT log, so history survives any rewrite.
- **Live multi-agent editing.** Several agents work in the same repo at once.
- **MCP server.** Agents ask "why" directly instead of shelling out.

## License

MIT
