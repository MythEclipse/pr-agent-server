#!/usr/bin/env bash
# Install a Hermes Agent runtime the pr-agent user can actually read.
#
# WHY THIS EXISTS
#
# The worker runs the AI-fix turn in-process through `hermes-driver.py`, which
# imports `run_agent.AIAgent` from a Hermes checkout. It needs an install whose
# `run_agent.py` and site-packages are readable by `pr-agent` — and the
# developer's install is not:
#
#   /home/code/.hermes          drwx------   (mode 700 — not even traversable)
#   /home/code/.hermes/hermes-agent/.venv/bin/python   mode 700
#
# So `pr-agent` gets EACCES on the interpreter before any Python runs, which
# surfaces as `[INFRA] No Python interpreter for the Hermes install at …` — a
# message that names the install, not the permission that is the real cause.
#
# WHAT IT DOES, AND WHY EACH STEP
#
#   1. Copy the checkout to /opt/hermes/hermes-agent WITHOUT node_modules, .git,
#      tests, apps or optional-skills. Those are 1.0G of the 1.4G install and the
#      agent's `terminal`/`file` toolsets never touch them. 403M is what is left.
#   2. Resolve dependencies with `uv sync --frozen` against the checkout's own
#      uv.lock. NOT `pip install -e .`: the project's `dependencies` list does
#      not resolve under pip (Pillow==13.0.0 and browser-harness==0.1.13
#      conflict), and the lockfile is the resolution the project itself ships.
#   3. `chmod -R a+rX` so `pr-agent` can read it. `X` (capital) is deliberate: it
#      sets the execute bit only on directories and on files already executable,
#      so the venv's interpreter and scripts stay runnable while ordinary .py
#      files stay non-executable.
#
# Run as root (or with passwordless sudo) on the worker host. Idempotent: it
# rebuilds the tree from the source checkout each time, which is what makes a
# Hermes upgrade a re-run rather than a manual repair.
#
# Usage: scripts/install-hermes-runtime.sh [--source <checkout>] [--dest <dir>]
set -euo pipefail

SOURCE="${HERMES_SOURCE:-/home/code/.hermes/hermes-agent}"
DEST_ROOT="${HERMES_DEST_ROOT:-/opt/hermes}"
UV_BIN="${UV_BIN:-/home/code/.local/bin/uv}"

while [[ $# -gt 0 ]]; do
	case "$1" in
	--source) SOURCE="$2"; shift 2 ;;
	--dest) DEST_ROOT="$2"; shift 2 ;;
	*) echo "install-hermes-runtime: unknown argument $1" >&2; exit 2 ;;
	esac
done

SUDO=""
[[ "${EUID:-$(id -u)}" -ne 0 ]] && SUDO="sudo -n"

[[ -f "$SOURCE/run_agent.py" ]] || {
	echo "install-hermes-runtime: $SOURCE has no run_agent.py — is that a Hermes checkout?" >&2
	exit 1
}
[[ -f "$SOURCE/uv.lock" ]] || {
	echo "install-hermes-runtime: $SOURCE has no uv.lock; uv sync --frozen cannot resolve." >&2
	exit 1
}
[[ -x "$UV_BIN" ]] || {
	echo "install-hermes-runtime: uv not found at $UV_BIN (set UV_BIN)." >&2
	exit 1
}

DEST="$DEST_ROOT/hermes-agent"

echo "==> syncing $SOURCE -> $DEST (no node_modules/.git/tests/apps/skills)"
$SUDO install -d -m 0755 "$DEST_ROOT"
$SUDO rsync -a --delete \
	--exclude=node_modules --exclude=.git --exclude=tests \
	--exclude=apps --exclude=optional-skills --exclude=.venv \
	"$SOURCE/" "$DEST/"

echo "==> resolving dependencies from uv.lock"
# `--no-dev` keeps the test/lint toolchain out of a runtime install. The venv
# lands at $DEST/.venv, which is where hermes-agent.ts looks for its interpreter.
( cd "$DEST" && $SUDO "$UV_BIN" sync --frozen --no-dev ) >/dev/null

echo "==> making the tree readable by the worker user"
$SUDO chmod -R a+rX "$DEST_ROOT"

echo "==> proving pr-agent can import it"
if id pr-agent >/dev/null 2>&1; then
	$SUDO -u pr-agent "$DEST/.venv/bin/python" -c "
import sys
sys.path.insert(0, '$DEST')
from run_agent import AIAgent
print('OK: pr-agent imported AIAgent from $DEST')
"
else
	echo "    (pr-agent user not present on this host; skipped the readability proof)"
fi

echo
echo "installed. The worker resolves this via HERMES_ROOT_CANDIDATES:"
echo "  $DEST"
echo "No environment variable is needed — /opt/hermes/hermes-agent is the first"
echo "candidate. Set PR_AGENT_HERMES_ROOT only to point somewhere else."
