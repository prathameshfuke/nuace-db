<div align="center">

<img src="docs/logo.svg" width="96" alt="nuace-db logo: two commits joined by coloured stitches">

# nuace-db

**`git blame` tells you who. `git why` tells you why.**

Version control for the work between commits: every edit an AI agent or a person makes,
with the prompt and reasoning behind it, kept inside your git repo.

[Website](https://prathameshfuke.github.io/nuace-db/) ·
[Install](#install) ·
[How it works](#how-it-works) ·
[Architecture](https://prathameshfuke.github.io/nuace-db/diagrams/architecture.html)

[![release](https://img.shields.io/github/v/release/prathameshfuke/nuace-db?color=5e93cf&label=release)](https://github.com/prathameshfuke/nuace-db/releases/latest)
[![build](https://img.shields.io/github/actions/workflow/status/prathameshfuke/nuace-db/release.yml?label=build)](https://github.com/prathameshfuke/nuace-db/actions)
[![license](https://img.shields.io/badge/license-MIT-d6a531)](LICENSE)

</div>

<br>

![The nuace-db timeline: each line of a file is coloured by the agent session that wrote it, and clicking a line shows the prompt and the agent's reasoning](docs/hero.svg)

## Why

AI agents now write a large share of the code in most repos. The reasoning behind each line lives in a chat window, and it's gone as soon as the window closes. Six months later, nobody knows why a check exists, which prompt produced it, or whether a person changed it afterwards.

nuace-db records that history as it happens:

- **Every edit is a delta** with a permanent ID: agent edits, and the hand edits in between.
- **Every delta links to its conversation**: the prompt, the agent's reasoning and the tool it used.
- **Lines keep their history** when code moves, because each character remembers the delta that wrote it.
- **It lives in git.** One file inside `.git`, shared through your normal remote. No server, no account.

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/prathameshfuke/nuace-db/main/install.sh | sh
```

Prebuilt for macOS, Linux and Windows on the [releases page](https://github.com/prathameshfuke/nuace-db/releases/latest). Or build it yourself:

```bash
cargo install --git https://github.com/prathameshfuke/nuace-db
```

The binary is about 2 MB and runs only when a hook fires.

## Quick start

```bash
cd your-repo
nuace-db init        # start recording in this repo
```

Start a Claude Code session and let it edit something. Then ask about any line:

```
$ git why src/auth.ts:11
src/auth.ts:11  throw new HttpError(401, "session expired, sign in again");

  ◇ human   delta d30d67.0  2026-12-04 20:28 UTC  edited by hand

  ◆ agent   thread 7c1e4a20  "Login should reject expired tokens instead of letting them through"
    delta   11072c.3  2026-12-04 20:28 UTC  via Edit
    prompt  Login should reject expired tokens instead of letting them through
    reason  I'll check the token's expiry before looking up the user, and return 401 so the client knows to refresh.
```

Or open the visual timeline:

```bash
nuace-db ui
```

`init` makes three changes, all inside the repo:

| Change | Where | Why |
|---|---|---|
| Claude Code hooks | `.claude/settings.json` | Records prompts and edits. Commit it so teammates record too. |
| A post-commit hook | `.git/hooks/post-commit` | Records hand edits and marks each commit. |
| The `git why` command | repo-local git alias | So `git why` works like any git command. |

## Commands

| Command | What it does |
|---|---|
| `git why <file>:<line>` | Every edit behind a line, newest first, with the prompt and reasoning |
| `nuace-db log [file]` | Every recorded delta, newest first |
| `nuace-db threads` | Agent sessions recorded in this repo |
| `nuace-db thread <id>` | One session: prompts, reasoning and edits in order |
| `nuace-db search <words>` | Search every conversation |
| `nuace-db show <delta> [file]` | A file exactly as it was right after a delta |
| `nuace-db ui` | The visual timeline in your browser |
| `nuace-db sync` | Share history through `origin`, on `refs/nuace/db` |
| `nuace-db mcp` | An MCP server, so agents can ask why before changing code |

### The visual timeline

`nuace-db ui` opens a local page with the repo's whole history:

- **Every line is coloured by the session that wrote most of it.** Click a line to see the prompt, the reasoning and when it happened.
- **Replay** a file edit by edit with the play button or the arrow keys.
- **Live:** new edits appear while an agent works, without reloading.
- **Search** across every conversation in the repo.

It listens on `127.0.0.1` only and rejects requests addressed to any other host.

### Give your agents memory of why

```bash
claude mcp add nuace-db -- nuace-db mcp
```

The MCP server offers `why`, `search`, `thread` and `log`, so an agent can check why a line exists before it rewrites it.

### Share with your team

```bash
nuace-db sync
```

`sync` fetches `refs/nuace/db` from `origin`, merges it into your local history and pushes the result. Histories from different people merge without conflicts because the store is a CRDT. Any git host works; there's nothing to configure.

## How it works

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/architecture-dark.png">
  <img alt="Architecture: the developer prompts Claude Code; its hooks send events to Capture, which writes deltas into the Delta store inside .git. A post-commit hook marks commits. Queries, the timeline server and the MCP server read the store; Sync merges it with refs/nuace/db on the git remote." src="docs/architecture-light.png">
</picture>

<sub>[Open the interactive diagram](https://prathameshfuke.github.io/nuace-db/diagrams/architecture.html), where every box links to the code it describes.</sub>

1. **Capture.** Claude Code hooks pipe each prompt and edit to `nuace-db capture`. Before an edit, hand changes since the last record become a human delta. After it, the agent's change is recorded with the session's latest reasoning from the transcript.
2. **Store.** Each file is a text in a [Loro](https://github.com/loro-dev/loro) CRDT document at `.git/nuace-db/db.loro`, saved atomically. Every insert has a permanent ID, so a character keeps pointing at the delta that wrote it wherever the code moves.
3. **Commit.** The post-commit hook records any remaining hand edits and marks which version the commit captured. Commits are marks in the history, not boundaries, so rebase and amend never lose a delta.
4. **Ask.** `git why` collects the IDs of a line's characters and maps them to their deltas, threads and messages.
5. **Share.** `sync` stores the document as a git tree on `refs/nuace/db` and merges incoming snapshots.

### One edit's journey

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/edit-journey-dark.png">
  <img alt="Sequence: a prompt is recorded on UserPromptSubmit; before an edit, hand edits are recorded as a human delta; after the edit, nuace-db reads the new text and records an agent delta with its reasoning; a commit is marked; git why maps a line's op IDs back to deltas, prompts and reasons." src="docs/edit-journey-light.png">
</picture>

<sub>[Open the interactive diagram](https://prathameshfuke.github.io/nuace-db/diagrams/edit-journey.html).</sub>

## Privacy

- **Nothing leaves your machine** unless you run `nuace-db sync`, and then it goes only to your own git remote.
- **Ignored files are never recorded.** Anything your `.gitignore` excludes, such as `.env`, is skipped.
- **Long messages are capped** so a huge transcript can't bloat the store.

## FAQ

**Does it slow my agent down?** Each hook runs a 2 MB binary that records the change and exits; it never blocks the agent's tool call, even if something fails.

**What if a teammate doesn't use it?** Their repo stays a normal git repo. History they make by hand appears as human deltas the next time someone with nuace-db records or commits.

**Which agents are supported?** Claude Code today. Codex and Cursor hooks are next; the store and queries don't depend on the agent.

**Why not git notes?** Notes attach to commits, but most of an agent's work happens between commits, and notes don't follow a line when code moves. nuace-db's first version used notes; deltas replaced them for exactly these reasons.

## Development

```bash
cargo test                                # unit tests
cargo build --release
bash scripts/e2e.sh target/release/nuace-db   # end-to-end: three sessions, a hand edit, commits, MCP, sync
```

CI runs the tests on macOS, Linux and Windows, and the end-to-end script on Linux, for every pull request and release.

## Inspiration

Zed's DeltaDB showed what version control for agent-written code could look like. nuace-db is an independent, open-source take on that idea that works with any editor and any git host.

## License

MIT
