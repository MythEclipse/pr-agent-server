# pr-agent-server — Migration Plan to Laravel Rust (Single Crate, Non-Monorepo)

Status: planned — no implementation started
Reference implementations: `TeleUploader`, `GitFerrum`, `GMW` (all single-crate Laravel Rust apps)

## 1. Objective

Migrate `pr-agent-server` from its current pnpm + Moon monorepo
(`apps/api` Hono/oRPC + `apps/worker` Node CLI + `apps/web` React/Vite SPA, all TypeScript)
to **one Laravel Rust application crate at the repository root**, following the same
conventions as TeleUploader, GitFerrum and GMW:

- one `Cargo.toml` at the repository root, `[package] name = "pr-agent-server"`,
  `[lib] name = "app"`, one binary (`pr-agent-server`, optionally also installed as `pr-agent`);
- `laravel-rust` owns the application lifecycle, routing, handlers, validation, middleware,
  sessions/auth, database, migrations, queue, config, logging/tracing, console commands and
  test harness;
- the `apps/` monorepo, pnpm workspace, Moon task runner and three separate services disappear;
- the dashboard becomes an Inertia + React frontend served by the same Rust process, with the
  existing React UI ported to the Laravel Rust starter-kit conventions;
- the API server, the review pipeline and every worker CLI mode live in the same crate and the
  same binary, invoked as framework console commands;
- existing external contracts are preserved exactly: GitHub webhook paths and HMAC verification,
  `/health`, `/setup/callback`, `/api/v1/notify_review`, `/api/metrics`, `/api/analytics`,
  `/api/docs` + `/api/docs/spec`, the Postgres `reviews` history shape, the worker's `/tmp`
  state/lock paths, env var names, systemd unit/timer schedule, and the review prompt/LLM
  behavior (including the prompt snapshot fixture).

### Success criteria

1. Repository root is a single Rust package with `src/main.rs` + `src/app.rs`,
   `laravel-rust` `0.4.x` (exact version pinned in Phase 0), Rust `1.99+`, edition `2024`, and no
   `[workspace]`, `apps/`, `pnpm-workspace.yaml`, `.moon/` or `pnpm-lock.yaml`.
2. The scaffold originates from the official starter (`laravel new example-app --rust`), copied
   into the repository and then adapted, matching TeleUploader/GitFerrum/GMW conventions.
3. Every current HTTP route remains reachable with the same method, path, status code, headers
   and response body shape: webhook, health, setup callback, notify, metrics, analytics, docs,
   auth/dashboard routes.
4. Dashboard features (login, Google OAuth with allowlist, admin role, review history list/detail,
   status counts, queue stats) work through Inertia + React, with no oRPC dependency.
5. The review pipeline (webhook → queue → diff/token budget → prompt → LLM with fallbacks →
   publish to GitHub → review history + analytics) runs from the Rust server with the existing
   DB schema and behavior, including retries, coalesced reruns, at-least-once recovery and the
   prompt snapshot test.
6. Every worker CLI mode (`tick`, `--sync-hooks`, `--sync-only`, `--fix-vulns`, `--scan-vulns`,
   `--maintain`, `--enforce-settings`, `--hygiene`, `--triage`, `--sync-status`, `--dry`) is a
   framework console command in the same binary, preserving lock/state paths and exit-code
   semantics used by the systemd timers.
7. CI gates (`cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`,
   `cargo test --locked`, `cargo build --release --locked`, frontend build), the container build,
   and the artifact-based systemd deploy all pass on the migrated tree.
8. No TypeScript/Node runtime, Hono, oRPC, better-auth, Drizzle, zod, Nunjucks, Moon, pnpm or
   `apps/` remain in the final tree.

### Non-goals (do not do as part of this migration)

- Do not introduce PHP Laravel.
- Do not create a new Cargo workspace, `apps/` directory, microservice split or second binary
  crate.
- Do not change GitHub App behavior, LLM model defaults/fallback names, prompt wording, scoring
  rules, merge gates, Dependabot templates or vulnerability-fix policy.
- Do not add new product features, new automation modes, new auth providers or new repositories.
- Do not silently move worker state files from `/tmp/pr-queue-*` (they are an on-disk contract
  with the running systemd units); moving them is a separate ops change.
- Do not rewrite the worker's domain logic (PR pipeline gates, upstream sync, vuln autofix,
  maintenance, Hermes agent driver); port the runtime and framework plumbing around it.

---

## 2. Current State (Baseline)

### 2.1 Repository / build

- pnpm workspace monorepo (`pnpm-workspace.yaml`, `pnpm-lock.yaml`) driven by Moon
  (`.moon/`); root `package.json` scripts all call `moon run :…` plus `biome`.
- Three workspace packages:
  - `apps/api` (`@pr-agent/api`) — Hono HTTP server, oRPC router, better-auth, Drizzle/pg,
    Zod env/config, Nunjucks prompts, js-tiktoken, Octokit (`@octokit/auth-app`,
    `@octokit/rest`), YAML. Built with esbuild into `dist/`; runs as
    `/opt/node/bin/node /opt/pr-agent-server/dist/main.js`.
  - `apps/worker` (`@pr-agent/worker`) — Node CLI, entry `src/index.ts`, built to `dist/`
    with templates and `hermes-driver.py` copied beside the bundle; run through
    `apps/worker/run-worker.sh` with `bws-exec pr-agent`.
  - `apps/web` (`@pr-agent/web`) — React 19 + TanStack Router/Query + oRPC client +
    better-auth client + Tailwind v4 + Vite; type-only import from `@pr-agent/api` for the
    oRPC router type.
- CI: `.github/workflows/ci.yml` — `verify` (biome, typecheck, Vitest for api+worker, build,
  Drizzle drift, template bundle check) then `deploy` (packages `apps/api` with
  `pnpm deploy --prod`, worker `dist`, units, scps to VPS, runs `dist/migrate.js`, restarts
  `pr-agent-server.service`, health check on `:4023`).
- Release: `.github/workflows/release.yml` + `.releaserc.json` (semantic-release, bumps
  `package.json` only) + `.github/docker-images.json` publishing three GHCR images:
  `pr-agent-api`, `pr-agent-worker`, `pr-agent-web`.
- Deploy target: `/opt/pr-agent-server` (API), `/opt/pr-agent-worker` (worker), systemd units in
  `deploy/`, Node at `/opt/node`, secrets via `bws-exec pr-agent`.

### 2.2 Runtime stack in `apps/api`

| Concern | Current implementation |
| --- | --- |
| HTTP server | Hono 5 on `@hono/node-server`, `requestId`, `logger`, `cors` (`origin = WEB_ORIGIN`, credentials) |
| Dashboard RPC | oRPC 1.x (`RPCHandler` at `/rpc/*`, `OpenAPIHandler` at `/api/docs*`), generated OpenAPI spec |
| Auth | better-auth 1.x: session cookie, email+password, Google OAuth, `user.role` (`admin`/`user`), `AUTH_ALLOWED_EMAILS` allowlist checked at sign-in and per request |
| Database | Postgres via `pg` + Drizzle ORM; tables `reviews`, `review_queue_jobs`, and better-auth `user`, `session`, `account`, `verification`; 4 committed SQL migrations in `apps/api/drizzle/` |
| Queue | `ReviewQueue` (in-process, dedupe per `owner/repo#pr`, concurrency 2, coalesced rerun on new `headSha`) or `QUEUE_BACKEND=db` persistent queue (`review_queue_jobs`, `SKIP LOCKED`, requeue interrupted on boot, retry failed up to 3 attempts within 24h, pump every 30 min) |
| Review pipeline | `legacy/tools/{review,describe,improve}.ts` — diff fetch/filter/budget (`legacy/diff`), token counting (`js-tiktoken`), Nunjucks prompts (`legacy/prompts`), YAML config (`legacy/core/yaml`), markdown/score parsing, GitHub publishing via Octokit App auth, LLM call to OpenAI-compatible 9router endpoint with model fallback chain and served-model capture |
| Config | Zod-validated env (`env.ts`) + legacy config loader (`legacy-config.ts`, `PR_AGENT_*` env vars, model token table, API key resolution from env or `/var/lib/pr-agent-server/omniroute_key`) |
| Analytics / metrics | JSONL files under `PR_AGENT_ANALYTICS_DIR`; `/api/metrics` Prometheus text (`pr_agent_requests_total`, `pr_agent_model_failures`); `/api/analytics` JSON summary; `/api/analytics` optionally gated by `PR_AGENT_ANALYTICS_TOKEN` bearer or admin session |
| Setup callback | `/setup/callback` exchanges GitHub App manifest `code` via `POST /app-manifests/{code}/conversions` and writes `credentials_callback.json` + `private-key.pem` (0600) |
| Notifications | `/api/v1/notify_review` HMAC (`x-pr-agent-signature-256` over `notify_review\n` + raw body) relayed to `DISCORD_WEBHOOK_URL` |
| Static dashboard | `WEB_DIST_PATH` served by Hono SPA fallback (`index.html`), mounted last |
| CLI | `src/cli.ts --tool review|describe|improve --repo owner/name --pr N [--private-key PATH] [--no-publish]`; `src/migrate.ts`; `src/db/seed.ts` (`SEED_ADMIN_EMAIL`/`SEED_ADMIN_PASSWORD`) |

