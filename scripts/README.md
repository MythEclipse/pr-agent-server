# Scripts

Helper scripts that are not part of the application binary.

- `release-notes-writer.cjs` — semantic-release generator template used by `.releaserc.json`.
- `install-hermes-runtime.sh` — provisions the Hermes Agent runtime the worker's AI-fix
  mode drives (`PR_AGENT_HERMES_ROOT`).
- `smoke_hermes_api_server.py` — checks the 9router/Hermes API endpoint the worker uses.

## Worker

The worker is a mode of the same `pr-agent-server` binary:

```bash
pr-agent-server worker --sync-status                 # read-only, needs no credentials
pr-agent-server worker --sync-only owner/repo --dry  # stops before any push
pr-agent-server worker                               # one full tick
pr-agent-server worker --sync-hooks                  # refused unless gated, see below
pr-agent-server worker --fix-vulns
pr-agent-server worker --maintain
```

`--sync-hooks` refuses to run unless `PR_AGENT_SYNC_HOOKS=1` is set in the
environment (the systemd unit sets it). The Dependabot/CodeQL templates are
embedded in the binary (`src/worker/templates/`), so a deployment cannot ship a
worker that starts fine and then reports ENOENT for a template.

Deploys go through CI (`.github/workflows/ci.yml`); there is no separate
deploy-worker script.
