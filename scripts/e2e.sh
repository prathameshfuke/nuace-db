#!/usr/bin/env bash
# End-to-end check: drives the real nuace-db binary exactly the way Claude Code and git do,
# then checks every command. Leaves a demo repo behind for `nuace-db ui`.
#   bash scripts/e2e.sh [path/to/nuace-db]     (prints the demo repo path last)
set -euo pipefail

BIN="$(cd "$(dirname "${1:-target/release/nuace-db}")" && pwd)/$(basename "${1:-target/release/nuace-db}")"
[ -x "$BIN" ] || { echo "build first: cargo build --release" >&2; exit 1; }
WORK="$(mktemp -d)"
DEMO="$WORK/payments-api"
REMOTE="$WORK/remote.git"
mkdir -p "$WORK/bin" && cp "$BIN" "$WORK/bin/nuace-db"   # a clean bin dir: no stale build outputs on PATH
export PATH="$WORK/bin:$PATH"
fail() { echo "FAIL: $*" >&2; exit 1; }
expect() { grep -qF -- "$2" <<<"$1" || fail "expected '$2' in: $1"; }

git init -q --bare "$REMOTE"
git init -q "$DEMO" && cd "$DEMO"
git config user.email dev@example.com && git config user.name Dev
git remote add origin "$REMOTE"
mkdir -p src
cat > src/auth.ts <<'EOF'
export function login(user: string, password: string) {
  return db.users.find(user, password);
}
EOF
printf 'node_modules\n.env\n' > .gitignore
git add -A && git commit -qm "Initial login"
nuace-db init >/dev/null

# --- helpers that send the same JSON Claude Code sends to its hooks ---
hook() { printf '%s' "$1" | nuace-db capture; }
prompt() { hook "{\"hook_event_name\":\"UserPromptSubmit\",\"session_id\":\"$1\",\"cwd\":\"$DEMO\",\"prompt\":$(jq -Rs . <<<"$2")}"; }
say() { printf '%s\n' "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":$(jq -Rs . <<<"$2")}]}}" >> "$WORK/$1.jsonl"; }
edit() { # session tool file  (content comes from stdin)
  local ev="{\"session_id\":\"$1\",\"cwd\":\"$DEMO\",\"tool_name\":\"$2\",\"transcript_path\":\"$WORK/$1.jsonl\",\"tool_input\":{\"file_path\":\"$DEMO/$3\"}}"
  hook "$(jq -c '. + {hook_event_name:"PreToolUse"}' <<<"$ev")"
  mkdir -p "$(dirname "$3")" && cat > "$3"
  hook "$(jq -c '. + {hook_event_name:"PostToolUse"}' <<<"$ev")"
}

S1=7c1e4a20-auth-session S2=b93f0d11-rate-session S3=e4d2a9c7-audit-session

prompt $S1 "Login should reject expired tokens instead of letting them through"
say $S1 "I'll check the token's expiry before looking up the user, and return 401 so the client knows to refresh."
edit $S1 Edit src/auth.ts <<'EOF'
export function login(user: string, password: string, token: Token) {
  if (token.expiresAt < Date.now()) {
    throw new HttpError(401, "token expired");
  }
  return db.users.find(user, password);
}
EOF

# a teammate tweaks the file by hand between agent edits
sed -i.bak 's/token expired/session expired, sign in again/' src/auth.ts && rm src/auth.ts.bak

prompt $S2 "Add rate limiting to login, 5 attempts per minute per IP"
say $S2 "A sliding window per IP keeps this simple; I'll keep counters in memory and reset them every minute."
edit $S2 Write src/rate_limit.ts <<'EOF'
const WINDOW_MS = 60_000;
const MAX_ATTEMPTS = 5;
const attempts = new Map<string, number[]>();

export function allow(ip: string, now = Date.now()): boolean {
  const recent = (attempts.get(ip) ?? []).filter((t) => now - t < WINDOW_MS);
  recent.push(now);
  attempts.set(ip, recent);
  return recent.length <= MAX_ATTEMPTS;
}
EOF
say $S2 "Now I'll call the limiter at the top of login so blocked IPs never reach the database."
edit $S2 Edit src/auth.ts <<'EOF'
import { allow } from "./rate_limit";

export function login(user: string, password: string, token: Token, ip: string) {
  if (!allow(ip)) {
    throw new HttpError(429, "too many attempts");
  }
  if (token.expiresAt < Date.now()) {
    throw new HttpError(401, "session expired, sign in again");
  }
  return db.users.find(user, password);
}
EOF
git add -A && git commit -qm "Expired tokens and rate limiting"

prompt $S3 "Log every failed login so security can audit them"
say $S3 "I'll write one audit line per failure with the reason, but never the password."
edit $S3 Edit src/auth.ts <<'EOF'
import { allow } from "./rate_limit";
import { audit } from "./audit";

export function login(user: string, password: string, token: Token, ip: string) {
  if (!allow(ip)) {
    audit("login.blocked", { user, ip });
    throw new HttpError(429, "too many attempts");
  }
  if (token.expiresAt < Date.now()) {
    audit("login.expired", { user, ip });
    throw new HttpError(401, "session expired, sign in again");
  }
  return db.users.find(user, password);
}
EOF
edit $S3 Write .env <<'EOF'
SECRET=never-recorded
EOF
git add -A && git commit -qm "Audit failed logins"

# --- checks ---
out=$(git why src/auth.ts:9)                    # the expiry check: written by session 1
expect "$out" "Login should reject expired tokens"
expect "$out" "return 401 so the client knows to refresh"
out=$(git why src/auth.ts:11)                   # the 401 message a human reworded
expect "$out" "human"
out=$(git why src/auth.ts:6)                    # audit line: session 3
expect "$out" "Log every failed login"
out=$(cd src && git why auth.ts:7)              # from a subfolder, through the git alias
expect "$out" "too many attempts" ; expect "$out" "Add rate limiting"
expect "$(nuace-db threads)" "Add rate limiting to login"
expect "$(nuace-db log src/rate_limit.ts)" "agent"
expect "$(nuace-db search password)" "never the password"
first=$(nuace-db log src/auth.ts | tail -1 | awk '{print $1}')
expect "$(nuace-db show "$first")" "return db.users.find(user, password);"
expect "$(nuace-db thread b93f)" "rate_limit.ts"
if nuace-db log | grep -qF ".env"; then fail "git-ignored .env was recorded"; fi
mcp=$(printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"why","arguments":{"file":"src/rate_limit.ts","line":2}}}' | nuace-db mcp)
expect "$mcp" "5 attempts per minute"

# --- sync to a second clone through the git remote ---
nuace-db sync >/dev/null
git push -q origin HEAD
CLONE="$WORK/clone"
git clone -q "$REMOTE" "$CLONE" && cd "$CLONE"
git config user.email teammate@example.com
nuace-db init >/dev/null
nuace-db sync >/dev/null
expect "$(git why src/auth.ts:9)" "Login should reject expired tokens"
cd "$DEMO"

echo "e2e: all checks passed"
echo "$DEMO"