### 2.3 Runtime stack in `apps/worker`

Entry `src/index.ts`; bootstrap env from `$HERMES_HOME/.env` / `~/.env`; collaborator wiring;
modes dispatched in order: `--sync-status`, `--sync-only <owner/fork> [--dry]`,
`--sync-hooks`, `--fix-vulns`, `--scan-vulns`, `--maintain` / `--enforce-settings` /
`--hygiene` / `--triage`; default mode is the 5-minute PR tick (`runTick` with disk guard).

- GitHub access: `GitHubApi` (App JWT + installation tokens, REST).
- Git work: shells out to `git`; workdirs under `/tmp/pr-queue-work`, sync work under
  `/tmp/pr-queue-sync-work`, PIDs under `/tmp/pr-queue-pids`.
- State/lock files: `/tmp/pr-queue-worker.lock`, `/tmp/pr-queue-fix-state.json`,
  `/tmp/pr-queue-sync-state.json` (`PrivateTmp=false` is load-bearing in the units).
- AI fix agent: `AgentClient` invoking `hermes-driver.py` (Python) with
  `PR_AGENT_HERMES_API_KEY` / `PR_AGENT_HERMES_BASE_URL` (mapped from `OMNIROUTE_API_KEY` /
  `OPENAI_API_BASE` in `run-worker.sh`).
- Subprocess toolchains used by fix/sync: `git`, `pnpm`, `npm`, `bun`, `yarn`, `composer`,
  `cargo`, `bundle`, `uv`, `du`, `statfs`.
- Templates: `src/ops/templates/{dependabot.yml,dependabot-gmw.yml,dependabot-auto-merge.yml,codeql.yml}`
  shipped in the bundle as `dist/templates/`.
- Systemd timers: `pr-agent-worker.timer` (5 min), `pr-agent-sync-hooks.timer` (03:17 daily),
  `pr-agent-vuln-fix.timer` (04:23 & 16:23), `pr-agent-maintenance.timer` (00/06/12/18:47);
  all `OnFailure=pr-agent-alert@%N.service`.

### 2.4 Public HTTP surface

| Path | Method(s) | Purpose |
| --- | --- | --- |
| `/api/auth/*` | any | better-auth endpoints (sign-in, callback, session, sign-out) |
| `/health` | any | `{"status":"ok","model":"<configured review model>"}` |
| `/setup/callback` | any | GitHub App manifest exchange; 400 missing code, 409 already configured, 502 on upstream failure |
| `/api/v1/github_webhooks` | POST | HMAC-verified GitHub webhook; also aliased at `POST /` |
| `/api/v1/notify_review` | POST | HMAC-verified ops notice → Discord; 405 non-POST, 403 bad signature |
| `/api/metrics` | any | Prometheus text (`pr_agent_requests_total`, `pr_agent_model_failures`) |
| `/api/analytics` | any | JSON analytics summary; bearer token or admin session required |
| `/rpc/me.get` | POST | current session identity (protected) |
| `/rpc/review.list` | POST | review history list with filters `owner, repo, pr, status, kind, limit (≤200), offset` (admin) |
| `/rpc/review.get` | POST | one review by id (admin) |
| `/rpc/review.counts` | POST | counts per status `queued/running/success/failed` (admin) |
| `/rpc/queue.stats` | POST | `{pending, running, done, failed}` from the live queue (admin) |
| `/api/docs` | any | dependency-free HTML procedure list page |
| `/api/docs/spec` | any | OpenAPI document for the oRPC surface |
| `/*` | GET | SPA fallback (`index.html` + static assets) when `WEB_DIST_PATH` is set |

Error envelopes: `{"error":"not found"}` 404 fallthrough; oRPC errors
`{code, status, data:{message}}` with `UNAUTHORIZED/FORBIDDEN/NOT_FOUND/BAD_REQUEST/CONFLICT/INTERNAL_ERROR`.

### 2.5 Database schema (must be preserved)

- `reviews`: `id serial pk`, `owner`, `repo`, `pr`, `kind` (`review|describe|improve`),
  `status` (`queued|running|success|failed`), `model`, `served_model`, `markdown`, `score`,
  `error`, `github_comment_id`, `head_sha`, `started_at`, `finished_at`, `created_at`,
  `updated_at`; indexes `reviews_repo_pr_idx`, `reviews_status_idx`, `reviews_created_at_idx`.
- `review_queue_jobs`: `id`, `key` unique (`owner/repo#pr`), `owner`, `repo`, `pr`, `state`
  (`pending|running|done|failed`), `attempts`, `head_sha`, `rerun_requested`, `run_after`,
  `last_error`, `created_at`, `updated_at`; index `review_queue_jobs_state_run_after_idx`.
- better-auth: `user` (`id text pk`, `name`, `email` unique, `email_verified`, `image`,
  `role`, timestamps; index `user_role_idx`), `session` (`id text pk`, `expires_at`, `token`
  unique, `ip_address`, `user_agent`, `user_id` fk cascade; index `session_user_id_idx`),
  `account` (`id text pk`, `account_id`, `provider_id`, `user_id` fk cascade, tokens, `scope`,
  `password`, timestamps; index `account_user_id_idx`), `verification` (`id`, `identifier`,
  `value`, `expires_at`, timestamps; index `verification_identifier_idx`).

### 2.6 Dead / audit-before-deleting items

- `apps/api/src/presentation/http/spa.ts` and `WEB_DIST_PATH` — replaced by Inertia views;
  keep until dashboard port is verified, then remove.
- oRPC `/rpc/*` is consumed only by `apps/web`; confirm in Phase 0 whether anything else
  (scripts, smoke tests, `scripts/smoke_hermes_api_server.py`) calls it before removing or
  replacing it.
- `apps/api/src/infrastructure/config/env.ts` test defaults (`loadEnvWithDefaults`) exist for
  Vitest only; replace with framework testing env.
- `graphify-out/`, `.unslop/`, `AUDIT.md`, `CHANGELOG.md` history — keep docs unless audit
  proves stale; `graphify-out/` is generated, remove in Phase 7 only if not used.

---

## 3. Target State

### 3.1 Package

- Root `Cargo.toml`:

```toml
[package]
name = "pr-agent-server"
version = "<current>"
edition = "2024"
rust-version = "1.99"
publish = false

[lib]
name = "app"

[dependencies]
laravel-rust = { version = "0.4", features = ["database-postgres", "inertia", "opentelemetry"] }
mimalloc = "0.1"
# domain crates (verified in Phase 0): reqwest (or laravel::http client),
# jsonwebtoken/rsa or octocrab, serde/serde_json, tokio, tracing, chrono,
# hmac/sha2/hex, tiktoken-rs, minijinja (if prompt templates are runtime files),
# serde_yaml, thiserror, ...
```

- Phase 0 must verify the exact feature set and crate choices against the pinned
  `laravel-rust 0.4.x` docs (`docs/` bundled in `~/.cargo/registry/src/*/laravel-rust-0.4.*/docs/`).
  `inertia` is required for the dashboard; `database-postgres` for the existing tables;
  `opentelemetry` only if it replaces or complements the Prometheus `/api/metrics` contract
  without changing output. Record the chosen set here before Phase 2 ends.
- Keep `mimalloc` as the global allocator in `src/main.rs`, matching the reference apps.
- Single binary `pr-agent-server` (optional `[[bin]] name = "pr-agent"` alias only if the
  deploy needs it; do not add a second crate).

### 3.2 Directory layout (Laravel Rust conventions)

