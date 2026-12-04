# nuace-db

**`git blame` tells you who. `git why` tells you why.**

AI agents now write a big share of the code in most repos, and the reasoning behind each line disappears as soon as the chat window closes. nuace-db is version control for the work between commits: every edit an agent or a person makes becomes a delta with a permanent ID, linked to the prompt and reasoning that produced it, and stored inside your git repo.

![nuace-db: each line of a file is coloured by the agent session that wrote it, and clicking a line shows the prompt and the agent's reasoning](docs/hero.svg)

```
$ git why src/auth.ts:11
src/auth.ts:11  throw new HttpError(401, "session expired, sign in again");

  ◇ human   delta d30d67.0  2026-12-04 20:28 UTC  edited by hand

  ◆ agent   thread 7c1e4a20  "Login should reject expired tokens instead of letting them through"
    delta   11072c.3  2026-12-04 20:28 UTC  via Edit
    prompt  Login should reject expired tokens instead of letting them through
    reason  I'll check the token's expiry before looking up the user, and return 401 so the client knows to refresh.
```

- **No server and no account.** History is one file inside `.git`, shared through your normal remote.
- **Survives rebase, amend and squash.** Deltas are tracked by stable ID, not by commit.
- **One 2 MB binary**, written in Rust. It runs only when a hook fires.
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
- **A `post-commit` hook**, which links each commit to the deltas it contains.
- **The `git why` command**, added as a repo-local git alias.

From then on, every prompt, every agent edit and every hand edit in between is recorded.

## Use

| Command | What it does |
|---|---|
| `git why <file>:<line>` | Every edit behind a line, newest first, with the prompt and reasoning |
| `nuace-db log [file]` | Every recorded delta, newest first |
| `nuace-db threads` | Agent sessions recorded in this repo |
| `nuace-db thread <id>` | One session: prompts, reasoning and edits in order |
| `nuace-db search <words>` | Search every conversation |
| `nuace-db show <delta> [file]` | A file exactly as it was right after a delta |
| `nuace-db ui` | The visual timeline in your browser |
| `nuace-db sync` | Merge history with `origin`, on `refs/nuace/db` |
| `nuace-db mcp` | An MCP server, so agents can ask why before changing code |

### The visual timeline

`nuace-db ui` opens a local page with the whole history of the repo:
- **Every line is coloured by the session that wrote most of it.** Click a line to see the prompt, the agent's reasoning and when it happened.
- **Replay.** Press play, or step with the arrow keys, to watch a file being written edit by edit, agents and people alike.
- **Search** across every conversation recorded in the repo.

It runs on `127.0.0.1` only and needs no internet connection.

### Give your agent memory of why

```bash
claude mcp add nuace-db -- nuace-db mcp
```

The MCP server offers `why`, `search`, `thread` and `log` tools, so an agent can check why a line exists before it changes it.

### Share with your team

```bash
nuace-db sync
```

`sync` fetches `refs/nuace/db` from `origin`, merges it with your local history and pushes it back. Histories from different people merge without conflicts because the store is a CRDT. Git hosts treat the ref like any other, so there's nothing to set up.

## How it works

![Agent session, then capture hooks, then the .git/nuace-db store, then refs/nuace/db on your remote, then git why, log, search, the UI and MCP](docs/how.svg)

1. **Capture.** Claude Code hooks pipe each prompt and edit to `nuace-db capture`. Before an edit, any hand changes to the file are recorded as a human delta; after it, the agent's change is recorded with the session's latest reasoning from the transcript.
2. **Store.** Each file is a text in a [Loro](https://github.com/loro-dev/loro) CRDT document at `.git/nuace-db/db.loro`. Every insert has a permanent ID, so a character keeps pointing at the delta that wrote it, wherever the code moves.
3. **Ask.** `git why` collects the IDs of a line's characters and maps them to their deltas, threads and messages.
4. **Travel.** Any delta can be checked out as a past version of the file, which is how `show` and the UI's replay work.
5. **Share.** `sync` stores a snapshot of the document in a git tree on `refs/nuace/db` and merges incoming snapshots.

Files your `.gitignore` excludes are never recorded, so secrets in `.env` stay out.

## Status

- **Claude Code** is supported today. Codex and Cursor hooks are next.
- `scripts/e2e.sh` drives the real binary through three agent sessions, a hand edit, two commits and a sync to a second clone. CI runs it on every pull request.

## Inspiration

Zed's DeltaDB showed what version control for agent-written code could look like. nuace-db is an independent, open-source take on the idea that works with any editor and any git host.

## License

MIT
