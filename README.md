# PR-Agent Server

GitHub App server for **automated PR review + auto-merge** using a custom LLM
endpoint (9router/Omniroute). Runtime is **Laravel for Rust** — a single crate,
a single binary, and an Inertia + React dashboard served by the same process.

**Live:** <https://pr-agent.asepharyana.my.id>

## Architecture

```
GitHub webhook → pr-agent-server (Laravel for Rust, systemd unit, PORT=4023)
    → Postgres review_queue_jobs (dedupe per PR, 2 concurrent, restart-safe)
        → review pipeline (diff → token budget → prompt → LLM)
            → 9router API (custom OpenAI-compatible endpoint)
```

One binary plays three roles:

- **`serve`** — HTTP server: webhook, legacy API, dashboard, analytics, and the
  in-process review queue pump (ticks every second).
- **`worker`** — the 5-minute PR loop (and `--sync-hooks`, `--fix-vulns`,
  `--maintain`, `--sync-only`, `--sync-status`, `--scan-vulns`,
  `--enforce-settings`, `--hygiene`, `--triage`, `--dry` modes), driven by
  systemd timers.
- **`review`** — one-shot review / describe / improve against a PR.

The only inbound webhook path is `/api/v1/github_webhooks` (`POST`,
HMAC-verified; `POST /` is the legacy alias). `POST /setup/callback` completes
the GitHub App manifest flow.

## End-to-end flow

### 1. Webhook → queued review

```
POST /api/v1/github_webhooks
  → handle_webhook (src/http/handlers/webhooks.rs)
      · verify HMAC, keep only actionable pull_request events
      · enqueue (dedupe per PR) in Postgres review_queue_jobs
  → run_job (src/app.rs)
      · reviews.start()   → a `queued`/`running` history row
      · review::tools::run_review → diff → token budget → prompt → LLM → publish
      · reviews.finish()  → success/failed, model + served_model + head_sha
```

The queue lives in Postgres (`review_queue_jobs`, adopted from the previous
schema). Running jobs are re-queued at boot (at-least-once), and failed jobs are
re-armed every 30 minutes up to 5 attempts within 24 hours. A failing review
records `failed`; it is never marked `done`.

### 2. PR tick → merge

`worker` builds `WorkerDeps` and calls `pr::pipeline::run_tick`. Every PR walks
exactly one path, and each gate ends that PR's turn:

```
pin guard → review/trigger → permanent skip → AI fix → safety → CI
          → mergeable → approve + merge
```

Upstream sync for forks is a separate flow (`worker::sync::run`), driven by
`worker --sync-hooks`.

### 3. Dashboard

Inertia + React pages under `resources/js/pages/`:

- `/login` — email/password (admin account from `admin:create`) or Google
  OAuth (verified email + `AUTH_ALLOWED_EMAILS`).
- `/reviews` — review history with filters, live polling and queue stats.
- `/reviews/{id}` — one review, markdown, score, model, timing.

The allowlist is re-checked on every authenticated request; removing an address
revokes its session immediately.

### HTTP surface

| Path | Purpose |
| --- | --- |
| `/login`, `/logout`, `/auth/{provider}/redirect`, `/auth/{provider}/callback` | session auth |
| `/reviews`, `/reviews/{id}` | Inertia dashboard (admin) |
| `/api/v1/me`, `/api/v1/reviews`, `/api/v1/reviews/counts`, `/api/v1/reviews/{id}`, `/api/v1/queue/stats` | JSON for the dashboard (admin) |
| `/health` | liveness; reports the configured review model |
| `/setup/callback` | GitHub App manifest exchange |
| `/api/v1/github_webhooks` | HMAC-verified GitHub webhook (`/` is the legacy alias) |
| `/api/v1/notify_review` | worker ops notice relayed to Discord (`POST`, HMAC) |
| `/api/metrics` | Prometheus text exposition |
| `/api/analytics` | JSON analytics summary (bearer token or admin session) |
| `/api/docs`, `/api/docs/spec` | docs page + the OpenAPI document |

Unknown paths answer `404 {"error":"not found"}`.

## Project Layout