```text
pr-agent-server/
├── Cargo.toml / Cargo.lock
├── build.rs                       # migrations/schema if required by framework
├── package.json / package-lock.json   # npm (Vite, React, Tailwind), no pnpm/moon
├── vite.config.ts / tsconfig.json / biome.json (optional, keep repo lint conventions)
├── Dockerfile / .dockerignore
├── .env.example
├── deploy/                        # systemd units (server + timers + alert)
├── scripts/                       # smoke checks, deploy helpers, release-notes-writer
├── templates/manifest.json        # GitHub App manifest template
├── database/
│   ├── migrations/                # ported from drizzle/0000..0003 (+ framework tables if needed)
│   └── schema/                    # if framework schema dump convention is used
├── resources/
│   ├── views/app.html             # Inertia root view
│   ├── css/app.css
│   └── js/                        # React + Inertia: app.tsx, pages/{login,reviews/index,reviews/show}.tsx,
│                                  # layouts/, components/ui/, lib/
├── public/                        # built assets (vite build output), static files
├── src/
│   ├── main.rs                    # mimalloc + app::configure().run()
│   ├── lib.rs                     # pub mod app, config, routes, http, models, services, review, worker, support, console, testing
│   ├── app.rs                     # Application::configure(): routing, middleware, migrations, auth, ticks
│   ├── config/
│   │   ├── mod.rs
│   │   ├── app.rs                 # APP_URL / APP_KEY mapping, legacy origins
│   │   ├── server.rs              # SERVER_PORT/PORT default 4023, APP_BASE_PATH
│   │   ├── cors.rs                # WEB_ORIGIN / dashboard origin, credentials
│   │   ├── database.rs
│   │   └── pr_agent.rs            # legacy PR_AGENT_* config: model routing, review features, github, llm, analytics paths
│   ├── routes/
│   │   ├── mod.rs
│   │   ├── web.rs                 # Inertia dashboard routes (login, reviews, reviews/{id})
│   │   ├── api.rs                 # webhook, health, setup, notify, metrics, analytics, docs, review/queue JSON
│   │   └── catalog.rs             # route metadata feeding /api/docs/spec + parity test
│   ├── http/
│   │   ├── mod.rs
│   │   ├── handlers/              # thin handlers: webhook.rs, health.rs, setup.rs, notify.rs,
│   │   │                          # metrics.rs, analytics.rs, docs.rs, dashboard.rs, review_api.rs
│   │   └── middleware/            # allowlist, admin, webhook raw-body/signature, metrics/request logging, CORS glue
│   ├── models/                    # Review, ReviewQueueJob (or framework jobs), User, Session, Account, Verification
│   ├── review/                    # ported domain pipeline: diff/, prompts/, tools/{review,describe,improve}, token budget, markdown/score
│   ├── services/
│   │   ├── github.rs              # App JWT + installation tokens, REST client (Octokit equivalent)
│   │   ├── llm.rs                 # OpenAI-compatible client, fallback chain, served-model capture, timeouts
│   │   ├── analytics.rs           # JSONL writer + Prometheus/JSON read-back
│   │   ├── queue.rs               # review job dispatch/dedupe/retry semantics over framework queue
│   │   ├── setup.rs               # GitHub App manifest conversion
│   │   └── notify.rs              # Discord webhook relay
│   ├── worker/                    # ported worker: pipeline, gates, steps, autofix, sync, ops, state, lock, report, hermes agent, templates/
│   ├── console/                   # framework commands: migrate, seed admin, cli review/describe/improve,
│   │                              # worker tick and all mode flags
│   ├── support/                   # errors, hmac, private-key loading, subprocess wrapper, time
│   └── testing.rs                 # for_testing(CARGO_MANIFEST_DIR) + env defaults
├── tests/                         # ported integration tests + fixtures (prompt snapshot, webhook payloads, wire JSON)
└── legacy/                        # TEMPORARY during migration only: old apps/{api,worker,web} TS sources for reference
                                   # (not built, not deployed, deleted in Phase 7)
```

Notes:

- During migration only, old TypeScript sources move to `legacy/` (outside any workspace/CI) so
  ports can be diffed against them; `apps/`, `pnpm-workspace.yaml`, `.moon/` and `pnpm-lock.yaml`
  are deleted in Phase 1. `legacy/` is deleted in Phase 7.
- Feature ownership stays: `src/review/` for the review pipeline domain, `src/worker/` for the
  worker domain, `src/services/` for external integrations, `src/http/handlers/` for thin HTTP
  adapters. Handlers extract/validate/call a service and return a response.
- `routes/web.rs` (Inertia) and `routes/api.rs` (raw JSON/webhook/metrics) are the single mount
  points; `routes/catalog.rs` is the one metadata source for `/api/docs/spec` and a parity test.

---

## 4. Mandatory Architecture Constraints

1. **One crate, one application**: root package, `[lib] name = "app"`, one binary. `apps/` and
   the workspace are gone; no second web app, no separate worker service.
2. **Scaffold from the official starter**: run `laravel new example-app --rust` in a scratch
   directory (current CLI scaffolds laravel-rust 0.4.x), inspect it, and copy its
   `Cargo.toml` feature set, `src/app.rs`, `src/routes/`, `src/testing.rs`, `resources/`,
   `.env.example` and Vite setup into the repo. Do not hand-write a different skeleton.
3. **Laravel Rust owns the lifecycle**: `Application::configure().run()`, typed config sections,
   framework routing/handlers/middleware, framework auth/session, database/migrations/models,
   queue, logging/tracing, console commands, and `#[laravel::test]`.
4. **No framework reimplementation**: do not keep a parallel router, config loader, session
   store, queue, scheduler, HTTP client wrapper or shutdown manager when the framework has a
   supported replacement. Keep third-party crates where the framework is not a replacement
   (GitHub API, LLM client, tiktoken, YAML, diff/prompt logic, subprocess toolchains).
5. **Wire compatibility is a hard gate**: same URLs, methods, status codes, headers, JSON field
   names/shapes, HMAC signature formats, webhook body handling, Prometheus text names, OpenAPI
   docs paths, and worker state/lock paths. Differences that are unavoidable (better-auth
   cookie → framework session cookie, oRPC transport → Inertia/JSON) must be listed and tested.
6. **Read the pinned crate's own `docs/` before coding** framework APIs. Do not code
   laravel-rust from memory or from `main`/`0.x` branch docs; beta APIs move between releases.
7. **No silent behavior changes**: env var renames, validation status changes, CORS scope
   changes, auth changes, queue retry semantics, or model defaults must be called out and
   tested; preserve legacy env names wherever production may set them.
8. **Do not delete runtime assets until audited**: `templates/manifest.json`, worker Dependabot
   templates, `hermes-driver.py`, state/lock paths, `run-worker.sh` env mappings, deploy units
   and alert script are production behavior.

---

## 5. Stack Mapping

