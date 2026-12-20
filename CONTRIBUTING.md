# Contributing to PR-Agent Server

## Development Workflow

1. Fork the repo
2. Create a feature branch: `git checkout -b feat/your-feature`
3. Make changes — this is a single Laravel for Rust crate:
   - `src/` for the server, review pipeline, worker and console commands
   - `resources/js/` for the Inertia + React dashboard
   - `database/migrations/` for forward-only migrations
   - `deploy/` for the systemd units
   - `.agents/skills/` for the Laravel for Rust conventions used in this repo
4. Verify before committing:

   ```bash
   cargo fmt --check
   cargo clippy --all-targets -- -D warnings
   cargo test
   npm run types:check
   npm run check
   npm run build
   ```

5. Commit with a conventional message (`feat(scope): …`, `fix(scope): …`) — the
   release workflow derives the version from it
6. Open PR — the server's auto-merge bot will review it

## Standards

- **Rust**: edition 2024, idiomatic and direct. Handlers stay lean and
  resource-oriented; domain logic lives in `src/review/` and `src/worker/`.
  Check the framework docs for the installed `laravel-rust` version before using
  a framework API (see the `writing-laravel-rust-apps` skill under `.agents/skills/`).
- **Frontend**: React + TypeScript + Inertia; Tailwind v4. Pages live under
  `resources/js/pages/`, shared UI under `resources/js/components/`.
- **Secrets**: always via environment variables or BWS at runtime — never in source.
- **Model names**: must be tested live against 9router before committing.
- **CI is the gate**: `.github/workflows/ci.yml` runs formatting, clippy, tests,
  frontend typecheck/lint/build and the release build on every pull request. Its
  `deploy` job ships only after those gates pass on `main`.

## Testing Checklist

- [ ] `cargo fmt --check` reports no diffs
- [ ] `cargo clippy --all-targets -- -D warnings` reports no warnings
- [ ] `cargo test` passes
- [ ] `npm run types:check`, `npm run check`, `npm run build` pass
- [ ] New models tested live via curl to 9router (not assumed)
- [ ] No secret values in git history (`sk-[a-z0-9]+` patterns)