```
pr-agent-server/
├── src/
│   ├── app.rs               # Application::configure() — migrations, auth, routes, ticks
│   ├── config/              # pr_agent (all PR_AGENT_* env), database, cors, services
│   ├── routes/              # web.rs (dashboard/auth), legacy.rs (exact legacy paths), api.rs
│   ├── http/handlers/       # auth, social, reviews, webhooks, notify, metrics, setup, docs, health
│   ├── http/middleware/     # HandleInertiaRequests, ensure_allowed_email, require_admin
│   ├── models/              # User, Review, ReviewQueueJob
│   ├── services/            # github, llm, queue, review_history, analytics, notify, setup
│   ├── review/              # diff, prompts, template, token, yaml, markdown, tools (review/describe/improve)
│   ├── worker/              # pr pipeline, ops, sync, cli, hermes_agent, git, github, state, lock
│   ├── console/             # admin:create, review, worker commands
│   └── support/             # crypto (RS256 JWT), process helpers
├── database/migrations/     # forward-only migrations (adopts legacy review tables idempotently)
├── resources/
│   ├── js/pages/            # Inertia React pages (login, reviews/index, reviews/show)
│   ├── js/components/       # markdown, UI primitives, SignOutButton
│   ├── js/layouts/          # AppLayout
│   ├── css/app.css          # Tailwind v4
│   └── views/app.html       # Inertia root template
├── deploy/                  # systemd units (server + worker timers)
├── tests/                   # HTTP feature tests, review pipeline tests, worker foundation tests
├── .agents/skills/          # Laravel for Rust conventions (from the starter)
├── .github/workflows/       # ci.yml (verify + deploy), release.yml (semantic-release + GHCR)
├── AGENTS.md / CLAUDE.md
└── README.md
```

## Development

### Prerequisites

- Rust (edition 2024)
- Node 24+ and npm
- Postgres 16+
- GitHub App credentials (App ID, private key, webhook secret)
- 9router/OpenAI-compatible key for the LLM

### Local setup

```bash
npm install
cp .env.example .env      # fill APP_KEY, DATABASE_URL, PRIVATE_KEY_PATH, ...
cargo run -- migrate --force
cargo run -- admin:create --email you@example.com
cargo run                 # serve on $PORT (default 4023)
```

### Commands

```bash
cargo test                              # feature + pipeline + worker tests
cargo clippy --all-targets -- -D warnings
cargo fmt --check
npm run types:check                     # tsc --noEmit
npm run check                           # frontend lint + format (vp)
npm run build                           # Vite assets into public/build
```

### One-shot review tools

```bash
cargo run -- review --tool review   --repo <owner>/<repo> --pr <n> --no-publish
cargo run -- review --tool describe --repo <owner>/<repo> --pr <n>
cargo run -- review --tool improve  --repo <owner>/<repo> --pr <n>
```

### Worker modes

```bash
cargo run -- worker                         # one PR tick
cargo run -- worker --sync-only owner/repo --dry
cargo run -- worker --sync-status
cargo run -- worker --sync-hooks
cargo run -- worker --fix-vulns
cargo run -- worker --scan-vulns
cargo run -- worker --maintain
cargo run -- worker --enforce-settings
cargo run -- worker --hygiene
cargo run -- worker --triage
```

GitHub App permissions must include `statuses: read` so the worker can verify
legacy CI commit statuses.

## Deployment

Deploy is automated via GitHub Actions on push to `main` (`.github/workflows/ci.yml`):

```text
1. verify → cargo fmt --check → cargo clippy → cargo test → npm ci → typecheck
   → vp check → vp build → cargo build --release --locked → release payload artifact
2. deploy → needs: verify → checksum → scp → swap binary/public/resources in
   /opt/pr-agent-server → migrate --force → install units → restart
   pr-agent-server.service → health check on :4023
```

The payload is the release binary, `public/` (built dashboard assets) and
`resources/views` — the same bytes the gates tested. The previous tree is kept
as `.prev` for manual rollback.