| Current | Target | Notes |
| --- | --- | --- |
| pnpm workspace + Moon + 3 packages under `apps/` | Root single package `pr-agent-server`, `[lib] name = "app"`, `src/main.rs` | Phase 1; `apps/`, `.moon/`, pnpm files removed; npm + `package-lock.json` like reference repos |
| Hono server + `@hono/node-server` | `src/app.rs` + `Application::configure()` | Framework routing/middleware/lifecycle; preserve route registration order so static routes (`/health`, `/metrics`, `/api/docs`, assets) are never shadowed by SPA/catch-all |
| oRPC `/rpc/*` + OpenAPIHandler/Generator | Framework routes: Inertia pages for dashboard + JSON endpoints for review list/get/counts/queue stats; `routes/catalog.rs` + generated/static `/api/docs/spec` | `/api/docs` HTML page preserved; decide in Phase 0 whether `/rpc/*` paths are kept as JSON compatibility endpoints or removed with the old SPA (audit consumers first) |
| better-auth (session, password, Google OAuth) | `laravel-rust` auth: session guard, password hashing, Google social login, `role` check, `AUTH_ALLOWED_EMAILS` middleware | Phase 0 verifies password-hash compatibility with existing `account.password` rows; if incompatible, document forced re-seed/reset of admin and password accounts. Google allowlist must be re-checked per request like today |
| Drizzle ORM + `pg` + `drizzle/0000..0003` | `#[model]` models + framework migrations in `database/migrations/` preserving table/column names | Keep `reviews` (same columns/indexes) and history semantics; decide queue table strategy (framework `jobs` vs keep `review_queue_jobs`) in Phase 0 and record the data migration for pending jobs |
| Zod env (`env.ts`) + legacy config (`legacy-config.ts`) | `#[config::section]` files in `src/config/` | Accept all legacy env names; typed defaults preserved (model names, token limits, timeouts, feature flags, GitHub/LLM settings, analytics dir) |
| In-process `ReviewQueue` + `db-review-queue` | Framework queue (`database` driver) + job/worker tick; same dedupe key, concurrency 2, coalesced rerun on new `headSha`, boot requeue/heal, retry failed ≤3 attempts within 24h, 30-min pump | Phase 0 decides whether the pump runs in-process via `with_ticks` (no new systemd unit) or via `queue:work`; if a new unit is added, ship and document it. Keep review history row lifecycle (`queued` → `running` → `success|failed`) and `markInterrupted` on boot |
| `legacy/` review pipeline (diff, token budget, prompts, tools) | `src/review/` Rust modules | Port logic, not behavior. Nunjucks prompts → MiniJinja templates or embedded `include_str!`; token counting → `tiktoken-rs` with the same encoding/model table; YAML → `serde_yaml`; markdown/score extraction preserved; `test/fixtures/review-prompt.snapshot.txt` must match |
| Octokit App auth + REST | `src/services/github.rs` (octocrab or reqwest + jsonwebtoken/rsa; chosen in Phase 0) | App JWT → installation token caching, rate-limit retry (`rateLimitRetries`, `rateLimitDelaySec`), same endpoints/permissions (incl. statuses read, check runs) |
| LLM call (`infrastructure/llm/llm.ts`) | `src/services/llm.rs` via framework HTTP client | Same OpenAI-compatible payload, model fallback chain, timeout, served-model capture, token usage reporting, failure messages |
| Nunjucks | MiniJinja (framework `minijinja` feature) or embedded templates | Prompt rendering must produce byte-identical prompts for the snapshot fixture |
| `js-tiktoken` | `tiktoken-rs` (or equivalent) | Verify encoding parity (o200k/cl100k per model) against the snapshot/token tests |
| Analytics JSONL + Prometheus `/api/metrics` + `/api/analytics` | `src/services/analytics.rs` writing/reading the same directory/files and output formats | Preserve `PR_AGENT_ANALYTICS_DIR`, metric names, JSON fields, token/admin auth gate, `Content-Type: text/plain; version=0.0.4; charset=utf-8` |
| SPA (React 19, TanStack Router/Query, oRPC, better-auth client, Tailwind, Vite) | Inertia + React starter-kit pages in `resources/js/`, Vite build, Tailwind; keep existing UI components/styles | Routes: login, reviews list, review detail, authenticated layout; server-side auth/redirects; no oRPC client |
| Hono SPA static fallback (`WEB_DIST_PATH`) | Inertia root view `resources/views/app.html` + `public/build` assets; `APP_BASE_PATH` | Remove `WEB_DIST_PATH` after dashboard parity; preserve public URLs of pages where practical |
| Worker Node CLI (`apps/worker/src/index.ts`) | Framework console commands in the same binary: `worker` (default tick), `worker --sync-hooks`, `--sync-only <owner/fork> [--dry]`, `--fix-vulns`, `--scan-vulns`, `--maintain`, `--enforce-settings`, `--hygiene`, `--triage`, `--sync-status`, `--dry` | Preserve argument names, precedence order, gate checks (`PR_AGENT_SYNC_HOOKS=1`), exit codes (incl. `--sync-hooks` exit 1 only on `⚠️` failures), and stdout report format |
| Worker state/lock (`/tmp/pr-queue-*`) | Same paths via `src/worker/{state,lock}.rs` | Keep `LOCK_FILE`, `FIX_STATE_FILE`, `SYNC_STATE_FILE`, workdir defaults (`PR_AGENT_WORK_DIR`), PIDs dir; keep `PrivateTmp=false` units |
| Worker GitHub API (`github.ts`) | `src/services/github.rs` shared with API | Same App id/key/webhook secret env mapping |
| Worker git/subprocesses (`git.ts`, `lib/proc.ts`, toolchains) | `laravel::process::Process` or a small `support/process.rs` wrapper | Never throw on non-zero; preserve exit code 124 timeout / 127 ENOENT semantics; no shell interpolation for untrusted URLs |
| Hermes agent (`hermes-agent.ts` + `hermes-driver.py`) | Rust client + unchanged Python driver shipped beside binary | Preserve env names (`PR_AGENT_HERMES_API_KEY`, `PR_AGENT_HERMES_BASE_URL`), prompt/spec file handling, timeouts, output parsing |
| Worker templates (`src/ops/templates/*`) | `resources/templates/` or `src/worker/templates/` shipped in deploy payload | Resolve relative to `APP_BASE_PATH`/binary dir; add a deploy test like the current bundle check |
| `run-worker.sh` env mapping | Keep script (or inline mapping into unit `ExecStart` via wrapper) invoking the Rust binary | `bws-exec pr-agent` only exports secrets inside the process, so `GITHUB_APP_ID → PR_AGENT_APP_ID`, `GITHUB_WEBHOOK_SECRET → PR_AGENT_WEBHOOK_SECRET`, `OMNIROUTE_API_KEY → PR_AGENT_HERMES_API_KEY` mapping must remain in a shell after bws-exec |
| `migrate.ts` / `db:seed` | Framework `migrate` command + `db:seed`/`seed-admin` console command | Preserve standalone deploy migration step and idempotent admin seed (`SEED_ADMIN_EMAIL`, `SEED_ADMIN_PASSWORD` ≥12 chars, `SEED_ADMIN_NAME`) |
| `cli.ts --tool review|describe|improve` | Framework console command (`review`, `describe`, `improve` or `cli --tool ...`) | Preserve flags (`--repo`, `--pr`, `--tool`, `--private-key`, `--no-publish`), JSON summary + `--- MARKDOWN ---` output, analytics record |
| Node at `/opt/node`, `pnpm deploy`, two tarballs | One release artifact: binary + `resources/` + `public/` + `database/migrations` + `templates/` + `hermes-driver.py` + units | Systemd `ExecStart` points at the Rust binary; Node install step removed; keep rollback `.prev` and health check `:4023/health` |
| 3 GHCR images (`pr-agent-api`, `pr-agent-worker`, `pr-agent-web`) | Single image (e.g. `pr-agent-server`) in `.github/docker-images.json` | Update `release.yml` matrix and docs; or keep documented disabled entries if image consumers exist |
| semantic-release bumping `package.json` | Bump root `Cargo.toml` `[package].version` + `package.json` | Update `.releaserc.json` / `scripts/release-notes-writer.cjs`; ensure `Cargo.lock` regenerated in the release commit |

---

## 6. Configuration / Environment Compatibility

Phase 0 must audit the live production unit (`/opt/pr-agent-server` unit, `/opt/pr-agent-worker`
units, `bws-exec pr-agent` variable names) and record every variable in `.env.example` and
`src/config/`. Target behavior:

| Variable(s) | Current behavior | Migration rule |
| --- | --- | --- |
| `DATABASE_URL` | Required by API; Postgres connection | Keep accepted; map to framework database config. Migration command fails loudly if missing |
| `PORT` | API listen port, default `4023` | Preserve default `4023`; map into `config/server.rs` (framework reads `SERVER_PORT`; accept `PORT` too) |
| `NODE_ENV` | `development|test|production` | Map to framework `APP_ENV`; accept `NODE_ENV` fallback in Phase 0/2 config |
| `QUEUE_BACKEND` | `memory` (dev/tests) or `db` (production unit) | Production behavior (persistent, restart-safe) becomes the framework queue default; if a memory/sync mode is kept for tests, map it; document retirement of the flag |
| `BETTER_AUTH_SECRET` | better-auth signing secret (≥16 chars) | Map to framework `APP_KEY` or session secret if compatible; otherwise keep accepted and document transition; never log it |
| `BETTER_AUTH_URL`, `WEB_ORIGIN` | Public origin `https://pr-agent.asepharyana.my.id`; trusted origin for CORS/auth | Map to `APP_URL` + `config/cors.rs`; preserve trusted origin behavior |
| `GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET` | Google OAuth (both or disabled) | Map to framework social-login config; half-configured stays disabled with a boot warning |
| `AUTH_ALLOWED_EMAILS` | Comma-separated allowlist, lowercase/trimmed; empty denies all | Preserve exactly, including boot warning and per-request re-check; add tests for empty list and removed-email session |
| `WEB_DIST_PATH` | Serves built SPA | Replaced by Inertia root view + `APP_BASE_PATH`; keep accepting only if a transitional static path is needed, then retire |
| `APP_URL`, `APP_KEY`, `APP_BASE_PATH` (framework) | Not present today | Add via `.env.example`; `APP_URL` must be the public host (TrustHosts rejects unknown Host); `APP_BASE_PATH` set in systemd/deploy for `resources/` |
| `PR_AGENT_MODEL`, `PR_AGENT_MODEL_REVIEW/DESCRIBE/IMPROVE`, `PR_AGENT_FALLBACK_MODELS` | Model routing, default `claude-sonnet-5-5`, fallbacks JSON or comma list | Keep names, defaults and parsing; unknown fallback names behavior unchanged |
| `PR_AGENT_MAX_MODEL_TOKENS`, `PR_AGENT_CUSTOM_MODEL_MAX_TOKENS`, `PR_AGENT_AI_TIMEOUT`, `PR_AGENT_TEMPERATURE` | Token ceiling (0 = model window), custom window default 128000, timeout sec (default 600), temperature/100 | Keep names, defaults and semantics; preserve model token table in `config/pr_agent.rs` |
| `PR_AGENT_REQUIRE_SCORE/TESTS/EFFORT/SECURITY/SPLIT/TIME_COST/TODO`, `PR_AGENT_MAX_FINDINGS`, `PR_AGENT_PERSISTENT_COMMENT`, `PR_AGENT_INLINE_KEY_ISSUES`, `PR_AGENT_PUBLISH_NO_SUGGESTIONS`, `PR_AGENT_ENABLE_HELP_TEXT/COVERAGE_FOOTER/INTRO`, `PR_AGENT_EXTRA_INSTRUCTIONS`, `PR_AGENT_FINAL_UPDATE` | Review feature flags and defaults | Keep exact names, defaults, boolean parsing |
| `PR_AGENT_MAX_AI_CALLS`, `PR_AGENT_LARGE_PR_HANDLING`, `PR_AGENT_DESC_ENABLE_TYPE/DESCRIPTION/DIAGRAM`, `PR_AGENT_DESC_PUBLISH_AS_COMMENT/LABELS/FINAL_UPDATE` | Description pipeline flags | Keep names/defaults (pipeline may stay CLI-only for describe/improve as today) |
| `PR_AGENT_PATCH_EXTRA_BEFORE/AFTER`, `PR_AGENT_DYNAMIC_CONTEXT`, `PR_AGENT_MAX_DYNAMIC_CONTEXT`, `PR_AGENT_MAX_DESCRIPTION_TOKENS`, `PR_AGENT_MAX_COMMITS_TOKENS`, `PR_AGENT_OUTPUT_SOFT`, `PR_AGENT_OUTPUT_HARD` | Diff/token budget settings | Keep names/defaults |
| `PR_AGENT_PUBLISH_CHECK_RUN`, `PR_AGENT_RATE_LIMIT_RETRIES`, `PR_AGENT_RATE_LIMIT_DELAY`, `GITHUB_API_BASE`, `GITHUB__DEPLOYMENT_TYPE` | GitHub publish and rate-limit behavior | Keep names/defaults |
| `GITHUB_APP_ID` / `PR_AGENT_APP_ID` (worker), `PRIVATE_KEY_PATH` / `PR_AGENT_KEY_PATH`, `GITHUB_WEBHOOK_SECRET` / `PR_AGENT_WEBHOOK_SECRET`, `PR_AGENT_WEBHOOK_URL` | App credentials, key resolution, webhook target | Accept both spellings; preserve key lookup order (`--private-key`, `PRIVATE_KEY_PATH`, `PR_AGENT_KEY_PATH`, default `/opt/pr-agent-server/private-key.pem`, fallback `~/.hermes/keys/pr-agent-key.pem`) and missing-key behavior (boot warning in API, explicit error in worker) |
| `OMNIROUTE_API_KEY` / `ANTHROPIC_API_KEY` / `OPENAI_API_KEY`, `OPENAI_API_BASE` | LLM key resolution order + on-disk `/var/lib/pr-agent-server/omniroute_key`; base URL default `https://9router.asepharyana.my.id/v1` | Keep exact order and defaults |
| `PR_AGENT_APP_DIR` | Dir for key file, callback credentials, omniroute key | Keep accepted, default `/var/lib/pr-agent-server` |
| `PR_AGENT_ANALYTICS_DIR`, `PR_AGENT_ANALYTICS_TOKEN` | JSONL analytics dir (default `/var/lib/pr-agent-server/analytics`) and `/api/analytics` bearer token | Keep names/defaults and output format |
| `PR_AGENT_ALLOW_SETUP_OVERWRITE` | Allows manifest callback to overwrite existing credentials (`1`) | Keep exact semantics (409 otherwise) |
| `DISCORD_WEBHOOK_URL`, `DISCORD_ALERT_WEBHOOK_URL` | Notify relay target(s) | Keep names; missing URL logs instead of failing |
| `PR_AGENT_SYNC_HOOKS` | Gate for `--sync-hooks` and `--fix-vulns` (`== "1"`) | Keep exact gate and refusal message/exit code 1 |
| `PR_AGENT_SYNC_SKIP_REPOS` | Comma-separated `owner/repo` skip overrides | Keep parsing and behavior |
| `PR_AGENT_WORK_DIR` | Worker clone base, default `/tmp/pr-queue-work` | Keep default and override |
| `PR_AGENT_HERMES_API_KEY`, `PR_AGENT_HERMES_BASE_URL` | Hermes agent driver credentials | Keep names; mapped from `OMNIROUTE_API_KEY` / `OPENAI_API_BASE` in the wrapper |
| `SEED_ADMIN_EMAIL`, `SEED_ADMIN_PASSWORD`, `SEED_ADMIN_NAME` | Admin seed command | Keep names and idempotent behavior (min password 12, re-run preserves existing password) |
| `PR_AGENT_ALERT_URL`, `PR_AGENT_HEALTHCHECK_URL` | Alert script/dead-man switch in `/etc/pr-agent/alert.env` | Unchanged (shell units keep using them) |

Rule: no production env var may silently stop working. Accept legacy spellings in typed config
sections, document the mapping in `.env.example` and README, and verify the live unit env names
without printing values.

---

## 7. Phased Roadmap

Work happens on a dedicated branch (e.g. `feat/laravel-rust-migration`) so `main` remains
deployable; merge only when the full parity suite is green. Every phase records commands run
and evidence in the PR/commit description; do not mark a gate passed without real output.

### Phase 0 — Baseline, Contract Freeze, Framework Validation

Tasks:

1. Record baseline: Node/pnpm versions, Vitest test counts per app
   (`pnpm -C apps/api test`, `pnpm -C apps/worker test`), `pnpm run build` outputs, the exact
   route inventory (methods + paths + status/error shapes), `apps/api/test/fixtures/review-prompt.snapshot.txt`,
   and sample webhook/notify/metrics/analytics responses saved as fixtures under `tests/fixtures/`.
2. Audit every environment variable used in production: `deploy/*.service`, `run-worker.sh`,
   `bws-exec pr-agent` names (names only, never values), `.env` shape, and the current worker
   `/tmp/pr-queue-*` files. Record them in the config table above.
3. Scaffold the official starter in a scratch dir: `laravel new example-app --rust`; inspect its
   `Cargo.toml`, `src/app.rs`, `src/routes/`, `src/testing.rs`, `resources/`, `package.json`,
   Vite config. Inspect reference repos' `Cargo.toml` / `src/app.rs` / `src/config/` /
   `src/testing.rs` / `deploy/` conventions.
4. Read the pinned `laravel-rust 0.4.x` docs from the registry `docs/` folder and verify:
   - `#[model]` / migrations conventions, table/column name mapping for existing snake_case
     tables (`user`, `session`, `account`, `verification`, `reviews`, `review_queue_jobs`);
   - auth: session guard, password hashing (compatibility with existing better-auth hashes or
     decision to force reset/re-seed), Google social login, role checks, allowlist middleware,
     CSRF behavior for the dashboard;
   - queue: database driver job table and semantics vs current `review_queue_jobs` (dedupe key,
     coalesced rerun, retry/backoff, `SKIP LOCKED` claim, boot requeue, 30-min pump); decide
     whether to keep the old table or migrate pending rows to framework `jobs`;
   - `inertia` + React/Vite build integration, asset manifest, `APP_BASE_PATH`, dev workflow;
   - raw body access + HMAC verification for `/api/v1/github_webhooks` and
     `/api/v1/notify_review` (no TrimStrings/validation interference); `TrustHosts` behavior and
     how to allow the public host and loopback health checks;
   - static route ordering vs SPA/catch-all and S3-like wildcard pitfalls (register `/health`,
     `/api/metrics`, `/api/docs`, assets before catch-alls);
   - HTTP client + timeout API (`laravel::http::client`), outbound proxy/TLS, streaming needs;
   - MiniJinja prompt rendering vs Nunjucks parity (or embedded templates), `serde_yaml`
     behavior for prompt config, and a tokenizer crate matching `js-tiktoken` encoding;
   - subprocess API (`laravel::process::Process`) and blocking/spawn_blocking behavior for git
     and package-manager commands;
   - console commands, argument parsing and exit codes for all worker modes; how a single
     binary selects `serve` vs command (framework `run()` behavior);
   - `with_ticks` / scheduling in the server process for the queue pump vs a `queue:work` unit;
   - `opentelemetry` feature effect on `/api/metrics` contract (keep Prometheus text exact).
5. Decide and record: framework feature set, auth/password migration strategy, queue table and
   pump strategy, oRPC `/rpc/*` disposition, prompt templating (MiniJinja vs embedded), tokenizer
   crate, GitHub client crate, single-image release layout, npm/Vite tooling.
6. Audit dead code and external consumers (`scripts/smoke_hermes_api_server.py`, CI references,
   `e2e.ts`) to know what must keep working.

Deliverables: baseline fixtures + route inventory, env audit, verified spike notes (in
`docs/migration-notes.md` or this plan), decisions recorded above.

Exit criteria: every capability above has a verified answer with a citation to the pinned docs
or a runnable spike; no unverified framework assumption remains before Phase 2.

### Phase 1 — Flatten the Monorepo into a Single Crate Scaffold

Goal: remove the monorepo layout and stand up the single-crate Laravel Rust tree; keep old
TypeScript code only as read-only reference under `legacy/`.

Tasks:

1. Move `apps/api/src`, `apps/worker/src`, `apps/web/src` (+ tests, fixtures, templates,
   `hermes-driver.py`, `e2e.ts`) into `legacy/{api,worker,web}` for reference; delete `apps/`,
   `pnpm-workspace.yaml`, `pnpm-lock.yaml`, `.moon/`, per-app `moon.yml`, `Dockerfile`s under
   `apps/` (after their content is ported into root `Dockerfile`), and the root `moon` scripts.