Secrets required in GitHub Actions: `VPS_HOST`, `VPS_USER`, `SSH_PRIVATE_KEY`.
The app's runtime secrets (Bitwarden project `pr-agent`, read via `bws-exec
pr-agent`) include `DATABASE_URL`, `PRIVATE_KEY_PATH`, `GITHUB_APP_ID`,
`GITHUB_WEBHOOK_SECRET`, `OMNIROUTE_API_KEY`, `AUTH_ALLOWED_EMAILS`,
`GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET`, and the `PR_AGENT_*` settings listed
in `.env.example`.

## Ops

- **Timers on the box**: `pr-agent-worker.timer` (every 5 min, PR queue loop),
  `pr-agent-sync-hooks.timer` (daily 03:17, Dependabot/webhook config sync),
  `pr-agent-vuln-fix.timer` (04:23 and 16:23, `--fix-vulns`), and
  `pr-agent-maintenance.timer` (00/06/12/18:47, `--maintain`: disk guard,
  security-settings enforcement, `fix/vuln-` branch hygiene, CI triage).
- **Failure alerting**: every unit carries `OnFailure=pr-agent-alert@%N.service`,
  which runs `/usr/local/bin/pr-agent-alert.sh` and POSTs the unit's last journal
  lines to `PR_AGENT_ALERT_URL` from `/etc/pr-agent/alert.env` (root, 0600).
- **Failed queue jobs** are retried automatically: the server's queue pump
  sweeps `failed` rows at boot and every 30 minutes, up to 5 attempts within
  24 hours.
- **Health watchdog**: cron polls `http://127.0.0.1:4023/health`.
- **Prometheus**: `GET /api/metrics` → `pr_agent_requests_total`,
  `pr_agent_model_failures`. Counters come from `PR_AGENT_ANALYTICS_DIR`
  (default `/var/lib/pr-agent-server/analytics`).
- **Analytics**: `GET /api/analytics` → JSON summary (legacy `pr-agent.*.log` +
  `pr-agent.bun.jsonl`).
- **Discord**: `POST /api/v1/notify_review` → pr-agent-ops webhook. Requires
  `x-pr-agent-signature-256`: HMAC-SHA256 of `notify_review\n` followed by the
  raw body, using `GITHUB_WEBHOOK_SECRET`.
- **API docs**: `GET /api/docs` for the API index, `/api/docs/spec` for the
  OpenAPI document.
- **Admin account**: `pr-agent-server admin:create --email <email> [--password
  <pw>]` creates or updates an admin account (generates a password when omitted).
  Include the address in `AUTH_ALLOWED_EMAILS` to permit dashboard access. Google
  may create an allowlisted operator account only when its email is verified.

## Migration from the TypeScript monorepo

This repository was migrated from a pnpm + Moon monorepo (`apps/api`,
`apps/worker`, `apps/web`) to a single Laravel for Rust crate. The previous
TypeScript tree is kept under `legacy/` as a reference for the port and is not
built or deployed. Existing production rows in `reviews` and
`review_queue_jobs` are preserved: the migration adopts those tables
idempotently (`CREATE TABLE IF NOT EXISTS` / `ADD COLUMN IF NOT EXISTS`) and
never drops or rewrites data. Dashboard sessions moved to the framework's
`users`/`sessions` tables — provision an admin with `admin:create`.

## License

MIT.

## Releases and container images

Every push to `main` is analysed by [semantic-release](https://semantic-release.gitbook.io/).
The commit prefix decides the version bump — nobody types a version number:

| Commit | Result |
| --- | --- |
| `feat(scope): …` | minor bump |
| `fix(scope): …` | patch bump |
| `BREAKING CHANGE:` in the footer | major bump |
| `chore`, `ci`, `docs`, `refactor`, `test`, `build` | patch bump, or no release at all |

A release publishes a tag, a GitHub Release, the changelog and a container
image for the single package in `.github/docker-images.json`:

| Package | Image |
| --- | --- |
| `pr-agent-server` | `ghcr.io/mytheclipse/pr-agent-server:<version>` |

`latest` tracks the newest stable release. Prereleases (`1.2.0-rc.1`) are
tagged but never promote `latest`.

### If a release fails

Check the run, then fix forward with a normal commit — do not re-tag by hand:

```bash
gh run list --workflow=release.yml --limit 5
gh run view <run-id> --log-failed
```