2. Create the root Rust package from the starter scaffold: `Cargo.toml` (`name =
   "pr-agent-server"`, `[lib] name = "app"`, edition 2024, `rust-version = "1.99"`, `publish =
   false`), `build.rs` if needed, `src/main.rs`, `src/lib.rs`, `src/app.rs`,
   `src/config/mod.rs`, `src/routes/{mod.rs,web.rs,api.rs}`, `src/http/`, `src/testing.rs`,
   `database/migrations/`, `resources/{views,css,js}`, `public/`, `.env.example`, `vite.config.ts`,
   `package.json` + `package-lock.json` (npm, React, Tailwind, Vite, Inertia).
3. Move the React UI source into `resources/js` (pages/components/libs) and the Inertia root view
   into `resources/views/app.html`; remove TanStack Router/oRPC/better-auth client dependencies
   during the port (keep styles/components until pages are ported).
4. Keep `templates/manifest.json`, `deploy/`, `scripts/`, `.github/`, `AUDIT.md`, `README.md`
   at the root; update `.gitignore` for Cargo + Vite + `legacy/`.
5. Update root `package.json` scripts to `vite build`/`dev` (no `moon`), and keep `biome` only
   if still used for `resources/js` (or drop it with the rest of the TS tooling — decide in
   Phase 0 and document).
6. Write the new root `Dockerfile` (Rust build + Vite build) and verify it builds a stub app.

Exit criteria: repository root is a single Rust package; `apps/`, pnpm workspace and Moon are
gone; `cargo build --locked` succeeds on the scaffold; `npm ci && npm run build` builds the
frontend shell; Docker build succeeds; `legacy/` is not referenced by Cargo/CI/deploy.

### Phase 2 — Laravel Rust Runtime Skeleton, Config, Database

Tasks:

1. Add `laravel-rust` with the Phase 0 feature set; add domain dependencies as needed.
2. Implement `src/app.rs` with `.with_routing(web/api)`, `.with_middleware(...)`,
   `.with_migrations(...)`, `.with_auth(...)`, `.with_ticks(...)` as decided; wire logging/tracing,
   graceful shutdown, trusted proxies (`127.0.0.1`, `::1` behind Caddy).
3. Implement typed config sections (`config/{app,server,cors,database,pr_agent}.rs`) accepting all
   legacy env names from §6, including `PORT` default 4023, `APP_URL` mapping, `APP_BASE_PATH`,
   `PR_AGENT_*` config, GitHub/LLM key resolution order, model token table.
4. Port Drizzle migrations `0000..0003` to `database/migrations/` preserving exact table/column
   names/indexes/constraints; add framework-required tables only as decided (queue jobs, sessions,
   users) and write a data-compat note for existing production rows.
5. Define models (`Review`, queue job, `User`/session/account/verification or framework
   equivalents) and port repository queries (list filters, get, counts, mark running,
   mark interrupted, queue stats).
6. Port `/health` first (same JSON `{"status":"ok","model":"<modelReview>"}`) and framework `/up`;
   implement `src/testing.rs` with `for_testing(CARGO_MANIFEST_DIR)` and testing env defaults;
   port one smoke test.
7. Implement CORS for `WEB_ORIGIN` with credentials, request logging, and the error/404 JSON
   envelope `{"error":"not found"}`; ensure TrustHosts accepts the public host and loopback.
8. Port standalone `migrate` console command and `seed-admin` command (idempotent, password ≥12,
   `SEED_ADMIN_*`); verify `migrate` works as the deploy step before app start.

Exit criteria: app boots on port 4023 with legacy env; `/health` matches; `/up` responds;
migrations apply to a fresh Postgres and match the Drizzle schema (column/type/index diff
reviewed); `migrate` and `seed-admin` commands work; framework test harness runs; no legacy
runtime code runs.

### Phase 3 — Auth, Dashboard (Inertia + React), Docs

Tasks:

1. Implement authentication: session login/logout, password verification (migrated hashes or
   documented re-seed), Google OAuth (both env halves or disabled with warning),
   `AUTH_ALLOWED_EMAILS` check at sign-in and every request (empty list denies all), `role`
   admin/user, admin-only guards.
2. Port dashboard pages to Inertia + React:
   - login page (password + Google button when configured);
   - authenticated shell/layout with sign-out;
   - reviews list with filters (owner, repo, pr, status, kind, limit ≤200, offset), pagination,
     counts per status;
   - review detail (markdown, score, model/served model, head SHA, error, timestamps);
   - queue stats display.
   Preserve existing components/styles (`components/ui/*`, `libs/format-when`, `clsx`).
3. Replace oRPC procedures with framework JSON endpoints or Inertia props carrying the same data
   shapes (`me`, review list/get/counts, queue stats); implement `/api/docs` HTML page and
   `/api/docs/spec` OpenAPI document from `routes/catalog.rs`; add parity test that every mounted
   documented route appears once and every documented route is mounted.
4. Preserve error mapping (`UNAUTHORIZED` 401, `FORBIDDEN` 403, `NOT_FOUND` 404, `BAD_REQUEST`
   400, `CONFLICT` 409, `INTERNAL_ERROR` 500) for the JSON endpoints.
5. Verify CSRF/session cookie behavior for Inertia requests and that API/webhook routes are not
   blocked by CSRF.

Exit criteria: login (password + Google mock) works, allowlist enforced on every request, admin
role gates review endpoints, dashboard lists/gets reviews and queue stats with tests; `/api/docs`
and `/api/docs/spec` pass catalog parity; no oRPC/better-auth/TanStack Router code remains in
the Rust/frontend tree.

### Phase 4 — HTTP Surface and Review Pipeline

Tasks:

1. Port legacy routes in mount order with exact contracts:
   - `/health` (any method);
   - `/setup/callback` (GET/POST, missing code 400, already configured 409 unless
     `PR_AGENT_ALLOW_SETUP_OVERWRITE=1`, POST conversion with `X-GitHub-Api-Version`, 502 on
     non-201/missing pem, writes `credentials_callback.json` + `private-key.pem` 0600);
   - `/api/v1/github_webhooks` and `POST /` (raw body, `x-hub-signature-256` HMAC-SHA256,
     `x-github-event`, only pull_request events, enqueue dedupe per PR, record queued history);
   - `/api/v1/notify_review` (POST only 405, HMAC over `notify_review\n` + raw body, Discord relay
     or log, 403 invalid signature);
   - `/api/metrics` (Prometheus text from JSONL analytics dir, exact metric names);
   - `/api/analytics` (bearer `PR_AGENT_ANALYTICS_TOKEN` or admin session, JSON summary shape);
   - static routes registered before any catch-all/asset fallback.
2. Port the review pipeline into `src/review/`:
   - diff fetching/filtering/hunk/multi-diff/budget (`legacy/diff`), extension skips, dynamic
     context, output soft/hard thresholds;
   - token counting with model token table (`getModelTokenLimit`), max-model-tokens ceiling,
     fallback model chain;
   - prompts (`review`, `describe`, `suggestions`) byte-identical to the snapshot fixture;
   - tools `review`, `describe`, `improve` (describe/improve CLI-only on the server, same as
     today) with GitHub publish behavior (persistent comment, inline key issues, check run
     flag, score extraction, `servedModel` capture, `headSha`);
   - analytics record on success/failure (`recordReviewAnalytics`).
3. Port the queue: framework queue job with the current semantics (dedupe key
   `owner/repo#pr`, concurrency 2, coalesced rerun on new `headSha`, boot requeue/heal of
   `queued`/`running` history rows, failed retry ≤3 attempts within 24h, 30-min pump); review
   history row lifecycle `queued` → `running` → `success|failed`; rethrow failures so the job
   is recorded failed.
4. Port `src/services/{github,llm,notify,analytics,setup}.rs` with tests; keep Octokit
   rate-limit retries and error messages compatible.
5. Port CLI commands `review`, `describe`, `improve` (`--repo`, `--pr`, `--tool`,
   `--private-key`, `--no-publish`, JSON summary + markdown output, analytics record).
6. Port tests: `webhook`, `review`, `describe`, `improve`, `llm-*`, `provider-pagination`,
   `prompt-snapshot`, `diff-langs`, `dependency-facts`, `markdown-issue-schema`, `queue*`,
   `db-review-queue`, `review-history*`, `setup-callback`, `analytics`, `private-key`,
   `model-defaults`, `authorization`, `auth-*`, `http-surface`, `wiring`.

Exit criteria: all HTTP surface routes return the frozen fixtures' status/shape/headers;
webhook → queue → review → history → analytics path works end-to-end against stubbed
GitHub/LLM; prompt snapshot byte-identical; `cargo run -- route:list` shows the full surface;
all ported tests pass; no handler imports `legacy/`.

### Phase 5 — Worker CLI, Timers, Integrations

Tasks:

1. Port the worker into `src/worker/` and framework console commands in the same binary:
   default `worker` tick, `--sync-hooks`, `--sync-only <owner/fork> [--dry]`, `--fix-vulns`,
   `--scan-vulns`, `--maintain`, `--enforce-settings`, `--hygiene`, `--triage`, `--sync-status`,
   `--dry`. Preserve precedence order, gate checks (`PR_AGENT_SYNC_HOOKS=1` for sync-hooks and
   fix-vulns; scan-vulns ungated), exit codes (sync-hooks exit 1 only on `⚠️` failure; lock
   deferral exits 0 for timer modes; `--sync-status` needs no credential), stdout report lines.
2. Port worker modules: `pipeline`, `gates`, `steps`, `safety`, `review`, `ci`, `ci-evidence`,
   `workflows`, `context`, `autofix`, `fix-loop`, `lockfix`, `relock`, `rebase`, `merge`,
   `pins`, `bump-guard`, `scan`, `managers`, `commit-status`; sync (`run`, `sweep`, `fork`,
   `merge`, `openpr`, `resolve`, `verify`, `config`, `prompts`, `repos`, `types`); ops
   (`syncHooks`, `vulnAutofix`, `vulnFixer`, `repoList`, `repoSettings`, `security`, `hygiene`,
   `ciTriage`, `diskGuard`); `state`, `lock`, `report`, `github`, `git`, `discord`,
   `hermes-agent`, `env` bootstrap.
3. Keep state/lock paths byte-compatible (`/tmp/pr-queue-worker.lock`,
   `/tmp/pr-queue-fix-state.json`, `/tmp/pr-queue-sync-state.json`, `/tmp/pr-queue-work`,
   `/tmp/pr-queue-sync-work`, `/tmp/pr-queue-pids`) and `PR_AGENT_WORK_DIR` override; keep
   SIGTERM lock release semantics (`128+15` exit behavior where applicable).
4. Port subprocess wrappers with non-throwing `{code, stdout, stderr}`, timeout → 124,
   ENOENT → 127; keep package-manager command shapes (pnpm/npm/bun/yarn/composer/cargo/bundle/uv)
   and `git` operations; ensure no shell injection for untrusted repo names/URLs.
5. Port Hermes agent client; ship `hermes-driver.py` with the deploy payload and resolve it
   relative to the binary/app base path; keep env names and provider-key handling.
6. Ship Dependabot/codeql templates as runtime files; keep `--sync-hooks` writing the same files;
   add a test that the deployed payload contains them.
7. Keep `run-worker.sh` (or equivalent wrapper) for `bws-exec` env mapping and binary invocation;
   update units' `ExecStart` to the Rust binary while keeping timer schedules, `OnFailure=`,
   `PrivateTmp=false`, `PATH`/`RUSTUP_HOME`/`CARGO_HOME`, and environment variables.
8. Port worker tests: `pipeline`, `pr-*`, `autofix-*`, `bump-guard`, `ci-evidence`,
   `ci-skip-trap`, `cli-lock-defer`, `commit-status-pat`, `discord`, `env`, `fix-loop`,
   `fork-pagination`, `github`, `git`, `hermetic`, `infra-transient`, `lock*`, `maintenance`,
   `managers`, `merge-*`, `ops*`, `proc-signal`, `report`, `state*`, `sync*`, `vuln-*`.

Exit criteria: all worker modes run from the single binary with parity tests; lock/state paths
unchanged; timer units invoke the new binary and keep exit-code semantics; templates and
`hermes-driver.py` present in the deploy payload; `cargo test` covers the ported worker suite.

### Phase 6 — Deployment, CI, Release, Documentation

Tasks:

1. New root `Dockerfile`: Rust release build + Vite frontend build; runtime image contains
   binary, `resources/`, `public/`, `database/migrations/`, worker templates,
   `hermes-driver.py`; healthcheck `/health` on 4023.
2. Rewrite `.github/workflows/ci.yml`:
   - `verify`: checkout, Rust toolchain (1.99), `cargo fmt --check`,
     `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked`, `npm ci`,
     `npm run build`, `cargo build --release --locked`, route-list smoke, template/payload
     checks, migration drift check (framework migrate against fresh Postgres or schema diff);
   - `deploy`: needs `verify`, ships one artifact (binary + resources/public/migrations/templates/
     hermes-driver.py + units), scps to VPS, swaps `/opt/pr-agent-server` (keep `.prev`),
     runs `<binary> migrate --force`, restarts server + reloads timer units, polls
     `:4023/health`; remove Node install / pnpm deploy / two-tarball steps; keep disk-space
     check and rollback notes.
3. Update `deploy/pr-agent-server.service` (ExecStart → Rust binary, `APP_BASE_PATH`,
   `APP_URL`, keep `PORT=4023`, `QUEUE_*`, `WEB_ORIGIN`, allowlist, `PrivateTmp=false`,
   `bws-exec pr-agent`); update worker units' ExecStart to the Rust binary via wrapper; keep
   timers/schedules and `pr-agent-alert@` unchanged.
4. Update `.github/workflows/release.yml`, `.releaserc.json`,
   `scripts/release-notes-writer.cjs`, `.github/docker-images.json`: bump root `Cargo.toml`
   `[package].version` + `package.json` + `Cargo.lock`; publish the single image (or keep
   documented disabled entries); keep tag/changelog behavior.
5. Rewrite `.env.example`, README (architecture, dev commands, env table, deploy, ops, metrics,
   admin seed), CONTRIBUTING for the single-crate Laravel Rust project; document removed
   files/commands and any deliberate behavior changes (session cookie, `/rpc/*` disposition,
   queue table).
6. Remove verified-dead files after audit (old `apps/` artifacts, `pnpm-lock.yaml`,
   `.moon/`, `graphify-out/` if unused, `apps/*/Dockerfile`); keep `scripts/smoke_hermes_api_server.py`
   updated or removed with rationale.

Exit criteria: CI green from a clean checkout; Docker image builds and serves `/health` and
dashboard; deploy workflow dry-run/actual deploy passes; systemd units on the box match the repo;
version bump + release tag validation work with root `Cargo.toml`; README/.env.example truthful.

### Phase 7 — Cutover and Post-Migration Cleanup

Tasks:

1. Merge the migration branch only after Phase 3–6 gates pass; deploy via the existing workflow
   and watch startup/health/logs/dashboard.
2. Run production smoke checks: `/health` (body + status), `/up`, `/api/docs` +
   `/api/docs/spec`, `/api/metrics` (Prometheus names), `/api/analytics` auth gate, dashboard
   login (password + Google), review list/detail, webhook delivery (signed test payload →
   queued/running/success history row + analytics counter), `/setup/callback` validation errors,
   `/api/v1/notify_review` signature rejection/acceptance, one full worker tick (or dry tick),
   `--scan-vulns`, `--sync-status`, maintenance dry run, lock file behavior, and one real
   review against a test PR if credentials allow.
3. Confirm zero remaining references to `apps/`, pnpm, Moon, Hono, oRPC, better-auth, Drizzle,
   zod, Nunjucks, `legacy/`; delete `legacy/` and any migration scaffolding.
4. Keep the previous deploy payload/release for rollback; after a stable window remove old
   Node runtime artifacts (`/opt/node` if unused by other services, old worker `dist/`),
   and document the final architecture in README.

Exit criteria: production confirmed healthy on Laravel Rust; rollback window passed; docs match
the tree; no dead migration scaffolding remains.

---

## 8. Endpoint / Surface Migration Checklist

Capture the canonical list in Phase 0 from `apps/api/src/main.ts` mount order and route inventory.
Track each item in the PR/plan; every route must have:

- [ ] route mounted in `src/routes/api.rs` or `src/routes/web.rs` with the same method/path
      (and alias `POST /` for the webhook);
- [ ] handler in `src/http/handlers/` with framework input/validation (raw body preserved for
      webhook/notify);
- [ ] legacy status code + body + headers verified by test/fixture;
- [ ] documented in `/api/docs/spec` when part of the API catalog (and `/api/docs` list updated);
- [ ] error paths verified: invalid signature 403, wrong method 405, missing setup code 400,
      already configured 409, upstream failure 502, unknown path 404 `{"error":"not found"}`,
      unauthorized 401, forbidden 403.

Surface items to check off: `/api/auth/*` (framework login/logout/Google callback paths),
`/health`, `/setup/callback`, `POST /api/v1/github_webhooks`, `POST /`, `POST /api/v1/notify_review`,
`/api/metrics`, `/api/analytics`, `/rpc/me.get`, `/rpc/review.list`, `/rpc/review.get`,
`/rpc/review.counts`, `/rpc/queue.stats`, `/api/docs`, `/api/docs/spec`, dashboard pages
(`/`, `/login`, `/reviews`, `/reviews/{id}`), static assets/SPA fallback.

Worker modes checklist: `worker` (default tick), `--sync-hooks`, `--sync-only`, `--fix-vulns`,
`--scan-vulns`, `--maintain`, `--enforce-settings`, `--hygiene`, `--triage`, `--sync-status`,
`--dry`, plus CLI tools `review`, `describe`, `improve`, `migrate`, `seed-admin`.

---

## 9. Testing Strategy

Port every existing Vitest suite to the framework test harness (`#[laravel::test]` with
`src/testing.rs`, `for_testing(env!("CARGO_MANIFEST_DIR"))`, `APP_ENV=testing`,
`CACHE_STORE=memory`, `OTEL_SDK_DISABLED=true`, etc.); keep fixture files and exact assertions.

| Existing suite area | Target |
| --- | --- |
| `test/fixtures/review-prompt.snapshot.txt`, `prompt-snapshot`, `describe`, `improve`, `review`, `diff-langs`, `dependency-facts`, `markdown-issue-schema` | Rust unit/integration tests in `src/review/` + snapshot fixture unchanged; prompt byte-parity required |
| `llm-*`, `model-defaults`, `provider-pagination` | LLM client tests with stubbed HTTP; fallback chain, served-model, timeout, pagination |
| `webhook`, `setup-callback`, `legacy-routes`, `analytics`, `http-surface`, `wiring`, `spa` | `#[laravel::test]` HTTP tests with frozen fixtures; webhook HMAC, notify HMAC, metrics/analytics, route order, 404 envelope |
| `queue`, `queue-db`, `db-review-queue`, `review-history*`, `db-*`, `build-entrypoints` | Queue semantics (dedupe, coalesce, retry, requeue, pump), history lifecycle, migration/schema tests; `build-entrypoints` replaced by a single-binary command smoke test |
| `auth-*`, `authorization`, `private-key`, `auth-provisioning` | Framework auth tests: allowlist at sign-in + per request, admin role, Google verified email, password seed idempotency, key resolution order |
| Worker suites (`pipeline`, `pr-*`, `autofix-*`, `bump-guard`, `ci-*`, `cli-lock-defer`, `commit-status-pat`, `discord`, `env`, `fix-loop`, `fork-pagination`, `github`, `git`, `hermetic`, `infra-transient`, `lock*`, `maintenance`, `managers`, `merge-*`, `ops*`, `proc-signal`, `report`, `state*`, `sync*`, `vuln-*`) | Rust tests in `src/worker/`; keep hermetic HTTP/git stubs and lock/state file tests using temp dirs (never the live `/tmp/pr-queue-worker.lock`) |
| `test/helpers/*`, `setup-hermetic.ts`, `e2e.ts` | Rust test helpers + a live e2e command (real GitHub + LLM) runnable manually |

Additional required tests:

- route inventory snapshot: every mounted route appears in `/api/docs/spec` once; no phantom docs;
- config compatibility: legacy env vars produce the expected typed config values (PORT 4023,
  model defaults, fallback parsing, token limits, key resolution order, allowlist parsing);
- error mapping and envelopes for 400/401/403/404/409/500;
- HMAC tests (valid, invalid, empty secret, raw body with trailing newline/whitespace);
- CORS preflight with credentials for `WEB_ORIGIN`;
- migration parity: apply migrations to fresh Postgres and compare table/column/index shape with
  the Drizzle baseline; migration command works standalone;
- prompt token budget parity against the snapshot and model token table;
- worker CLI exit codes and gate refusal messages; templates present in payload;
- graceful shutdown drains queue/flushes state.

Gate commands (run before every merge/phase completion):

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo build --release --locked
cargo run -- route:list
npm ci && npm run build
```

Also keep documented manual/live commands (e2e against real GitHub + LLM, live Postgres
migration check). Do not claim completion from compilation alone; include actual command output
in the report.

---

## 10. Risks and Open Questions (resolve in Phase 0)

1. **Auth/session/password migration**: better-auth password hashes and cookie/session format
   will not match framework sessions. Decide whether existing password accounts can verify
   (hash algorithm compatibility) or require a documented reset/re-seed; existing sessions will
   be invalidated. Google allowlist must remain enforced per request.
2. **Queue table strategy**: framework queue uses its own `jobs` table; current production
   `review_queue_jobs` may hold pending/failed rows. Decide between a one-time migration of
   pending jobs into framework jobs (with dedupe/coalesce semantics preserved) or a thin
   framework job that keeps reading/writing the existing table. Do not lose pending work or
   silently change retry/coalesce behavior.
3. **oRPC removal**: `/rpc/*` and `/api/docs/spec` are dashboard-internal today, but scripts
   may call them. Audit consumers; if any external consumer exists, keep compatibility JSON
   endpoints; otherwise document the deliberate change and keep `/api/docs*` working.
4. **Prompt parity**: Nunjucks and MiniJinja differ in whitespace/escaping; the prompt snapshot
   must stay byte-identical. If MiniJinja cannot match exactly, use embedded templates with
   minimal rendering or adjust only with an explicit test update. Tokenizer encoding must match
   `js-tiktoken` for the model table.
5. **LLM/GitHub client parity**: error messages, retry/rate-limit behavior, timeout units,
   `servedModel` parsing, and GitHub App token caching must match current behavior. Verify
   against live/stubbed responses; do not change model defaults or fallback names.
6. **Framework beta drift**: `laravel-rust 0.4.x` is pre-1.0; pin the version, read bundled
   `docs/`, re-verify signatures before each phase, and do not copy APIs from `main`/`0.x`.
7. **Route ordering / TrustHosts / static assets**: framework defaults can reject loopback
   health checks or shadow `/metrics`/`/api/docs` with catch-alls; configure `APP_URL`,
   `trust_hosts`/`trust_proxies`, and register static routes before SPA/Inertia fallback.
   Test with the exact Host the watchdog/scraper uses.
8. **Runtime resources and APP_BASE_PATH**: Inertia views, `public/build`, migrations, worker
   templates and `hermes-driver.py` are runtime files; the deploy must ship them and set
   `APP_BASE_PATH` (or use embedded templates where safe). Verify no 404/500 after deploy.
9. **Worker subprocess/toolchain dependencies**: the Rust binary still needs `git`, `pnpm`,
   `npm`, `bun`, `yarn`, `composer`, `cargo`, `bundle`, `uv`, `python3` and Hermes for the fix/
   sync modes; keep unit `PATH`/`RUSTUP_HOME`/`CARGO_HOME` and document required tools.
10. **State/lock path contract**: `/tmp/pr-queue-*` paths and `PrivateTmp=false` are load-bearing;
    do not change paths or enable PrivateTmp. Keep SIGTERM lock release and lock deferral exit
    codes.
11. **Binary + console command dispatch**: framework `.run()` may default to serving; verify
    how the single binary selects `serve` vs command and how systemd `ExecStart` invokes worker
    modes without starting an HTTP listener.
12. **Single-image release and semantic-release**: current release bumps only `package.json`
    and publishes 3 images; the new release must bump `Cargo.toml` + `package.json` +
    `Cargo.lock` and publish the chosen image(s). Audit any image consumers before removing
    image names.
13. **Data/table naming**: framework model conventions may expect plural `users`/`sessions`;
    either map existing table names explicitly or write a data migration. Preserve production
    rows (reviews history especially).
14. **Observability contract**: `/api/metrics` output is scraped by ops; keep exact metric names,
    label-free format, content type, analytics directory/file format, and `/api/analytics`
    auth gate. If framework `opentelemetry` replaces it, prove the output contract first.

---

## 11. Operating Rules for Implementation Agents

1. Inspect before editing; read the pinned crate's `docs/` for every framework API you touch.
2. Work in small vertical slices; keep the branch compiling and its tests passing after each
   slice. Do not start the next feature group while the previous group's gate is red.
3. Never invent framework APIs or imports; verify against the installed crate and reference
   repos (`TeleUploader`, `GitFerrum`, `GMW`).
4. Preserve public behavior first; cleanup/refactors second.
5. Keep review/worker domain logic intact unless a compile-boundary change requires a minimal
   adapter; do not "improve" prompts, gates, or automation policy during this migration.
6. Update this plan's checklists/notes when a phase decision is made (especially Phase 0
   decisions); keep documentation truthful.
7. Report exactly: what changed, files/modules, commands run, pass/fail results, known
   limitations, next task. No completion claims without executed evidence.

---

## 12. Definition of Done

The migration is done only when:

- one root Cargo package with `[lib] name = "app"` and one binary exists; `apps/`, pnpm
  workspace, Moon and `legacy/` are gone;
- `laravel-rust` owns application startup, routing, config, auth, middleware, database,
  migrations, queue, console commands, logging and test harness; no Hono, oRPC, better-auth,
  Drizzle, zod, Nunjucks, Node runtime or custom framework bootstrap code remains;
- every HTTP route, dashboard feature, webhook/setup/notify/metrics/analytics/docs surface and
  worker CLI mode is preserved and verified by tests + running smoke checks;
- review pipeline behavior (queue dedupe/coalesce/retry, history lifecycle, prompt snapshot,
  LLM fallback/served model, GitHub publish, analytics) matches the baseline;
- Postgres schema/data compatibility is verified and production history rows are preserved;
- CI gates, Docker build, artifact deploy, systemd units, version bump and release validation
  pass;
- README/docs/.env.example describe the actual Laravel Rust single-crate project;
- no known regression, hidden fallback, or unverified framework assumption remains.
