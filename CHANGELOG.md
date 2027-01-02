## [Unreleased]


### Continuous Integration

* unify CI/CD pipelines across ci.yml, release.yml, deploy.yml and Dockerfile.release: tag-driven multi-arch musl releases, GHCR multi-arch images from prebuilt binaries, and push-to-main artifact-pull VPS deployment.

## [1.32.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.32.0...v1.32.1) (2027-01-02)

# [1.32.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.31.1...v1.32.0) (2027-01-02)


### Features

* **agent:** remove default max_turns cap for Hermes runs ([#84](https://github.com/MythEclipse/pr-agent-server/issues/84)) ([c1448af](https://github.com/MythEclipse/pr-agent-server/commit/c1448afb030388227c8434375637c91129a3d049))

## [1.31.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.31.0...v1.31.1) (2027-01-02)

# [1.31.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.30.2...v1.31.0) (2027-01-02)


### Features

* **security:** add automated autofix for GitHub Code Scanning alerts ([#82](https://github.com/MythEclipse/pr-agent-server/issues/82)) ([9417f0f](https://github.com/MythEclipse/pr-agent-server/commit/9417f0ff8629c16a4f8b715099b893904753a0d8))

## [1.30.2](https://github.com/MythEclipse/pr-agent-server/compare/v1.30.1...v1.30.2) (2027-01-02)


### Bug Fixes

* **reviews:** reconcile orphaned queued review rows for closed/merged PRs ([#81](https://github.com/MythEclipse/pr-agent-server/issues/81)) ([bbc2f1d](https://github.com/MythEclipse/pr-agent-server/commit/bbc2f1ddef6d5293bb9162a148ada2ae3c33f054))

## [1.30.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.30.0...v1.30.1) (2027-01-02)


### Bug Fixes

* **review:** fix safety footer boundary, close cleanup, agent kind filter, and live polling ([#80](https://github.com/MythEclipse/pr-agent-server/issues/80)) ([e1260f5](https://github.com/MythEclipse/pr-agent-server/commit/e1260f55e1b04a4d9afaa5c8bf3c5d8f6450e318))

# [1.30.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.29.2...v1.30.0) (2027-01-02)


### Features

* **review:** wait for CI completion before starting PR reviews ([#79](https://github.com/MythEclipse/pr-agent-server/issues/79)) ([c4b2d6b](https://github.com/MythEclipse/pr-agent-server/commit/c4b2d6b1da4091fc8de79dafd7e100f88c69aca1))

## [1.29.2](https://github.com/MythEclipse/pr-agent-server/compare/v1.29.1...v1.29.2) (2027-01-02)


### Bug Fixes

* **prod:** prevent vuln-fix downgrades, pass lockfile facts, and polish FE ([#78](https://github.com/MythEclipse/pr-agent-server/issues/78)) ([c68bf6c](https://github.com/MythEclipse/pr-agent-server/commit/c68bf6c430eeed5f0ef6f8453e4d86e1b7e76eb3))

## [1.29.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.29.0...v1.29.1) (2027-01-02)


### Bug Fixes

* **review:** delegate reviews to full Hermes agent, emit pure markdown, and render HTML in FE ([#77](https://github.com/MythEclipse/pr-agent-server/issues/77)) ([a77f655](https://github.com/MythEclipse/pr-agent-server/commit/a77f6555d615f3246548e72256818a0760e0f663))

# [1.29.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.28.6...v1.29.0) (2026-12-31)


### Features

* **agent:** stream Hermes run trace to /agent live ([#76](https://github.com/MythEclipse/pr-agent-server/issues/76)) ([9af00c2](https://github.com/MythEclipse/pr-agent-server/commit/9af00c2c26a75c3dfcc5f139cb898d34ee43fafc))

## [1.28.6](https://github.com/MythEclipse/pr-agent-server/compare/v1.28.5...v1.28.6) (2026-12-31)


### Bug Fixes

* **worker:** close stuck PRs and delegate full-diff review to Hermes agent ([#75](https://github.com/MythEclipse/pr-agent-server/issues/75)) ([f65399b](https://github.com/MythEclipse/pr-agent-server/commit/f65399b03909869372bb0eca4f23f05f309355fd))

## [1.28.5](https://github.com/MythEclipse/pr-agent-server/compare/v1.28.4...v1.28.5) (2026-12-30)


### Bug Fixes

* **security:** remove final empty literal secret in api_http test ([a53f89f](https://github.com/MythEclipse/pr-agent-server/commit/a53f89ff00e33ddcfcc84205fdfe8660949c26f2))

## [1.28.4](https://github.com/MythEclipse/pr-agent-server/compare/v1.28.3...v1.28.4) (2026-12-30)


### Bug Fixes

* **security:** resolve dependabot and codeql alerts ([3f1bd65](https://github.com/MythEclipse/pr-agent-server/commit/3f1bd65fb1cb4c0e950420677e1c18b0b465b0be))

## [1.28.3](https://github.com/MythEclipse/pr-agent-server/compare/v1.28.2...v1.28.3) (2026-12-30)


### Bug Fixes

* **worker:** honor PR_AGENT_MODEL in agent driver runs ([#74](https://github.com/MythEclipse/pr-agent-server/issues/74)) ([59b6606](https://github.com/MythEclipse/pr-agent-server/commit/59b6606fe07c432305f400e6721e4895edac96b9))

## [1.28.2](https://github.com/MythEclipse/pr-agent-server/compare/v1.28.1...v1.28.2) (2026-12-30)


### Bug Fixes

* **worker:** reap stale workdirs and set git identity for vuln autofix ([#73](https://github.com/MythEclipse/pr-agent-server/issues/73)) ([a24ba33](https://github.com/MythEclipse/pr-agent-server/commit/a24ba334920401a6801d5fd1c9c4862aabad2476))

## [1.28.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.28.0...v1.28.1) (2026-12-27)


### Bug Fixes

* auto-fix code quality ([8da6cb5](https://github.com/MythEclipse/pr-agent-server/commit/8da6cb52f4996f450eb8f9a9be2eaee96e68f45b))

# [1.28.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.27.2...v1.28.0) (2026-12-27)


### Features

* skip private repositories across webhooks and worker ([93385d1](https://github.com/MythEclipse/pr-agent-server/commit/93385d1638788a55fe240dfd9956aa2018597a16))

## [1.27.2](https://github.com/MythEclipse/pr-agent-server/compare/v1.27.1...v1.27.2) (2026-12-27)

## [1.27.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.27.0...v1.27.1) (2026-12-27)

# [1.27.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.26.1...v1.27.0) (2026-12-27)


### Features

* **worker:** switch agent back to spawning Hermes driver ([0493ae9](https://github.com/MythEclipse/pr-agent-server/commit/0493ae94b8bed26201b15e0587fbdb04c2b8f776))

## [1.26.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.26.0...v1.26.1) (2026-12-27)


### Bug Fixes

* **worker:** add conflict context, job-log CI evidence, and dependabot escalation ([fcb4fb5](https://github.com/MythEclipse/pr-agent-server/commit/fcb4fb59de78a713ac226c2efbbb33aa29f1f5e9))

# [1.26.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.25.1...v1.26.0) (2026-12-26)


### Features

* **worker:** upgrade to laravel-rust 0.5 and migrate agent to AI SDK ([#68](https://github.com/MythEclipse/pr-agent-server/issues/68)) ([7f486e6](https://github.com/MythEclipse/pr-agent-server/commit/7f486e64e98c32d15ac3dc77bd4f52d4e85ffc81))

## Unreleased

### Features

* **worker:** upgrade to laravel-rust 0.5 and migrate internal agent to the Laravel AI SDK ([2dc0481](https://github.com/MythEclipse/pr-agent-server/commit/2dc0481))

## [1.25.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.25.0...v1.25.1) (2026-12-26)


### Bug Fixes

* **worker:** fall back across models on transient agent LLM errors ([e97c9f9](https://github.com/MythEclipse/pr-agent-server/commit/e97c9f9f9d7fab4590864b89e3df331f90b03a44))

# [1.25.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.24.0...v1.25.0) (2026-12-25)


### Features

* **worker:** merge external contributors on a clean review; drop CodeQL from PR triggers ([df496b2](https://github.com/MythEclipse/pr-agent-server/commit/df496b2ca024f1d729768406f3d63f7b0e750ada))

# [1.24.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.23.1...v1.24.0) (2026-12-25)


### Features

* **worker:** restrict reviews, sync and hooks to PR_AGENT_ALLOWED_OWNERS (default MythEclipse) ([e1346ac](https://github.com/MythEclipse/pr-agent-server/commit/e1346ac146af777bde1e91fcd72fd61fd6ffd68a))

## [1.23.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.23.0...v1.23.1) (2026-12-25)


### Performance Improvements

* **worker:** hoist static regexes and trim queue and analytics work ([7828c05](https://github.com/MythEclipse/pr-agent-server/commit/7828c05a39791afe730304140d504b0637c7a5b2))

# [1.23.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.22.0...v1.23.0) (2026-12-25)


### Features

* **sync:** detect rust from a nested Cargo.toml for CodeQL ([ed776ca](https://github.com/MythEclipse/pr-agent-server/commit/ed776ca94aab3533bc262e08952f6f6eb99278c6))

# [1.22.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.21.6...v1.22.0) (2026-12-25)


### Features

* **sync:** add rust and actions to the CodeQL matrix with build-mode none ([d27aeee](https://github.com/MythEclipse/pr-agent-server/commit/d27aeeea1fea6240e41f214f9775d0859745cf72))

## [1.21.6](https://github.com/MythEclipse/pr-agent-server/compare/v1.21.5...v1.21.6) (2026-12-25)


### Bug Fixes

* **worker:** allow advisory review findings when security is clean and score >= 70 ([d24bf56](https://github.com/MythEclipse/pr-agent-server/commit/d24bf568bafb520b6614dcc47abd13f3458aecfc))

## [1.21.5](https://github.com/MythEclipse/pr-agent-server/compare/v1.21.4...v1.21.5) (2026-12-22)


### Bug Fixes

* **worker:** clone default branch for vuln fixes and clean systemd/autofix bugs ([fae159c](https://github.com/MythEclipse/pr-agent-server/commit/fae159c4e83e1d6d998afbeb88316a294f5b39a2))

## [1.21.4](https://github.com/MythEclipse/pr-agent-server/compare/v1.21.3...v1.21.4) (2026-12-22)


### Bug Fixes

* **deps:** align vite-plus 1.11.1 with vite-plus-core 8.4.4001 ([1e9c023](https://github.com/MythEclipse/pr-agent-server/commit/1e9c02347101931480637350719f6b08d2269bcf))

## [1.21.3](https://github.com/MythEclipse/pr-agent-server/compare/v1.21.2...v1.21.3) (2026-12-22)


### Bug Fixes

* **deps:** override minimatch to 11.0.21 to clear GHSA-c859-jr93-m5j4 ([05a310a](https://github.com/MythEclipse/pr-agent-server/commit/05a310a505be0e769ca98801febb4f5c40b9a2b8))

## [1.21.2](https://github.com/MythEclipse/pr-agent-server/compare/v1.21.1...v1.21.2) (2026-12-22)


### Bug Fixes

* **sync:** drop Dependabot lanes whose manifest the repo lacks ([3c0a87c](https://github.com/MythEclipse/pr-agent-server/commit/3c0a87c29c2b2989691c6f72899c7c17628807d1))

## [1.21.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.21.0...v1.21.1) (2026-12-21)


### Performance Improvements

* **agent:** reduce LLM turns with pre-flight snapshot and POSIX shell guidance ([f4477bb](https://github.com/MythEclipse/pr-agent-server/commit/f4477bb3200a19944664f8cdc69ea48a9a878eb4))

# [1.21.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.20.1...v1.21.0) (2026-12-21)


### Features

* **agent:** add auto-reconnect for LLM timeouts and live polling ([244c21a](https://github.com/MythEclipse/pr-agent-server/commit/244c21a616dc3e1073527828121bb7d73043b910))

## [1.20.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.20.0...v1.20.1) (2026-12-21)


### Bug Fixes

* **worker:** sync pull_request_target Actions policy for auto-merge workflow ([f19a8f0](https://github.com/MythEclipse/pr-agent-server/commit/f19a8f0b2573d7db429b5a128fe0ebecd07ab33f))

# [1.20.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.19.7...v1.20.0) (2026-12-21)


### Features

* **worker:** replace Hermes Agent with internal terminal agent and live UI ([d51a3a7](https://github.com/MythEclipse/pr-agent-server/commit/d51a3a7ac46762ba641383f33d07e9d5a70ccf98))

## [1.19.7](https://github.com/MythEclipse/pr-agent-server/compare/v1.19.6...v1.19.7) (2026-12-21)


### Bug Fixes

* auto-fix code quality ([50ee33a](https://github.com/MythEclipse/pr-agent-server/commit/50ee33a59727fc7b99ead56c45127bc1f962ad87))
* auto-fix code quality ([ff1d54f](https://github.com/MythEclipse/pr-agent-server/commit/ff1d54fd039e7f165f70b3c85537aa20cc7390ef))
* auto-fix code quality ([40dd15f](https://github.com/MythEclipse/pr-agent-server/commit/40dd15fb37d661b5e970bc09b44ec5e52ae6f917))
* auto-fix code quality ([06ebfaa](https://github.com/MythEclipse/pr-agent-server/commit/06ebfaa681302548548bea65e323af75f9b87a49))
* auto-fix code quality ([5eee75b](https://github.com/MythEclipse/pr-agent-server/commit/5eee75b536d8355cf1f85d3581a9376ab38a2bba))
* auto-fix code quality ([37fcd5b](https://github.com/MythEclipse/pr-agent-server/commit/37fcd5b43c0e58fa0a7fb7b3d403e96711b23389))
* auto-fix code quality ([be93ab7](https://github.com/MythEclipse/pr-agent-server/commit/be93ab70aa1b671c34eade2df0d53f1bda480360))
* auto-fix code quality ([2f0db56](https://github.com/MythEclipse/pr-agent-server/commit/2f0db568de709e950fb4262007c282f7f5dd14e7))
* auto-fix code quality ([57172e2](https://github.com/MythEclipse/pr-agent-server/commit/57172e2f99d37efd1f7b16e35d8791d5ea4d87de))
* auto-fix code quality ([0c3e073](https://github.com/MythEclipse/pr-agent-server/commit/0c3e073eb6580b89552ad12b149dfdb6ab340ade))

## [1.19.6](https://github.com/MythEclipse/pr-agent-server/compare/v1.19.5...v1.19.6) (2026-12-21)


### Performance Improvements

* **worker:** run PR pipeline, repo scan, and Hermes calls in parallel ([4a0947d](https://github.com/MythEclipse/pr-agent-server/commit/4a0947d4013f0f5a6d0b848846bd1a036ee854b8))

## [1.19.5](https://github.com/MythEclipse/pr-agent-server/compare/v1.19.4...v1.19.5) (2026-12-21)


### Bug Fixes

* stop analysis and auto-fix once PR is merged or closed ([ca830e6](https://github.com/MythEclipse/pr-agent-server/commit/ca830e6bb3c00866fecff517e0009a060140f179))

## [1.19.4](https://github.com/MythEclipse/pr-agent-server/compare/v1.19.3...v1.19.4) (2026-12-21)


### Bug Fixes

* auto-fix code quality ([ac4d4ee](https://github.com/MythEclipse/pr-agent-server/commit/ac4d4ee8fb6e8c44fb15caa371a0ec4d7d917086))

## [1.19.3](https://github.com/MythEclipse/pr-agent-server/compare/v1.19.2...v1.19.3) (2026-12-21)


### Bug Fixes

* auto-fix code quality ([47194d2](https://github.com/MythEclipse/pr-agent-server/commit/47194d23cf340ec4229a8b32ca15c7372b800261))
* auto-fix code quality ([99e0cb4](https://github.com/MythEclipse/pr-agent-server/commit/99e0cb4248331b0a6a40504e9c5e9e731eabc136))
* auto-fix code quality ([a2dce07](https://github.com/MythEclipse/pr-agent-server/commit/a2dce07a90254cbed5bcc6a0d86e04a48262b451))

## [1.19.2](https://github.com/MythEclipse/pr-agent-server/compare/v1.19.1...v1.19.2) (2026-12-21)


### Bug Fixes

* **deploy:** treat SIGTERM worker stop as clean exit ([#57](https://github.com/MythEclipse/pr-agent-server/issues/57)) ([d02a472](https://github.com/MythEclipse/pr-agent-server/commit/d02a472bbd646c9eee377e495e44f76c7d2c0b30))

## [1.19.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.19.0...v1.19.1) (2026-12-21)


### Bug Fixes

* **branding:** cache-bust icon links and copy public assets in Dockerfile ([27a7ac7](https://github.com/MythEclipse/pr-agent-server/commit/27a7ac76a542a058edf0c4ed0abe4bd1e5252ebf))

# [1.19.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.18.9...v1.19.0) (2026-12-21)


### Features

* **branding:** overhaul logo, icons, SEO, and pages with pixelated style ([645499e](https://github.com/MythEclipse/pr-agent-server/commit/645499e54473003531eed9427c12ce839f0bc281))

## [1.18.9](https://github.com/MythEclipse/pr-agent-server/compare/v1.18.8...v1.18.9) (2026-12-20)


### Bug Fixes

* **worker:** read check-run app.slug so GitHub Actions checks satisfy CI gate ([#54](https://github.com/MythEclipse/pr-agent-server/issues/54)) ([3a0f36f](https://github.com/MythEclipse/pr-agent-server/commit/3a0f36f73e34a834779a667d2860ad6d3e3505ac))

## [1.18.8](https://github.com/MythEclipse/pr-agent-server/compare/v1.18.7...v1.18.8) (2026-12-20)

## [1.18.7](https://github.com/MythEclipse/pr-agent-server/compare/v1.18.6...v1.18.7) (2026-12-20)

## [1.18.6](https://github.com/MythEclipse/pr-agent-server/compare/v1.18.5...v1.18.6) (2026-12-20)


### Bug Fixes

* **github:** accept PKCS[#1](https://github.com/MythEclipse/pr-agent-server/issues/1) GitHub App private keys ([#51](https://github.com/MythEclipse/pr-agent-server/issues/51)) ([2d9ba33](https://github.com/MythEclipse/pr-agent-server/commit/2d9ba3324b1f37fa819b4379da6b629c6b2801fd))

## [1.18.5](https://github.com/MythEclipse/pr-agent-server/compare/v1.18.4...v1.18.5) (2026-12-20)


### Bug Fixes

* **auth:** serve Google callback on the legacy /api/auth/callback path ([#50](https://github.com/MythEclipse/pr-agent-server/issues/50)) ([693815f](https://github.com/MythEclipse/pr-agent-server/commit/693815f455c66d09e19eb370e32f6542ec8caff7))

## [1.18.4](https://github.com/MythEclipse/pr-agent-server/compare/v1.18.3...v1.18.4) (2026-12-20)


### Bug Fixes

* **server:** trust the production domain and loopback hosts ([#49](https://github.com/MythEclipse/pr-agent-server/issues/49)) ([29f79eb](https://github.com/MythEclipse/pr-agent-server/commit/29f79eb7d1baf34067733f243107fce3a488cdb7))

## [1.18.3](https://github.com/MythEclipse/pr-agent-server/compare/v1.18.2...v1.18.3) (2026-12-20)


### Bug Fixes

* **deploy:** bind the server explicitly to 127.0.0.1:4023 ([#48](https://github.com/MythEclipse/pr-agent-server/issues/48)) ([b3858e2](https://github.com/MythEclipse/pr-agent-server/commit/b3858e2c56646a6f2246311899287073c23e8afd))

## [1.18.2](https://github.com/MythEclipse/pr-agent-server/compare/v1.18.1...v1.18.2) (2026-12-20)

## [1.18.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.18.0...v1.18.1) (2026-12-20)


### Bug Fixes

* integrate worker pr/ops/sync clusters, worker CLI and compile cleanly ([#46](https://github.com/MythEclipse/pr-agent-server/issues/46)) ([ba56a42](https://github.com/MythEclipse/pr-agent-server/commit/ba56a4226df2abee975bc5c685cedaafa4be5fee))

# [1.18.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.17.4...v1.18.0) (2026-12-20)


### Features

* migrate pr-agent-server to a single Laravel for Rust crate ([#42](https://github.com/MythEclipse/pr-agent-server/issues/42)) ([08d6e3d](https://github.com/MythEclipse/pr-agent-server/commit/08d6e3d927538b60fb2f55204ea582e896a25c7f))

## [1.17.4](https://github.com/MythEclipse/pr-agent-server/compare/v1.17.3...v1.17.4) (2026-12-20)

## [1.17.3](https://github.com/MythEclipse/pr-agent-server/compare/v1.17.2...v1.17.3) (2026-12-19)


### Bug Fixes

* **disk:** reclaim the worker's own toolchain caches before refusing ([0d9d869](https://github.com/MythEclipse/pr-agent-server/commit/0d9d86924cebcfcc73de8941da8398106db4e18a))

## [1.17.2](https://github.com/MythEclipse/pr-agent-server/compare/v1.17.1...v1.17.2) (2026-12-18)


### Bug Fixes

* **worker:** disambiguate the cargo parent move when the lock holds several copies ([22a548b](https://github.com/MythEclipse/pr-agent-server/commit/22a548b9e86da33978674e1a0bcbda32cfa49fe3))

## [1.17.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.17.0...v1.17.1) (2026-12-18)


### Bug Fixes

* **worker:** fetch the base branch into a remote-tracking ref on shallow clones ([d7245e9](https://github.com/MythEclipse/pr-agent-server/commit/d7245e91dc7e68928a1180e6dbc7518cee9b8e2b))

# [1.17.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.16.0...v1.17.0) (2026-12-18)


### Features

* **web:** redesign dashboard with live polling and safe markdown rendering ([1f0386d](https://github.com/MythEclipse/pr-agent-server/commit/1f0386dc4401b83a0731785bdcd552758ca9e637))
* **worker:** cache CI reads, bound rebase retries, and support cargo repair ([607fa2d](https://github.com/MythEclipse/pr-agent-server/commit/607fa2dae1960d32ed50f565b1bb379a0c053a9e))

# [1.16.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.15.3...v1.16.0) (2026-12-18)


### Features

* **rebase:** implement waiting period before escalating Dependabot rebase requests ([a47542e](https://github.com/MythEclipse/pr-agent-server/commit/a47542ed21ead5b880e4c9e00ad474e680ef7bd8))

## [1.15.3](https://github.com/MythEclipse/pr-agent-server/compare/v1.15.2...v1.15.3) (2026-12-18)


### Bug Fixes

* **worker:** waive suite requirement when repo has no PR CI workflows ([a4b3b3d](https://github.com/MythEclipse/pr-agent-server/commit/a4b3b3d52fbf8a6a3d226fb1ec26c27540a96a7d))

## [1.15.2](https://github.com/MythEclipse/pr-agent-server/compare/v1.15.1...v1.15.2) (2026-12-18)


### Bug Fixes

* auto-fix code quality ([f54787c](https://github.com/MythEclipse/pr-agent-server/commit/f54787cc03a972317ef6cf09b5394ba817bca44f))

## [1.15.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.15.0...v1.15.1) (2026-12-18)

# [1.15.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.14.5...v1.15.0) (2026-12-14)


### Features

* enhance CI triage and hygiene operations ([52fb5e7](https://github.com/MythEclipse/pr-agent-server/commit/52fb5e75ecbc1ee7acbb32ffd17e0a778b99784b))

## [1.14.5](https://github.com/MythEclipse/pr-agent-server/compare/v1.14.4...v1.14.5) (2026-12-14)


### Bug Fixes

* auto-fix code quality ([697f316](https://github.com/MythEclipse/pr-agent-server/commit/697f3169d45af51d10e4ee86acf611198512fb68))
* auto-fix code quality ([582354e](https://github.com/MythEclipse/pr-agent-server/commit/582354ed5dd7bda122ae7ba37455925800cf3bcf))

## [1.14.4](https://github.com/MythEclipse/pr-agent-server/compare/v1.14.3...v1.14.4) (2026-12-13)


### Bug Fixes

* **worker:** count an ambiguous cargo lockfile as manual, not failed ([#36](https://github.com/MythEclipse/pr-agent-server/issues/36)) ([5a6cbce](https://github.com/MythEclipse/pr-agent-server/commit/5a6cbce5eed09e61b03cf174382a570bbdee59c0))

## [1.14.3](https://github.com/MythEclipse/pr-agent-server/compare/v1.14.2...v1.14.3) (2026-12-13)


### Bug Fixes

* **worker:** stop counting blocked cargo fixes and lock contention as failures ([#35](https://github.com/MythEclipse/pr-agent-server/issues/35)) ([48fc88f](https://github.com/MythEclipse/pr-agent-server/commit/48fc88f7510de4580e50faf45e5db2bd54836743))

## [1.14.2](https://github.com/MythEclipse/pr-agent-server/compare/v1.14.1...v1.14.2) (2026-12-13)


### Bug Fixes

* **worker:** reclaim the per-run HERMES_HOME after every agent turn ([7cffa7c](https://github.com/MythEclipse/pr-agent-server/commit/7cffa7c3c73c4c5c7c2cb4d51fd81c29e45daceb))

## [1.14.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.14.0...v1.14.1) (2026-12-13)

# [1.14.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.13.15...v1.14.0) (2026-12-13)


### Features

* **worker:** run the AI-fix turn on Hermes Agent instead of Claude Code ([cba6b32](https://github.com/MythEclipse/pr-agent-server/commit/cba6b325d3379c5424a1273002b26353a019f239))

## [1.13.15](https://github.com/MythEclipse/pr-agent-server/compare/v1.13.14...v1.13.15) (2026-12-07)


### Bug Fixes

* **worker:** pin approvals and guard draft repairs and conflict budgets ([3b5caf2](https://github.com/MythEclipse/pr-agent-server/commit/3b5caf2b67d204c15cd6dc006cc99bdfeb65cd35))

## [1.13.14](https://github.com/MythEclipse/pr-agent-server/compare/v1.13.13...v1.13.14) (2026-12-07)


### Bug Fixes

* **history:** recover queued reviews without changing terminal outcomes ([438eadd](https://github.com/MythEclipse/pr-agent-server/commit/438eadd664fab0dc755db6f8efad4c609d2bf36f))
* **queue:** coalesce review deliveries and refill free slots ([0665129](https://github.com/MythEclipse/pr-agent-server/commit/0665129c472b203fa120c42a54bce998c7665833))

## [1.13.13](https://github.com/MythEclipse/pr-agent-server/compare/v1.13.12...v1.13.13) (2026-12-02)


### Bug Fixes

* **worker:** gate merges on review findings and bound repair attempts ([6879518](https://github.com/MythEclipse/pr-agent-server/commit/6879518e3797bf0e8e9a5d11ce7dc683a8d30fbb))

## [1.13.12](https://github.com/MythEclipse/pr-agent-server/compare/v1.13.11...v1.13.12) (2026-12-02)


### Bug Fixes

* **api:** an idle pooled connection must not kill the server ([#31](https://github.com/MythEclipse/pr-agent-server/issues/31)) ([cd848a8](https://github.com/MythEclipse/pr-agent-server/commit/cd848a844526096941e031006568a8fd3b91efec))

## [1.13.11](https://github.com/MythEclipse/pr-agent-server/compare/v1.13.10...v1.13.11) (2026-12-02)


### Bug Fixes

* **disk:** a missing workdir base must not crash every tick ([#30](https://github.com/MythEclipse/pr-agent-server/issues/30)) ([a0d5722](https://github.com/MythEclipse/pr-agent-server/commit/a0d5722ceb69961823f3ab9a9e73c4e203007aaa))

## [1.13.10](https://github.com/MythEclipse/pr-agent-server/compare/v1.13.9...v1.13.10) (2026-11-24)


### Bug Fixes

* **sync:** only install CodeQL where the scan can actually run ([#26](https://github.com/MythEclipse/pr-agent-server/issues/26)) ([4f4db85](https://github.com/MythEclipse/pr-agent-server/commit/4f4db85670e562c60a79c9a0854463d2ce36f395))

## [1.13.9](https://github.com/MythEclipse/pr-agent-server/compare/v1.13.8...v1.13.9) (2026-11-17)


### Bug Fixes

* **vuln:** a comma in the override key EMPTIED the lockfile, and the gate called it fixed ([a2e9792](https://github.com/MythEclipse/pr-agent-server/commit/a2e97920f82245b36471501ed4993b958977ea1c)), closes [MythEclipse/web1#24](https://github.com/MythEclipse/web1/issues/24)

## [1.13.8](https://github.com/MythEclipse/pr-agent-server/compare/v1.13.7...v1.13.8) (2026-11-17)


### Bug Fixes

* **ci-gate:** thread the PAT through the MERGE gate too — it was the one left out ([3b35e5e](https://github.com/MythEclipse/pr-agent-server/commit/3b35e5e6f3de914974b19a68777e3744ab995e34))

## [1.13.7](https://github.com/MythEclipse/pr-agent-server/compare/v1.13.6...v1.13.7) (2026-11-17)


### Bug Fixes

* **ci-gate:** read commit status with the owner PAT — the App has no `statuses` permission ([7967cdc](https://github.com/MythEclipse/pr-agent-server/commit/7967cdcefbebca820c7e0e52900e774e27ba14bf))

## [1.13.6](https://github.com/MythEclipse/pr-agent-server/compare/v1.13.5...v1.13.6) (2026-11-17)


### Bug Fixes

* **disk:** a non-zero du exit discarded the report it had already produced ([7acd1eb](https://github.com/MythEclipse/pr-agent-server/commit/7acd1ebfde6c17aa656b00661dd866573053dd18))

## [1.13.5](https://github.com/MythEclipse/pr-agent-server/compare/v1.13.4...v1.13.5) (2026-11-17)


### Bug Fixes

* **disk:** the consumer report was buried under its own permission errors ([d16d305](https://github.com/MythEclipse/pr-agent-server/commit/d16d30593fb8beeb899b1eeb0d5b4a3424006315))

## [1.13.4](https://github.com/MythEclipse/pr-agent-server/compare/v1.13.3...v1.13.4) (2026-11-17)


### Bug Fixes

* **sync:** emit double-quoted CodeQL languages so the generated file passes lint ([5a9bc33](https://github.com/MythEclipse/pr-agent-server/commit/5a9bc3333a34f95bb2c85d9459d3b548544d9e3a))

## [1.13.3](https://github.com/MythEclipse/pr-agent-server/compare/v1.13.2...v1.13.3) (2026-11-17)


### Bug Fixes

* **disk:** report where the space actually is, and stop claiming a cleanup that failed ([053ae89](https://github.com/MythEclipse/pr-agent-server/commit/053ae89ac35b483d0c9432b3d9e8ad89223120b2))

## [1.13.2](https://github.com/MythEclipse/pr-agent-server/compare/v1.13.1...v1.13.2) (2026-11-17)


### Bug Fixes

* **sync:** the CodeQL substitution was replacing the comment, not the matrix ([3257fd4](https://github.com/MythEclipse/pr-agent-server/commit/3257fd449c54a76bf91b78a8036be091b7b973c4))

## [1.13.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.13.0...v1.13.1) (2026-11-17)


### Bug Fixes

* **ops:** measure the disk that actually fills, and stop paging for a plan limit ([5009231](https://github.com/MythEclipse/pr-agent-server/commit/5009231cdeb1ddbfd45a7879a7b43d1f3f8bc46b))

# [1.13.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.12.15...v1.13.0) (2026-11-17)


### Features

* **ops:** automate the six jobs nobody owned ([47ada92](https://github.com/MythEclipse/pr-agent-server/commit/47ada92b209904b07645451c0d098d39399911c0))

## [1.12.15](https://github.com/MythEclipse/pr-agent-server/compare/v1.12.14...v1.12.15) (2026-11-17)


### Bug Fixes

* **worker:** name the one alert that no release can fix yet ([a817d57](https://github.com/MythEclipse/pr-agent-server/commit/a817d579367a77e1c789d1678b615e3392641f04))

## [1.12.14](https://github.com/MythEclipse/pr-agent-server/compare/v1.12.13...v1.12.14) (2026-11-17)


### Bug Fixes

* **worker:** the last four alerts were blocked by the tooling, not by a decision ([28452a4](https://github.com/MythEclipse/pr-agent-server/commit/28452a403af2a92b3f186f279465ddca56f5f45b))

## [1.12.13](https://github.com/MythEclipse/pr-agent-server/compare/v1.12.12...v1.12.13) (2026-11-17)


### Bug Fixes

* **worker:** force the vulnerable version instead of asking a human ([3e681e5](https://github.com/MythEclipse/pr-agent-server/commit/3e681e53d54cf7b0ef71137b63481c51380430f3))

## [1.12.12](https://github.com/MythEclipse/pr-agent-server/compare/v1.12.11...v1.12.12) (2026-11-17)


### Bug Fixes

* **history:** make `running` and `queued` mean what the dashboard says they mean ([f53c2f0](https://github.com/MythEclipse/pr-agent-server/commit/f53c2f042cde05ab1df6d58be447669c0205961a))

## [1.12.11](https://github.com/MythEclipse/pr-agent-server/compare/v1.12.10...v1.12.11) (2026-11-17)


### Bug Fixes

* **worker:** give the vuln fixer the composer and cargo it shells out to ([0c090d3](https://github.com/MythEclipse/pr-agent-server/commit/0c090d38892e470c586985419c4608953415ec56))

## [1.12.10](https://github.com/MythEclipse/pr-agent-server/compare/v1.12.9...v1.12.10) (2026-11-17)


### Bug Fixes

* **worker:** schedule the vulnerability pass that actually moves a version ([8d23950](https://github.com/MythEclipse/pr-agent-server/commit/8d239506b50880c484e1bea81fda7d353591c970))

## [1.12.9](https://github.com/MythEclipse/pr-agent-server/compare/v1.12.8...v1.12.9) (2026-11-17)

## [1.12.8](https://github.com/MythEclipse/pr-agent-server/compare/v1.12.7...v1.12.8) (2026-11-17)


### Bug Fixes

* close merge-gate holes and truncated-read lies in the worker ([91366c3](https://github.com/MythEclipse/pr-agent-server/commit/91366c3f10c0d2d1e86c65eda87b6a1da1f7497a))
* enforce post-fix review and CI gates and recover queue completion ([3bd01d2](https://github.com/MythEclipse/pr-agent-server/commit/3bd01d26a0e06b3255d02d34726b486268a64c05))
* enhance CI checks and improve branch naming for vulnerability fixes ([84bb948](https://github.com/MythEclipse/pr-agent-server/commit/84bb948d9c624f2ee4e7a8052583b01973b2fcb3))
* preserve sync verification and guard rollback with a head lease ([070aaa5](https://github.com/MythEclipse/pr-agent-server/commit/070aaa51d92232c40a4e9e58d13ba498050b0abc))
* restrict password provisioning and paginate fork discovery ([93331ce](https://github.com/MythEclipse/pr-agent-server/commit/93331ced81958cd0c92730843ef1b89eb24bf168))
* verify commit statuses and authenticate review notifications ([d8a8532](https://github.com/MythEclipse/pr-agent-server/commit/d8a853267452889ea780e0047b5aa9e2982f600c))

## [1.12.7](https://github.com/MythEclipse/pr-agent-server/compare/v1.12.6...v1.12.7) (2026-11-16)


### Bug Fixes

* **worker:** a no-push conflict run must not pin the head ([76202e6](https://github.com/MythEclipse/pr-agent-server/commit/76202e69d54d1495b8db1ba1314b616cd9ca6e22)), closes [MythEclipse/BotWa#29](https://github.com/MythEclipse/BotWa/issues/29) [#27](https://github.com/MythEclipse/pr-agent-server/issues/27)

## [1.12.6](https://github.com/MythEclipse/pr-agent-server/compare/v1.12.5...v1.12.6) (2026-11-16)


### Bug Fixes

* **worker:** the peer-conflict retry must keep the override route ([353bb5f](https://github.com/MythEclipse/pr-agent-server/commit/353bb5fbb510f885f7f506fe2a47c5e6bc025f72))

## [1.12.5](https://github.com/MythEclipse/pr-agent-server/compare/v1.12.4...v1.12.5) (2026-11-16)


### Bug Fixes

* **worker:** drop the literal tab from the indent regex ([8cbbc70](https://github.com/MythEclipse/pr-agent-server/commit/8cbbc7011284cd34ad542fc3b4b930bd78addc8a))
* **worker:** keep package.json's own indentation when adding an override ([ea7ba64](https://github.com/MythEclipse/pr-agent-server/commit/ea7ba6407c8956153beaba2ca868dea0c3e9d0f4))

## [1.12.4](https://github.com/MythEclipse/pr-agent-server/compare/v1.12.3...v1.12.4) (2026-11-16)


### Bug Fixes

* **worker:** never move a direct dependency backwards ([a62bf9a](https://github.com/MythEclipse/pr-agent-server/commit/a62bf9a748bd9eeabaeaa2579629dbd25d2f3d33))

## [1.12.3](https://github.com/MythEclipse/pr-agent-server/compare/v1.12.2...v1.12.3) (2026-11-16)


### Bug Fixes

* **worker:** pin a TRANSITIVE npm advisory with overrides, not by promoting it ([b186ab1](https://github.com/MythEclipse/pr-agent-server/commit/b186ab153909aa9a80ada345d92031d8e31f8d72))

## [1.12.2](https://github.com/MythEclipse/pr-agent-server/compare/v1.12.1...v1.12.2) (2026-11-16)


### Bug Fixes

* **worker:** separate "a human must decide" from "the run is broken" ([cf85db8](https://github.com/MythEclipse/pr-agent-server/commit/cf85db8a658c4e97abd5fa3940c811e45f976ecc))

## [1.12.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.12.0...v1.12.1) (2026-11-16)


### Bug Fixes

* **worker:** retry an npm peer conflict, and name a missing tool as a host problem ([1f93626](https://github.com/MythEclipse/pr-agent-server/commit/1f936267d593a12cf71d3e5417bd52817b666963))

# [1.12.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.11.11...v1.12.0) (2026-11-16)


### Features

* **worker:** make --fix-vulns actually fix, for every owned repo ([645072e](https://github.com/MythEclipse/pr-agent-server/commit/645072e62ec5b6c07cb5f315730b350b93b50cb1))

## [1.11.11](https://github.com/MythEclipse/pr-agent-server/compare/v1.11.10...v1.11.11) (2026-11-16)


### Bug Fixes

* **ci:** push the release commit before semantic-release pushes its tag ([c993f69](https://github.com/MythEclipse/pr-agent-server/commit/c993f6986d093b2b61f62955b85a37b3bf7e98a2))

## [1.11.10](https://github.com/MythEclipse/pr-agent-server/compare/v1.11.9...v1.11.10) (2026-11-16)


### Bug Fixes

* **worker,api:** harden review, queue and CI gates found by audit ([1847e26](https://github.com/MythEclipse/pr-agent-server/commit/1847e263b03768f8ec448a5939547b1acc09a857))

## [1.11.9](https://github.com/MythEclipse/pr-agent-server/compare/v1.11.8...v1.11.9) (2026-11-16)

## [1.11.8](https://github.com/MythEclipse/pr-agent-server/compare/v1.11.7...v1.11.8) (2026-11-15)


### Bug Fixes

* **worker:** merge a green, reviewed PR instead of rewriting it ([#19](https://github.com/MythEclipse/pr-agent-server/issues/19)) ([a25cfe4](https://github.com/MythEclipse/pr-agent-server/commit/a25cfe49875479b00881fb5e02d5384e6a93be2f))

## [1.11.7](https://github.com/MythEclipse/pr-agent-server/compare/v1.11.6...v1.11.7) (2026-11-12)


### Bug Fixes

* **api:** prevent duplicate persistent review comments and package bump rows ([530d550](https://github.com/MythEclipse/pr-agent-server/commit/530d550397a4494278b9b41e9c3f24c242c4700c))

## [1.11.6](https://github.com/MythEclipse/pr-agent-server/compare/v1.11.5...v1.11.6) (2026-11-12)


### Bug Fixes

* auto-fix code quality ([38dd457](https://github.com/MythEclipse/pr-agent-server/commit/38dd45716323ec98e1a12fa95e9b286117d64920))

## [1.11.5](https://github.com/MythEclipse/pr-agent-server/compare/v1.11.4...v1.11.5) (2026-11-12)


### Bug Fixes

* **scan:** paginate the PR fan-out — 21 of 51 repositories were never scanned ([#18](https://github.com/MythEclipse/pr-agent-server/issues/18)) ([748b7fc](https://github.com/MythEclipse/pr-agent-server/commit/748b7fc3ff4f1898623cdd4080737b2b04091229))

## [1.11.4](https://github.com/MythEclipse/pr-agent-server/compare/v1.11.3...v1.11.4) (2026-11-12)


### Bug Fixes

* **pr:** escalate a stuck Dependabot bump rebase -> recreate -> close ([#17](https://github.com/MythEclipse/pr-agent-server/issues/17)) ([88792d2](https://github.com/MythEclipse/pr-agent-server/commit/88792d2210a324ce246ceb457eee54791c5734a3)), closes [#16](https://github.com/MythEclipse/pr-agent-server/issues/16) [web1#20](https://github.com/web1/issues/20) [ML-Tapi#4](https://github.com/ML-Tapi/issues/4) [#5](https://github.com/MythEclipse/pr-agent-server/issues/5)

## [1.11.3](https://github.com/MythEclipse/pr-agent-server/compare/v1.11.2...v1.11.3) (2026-11-12)


### Bug Fixes

* **pr:** stop the queue stalling on the worker's own merge job and on conflicted bumps ([#16](https://github.com/MythEclipse/pr-agent-server/issues/16)) ([d10bfec](https://github.com/MythEclipse/pr-agent-server/commit/d10bfec9ec7abcf464a77355468c4b0f68ad2263)), closes [MythEclipse/ML-Tapi-Bukan-Mobile-Legends#4](https://github.com/MythEclipse/ML-Tapi-Bukan-Mobile-Legends/issues/4) [#5](https://github.com/MythEclipse/pr-agent-server/issues/5)

## [1.11.2](https://github.com/MythEclipse/pr-agent-server/compare/v1.11.1...v1.11.2) (2026-11-11)


### Bug Fixes

* **timer:** stop the 5-minute loop from dying silently on restart ([9323a0d](https://github.com/MythEclipse/pr-agent-server/commit/9323a0d9cdfd4dd516a56b169bbf24a35a8ece85))

## [1.11.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.11.0...v1.11.1) (2026-11-11)


### Bug Fixes

* **worker:** a signal death is not a verdict on the branch ([6f24920](https://github.com/MythEclipse/pr-agent-server/commit/6f24920e4279bcbbdf5c7d73ab3531e4f607aa0d))

# [1.11.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.10.4...v1.11.0) (2026-11-11)


### Features

* **vulns:** skip advisories that have no patched version ([a43b488](https://github.com/MythEclipse/pr-agent-server/commit/a43b488e7ee75cb3ef3980786c3fd2e6ef000d38))

## [1.10.4](https://github.com/MythEclipse/pr-agent-server/compare/v1.10.3...v1.10.4) (2026-11-11)


### Bug Fixes

* **lock:** let the nightly sync wait out a tick instead of dying on it ([a54bf3b](https://github.com/MythEclipse/pr-agent-server/commit/a54bf3b5de9da1f30b963dabe4b0f150143e9d9a))

## [1.10.3](https://github.com/MythEclipse/pr-agent-server/compare/v1.10.2...v1.10.3) (2026-11-11)


### Bug Fixes

* **vulns:** measure coverage against each repo's OWN config ([44e9f88](https://github.com/MythEclipse/pr-agent-server/commit/44e9f880c2b6af71b77813d345ab35dc4ce642f1))

## [1.10.2](https://github.com/MythEclipse/pr-agent-server/compare/v1.10.1...v1.10.2) (2026-11-11)


### Bug Fixes

* **vulns:** page the alerts endpoint by CURSOR — it rejects `?page=` ([c9ed47a](https://github.com/MythEclipse/pr-agent-server/commit/c9ed47ad3e8600f46fc4ad7ce485e4106e7dfe4e))

## [1.10.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.10.0...v1.10.1) (2026-11-11)


### Bug Fixes

* **vulns:** an unreadable repo is not a clean repo ([ab13582](https://github.com/MythEclipse/pr-agent-server/commit/ab1358295e8a32a2ee3b12c56a3d1ae378cc1518))

# [1.10.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.9.4...v1.10.0) (2026-11-11)


### Features

* **vulns:** make open advisories actionable, and stop under-counting them ([5eb5954](https://github.com/MythEclipse/pr-agent-server/commit/5eb59544690fcb595f02d888fadbf84b00863fac))

## [1.9.4](https://github.com/MythEclipse/pr-agent-server/compare/v1.9.3...v1.9.4) (2026-11-11)


### Bug Fixes

* **sync-hooks:** a dry run must not report "updated" ([ddfdfc9](https://github.com/MythEclipse/pr-agent-server/commit/ddfdfc9ca8d580aab50f4f9ad3c984f137102d8f))

## [1.9.3](https://github.com/MythEclipse/pr-agent-server/compare/v1.9.2...v1.9.3) (2026-11-11)


### Bug Fixes

* **sync-hooks:** honour --dry, and stop reporting "nothing to do" as failure ([acfd55e](https://github.com/MythEclipse/pr-agent-server/commit/acfd55e64ee2befba983c548527e82ec0f4289b4))

## [1.9.2](https://github.com/MythEclipse/pr-agent-server/compare/v1.9.1...v1.9.2) (2026-11-11)


### Bug Fixes

* **ci:** stop a comment from reading as an entrypoint invocation ([8743087](https://github.com/MythEclipse/pr-agent-server/commit/874308779e874f1bed37ba7edfd93ae2bfffb228))

## [1.9.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.9.0...v1.9.1) (2026-11-11)


### Bug Fixes

* **sync-hooks:** ship the templates the bundle resolves, and unblock the gate ([eb3ec44](https://github.com/MythEclipse/pr-agent-server/commit/eb3ec442be66c0a262b563a660b74ffda5754c3c))

# [1.9.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.8.8...v1.9.0) (2026-11-11)


### Features

* **ops:** sync dependabot vulnerability alerts and audit tooling ([9612ecd](https://github.com/MythEclipse/pr-agent-server/commit/9612ecd678a9c0cc7b81fe1df29e94f551a05ec0))

## [1.8.8](https://github.com/MythEclipse/pr-agent-server/compare/v1.8.7...v1.8.8) (2026-11-11)


### Bug Fixes

* **sync:** skip unmergeable forks configured via PR_AGENT_SYNC_SKIP_REPOS ([#13](https://github.com/MythEclipse/pr-agent-server/issues/13)) ([86c7a57](https://github.com/MythEclipse/pr-agent-server/commit/86c7a57fd1e93f85419a752ce2b0a8af0f1754be))

## [1.8.7](https://github.com/MythEclipse/pr-agent-server/compare/v1.8.6...v1.8.7) (2026-11-09)


### Bug Fixes

* **merge:** a 404 means the PR is gone, not refused ([#11](https://github.com/MythEclipse/pr-agent-server/issues/11)) ([5365094](https://github.com/MythEclipse/pr-agent-server/commit/5365094857de3a130d204e29ba114909bf2f4ff2)), closes [asepharyana/discord-forum-bridge#1](https://github.com/asepharyana/discord-forum-bridge/issues/1)

## [1.8.6](https://github.com/MythEclipse/pr-agent-server/compare/v1.8.5...v1.8.6) (2026-11-07)


### Bug Fixes

* **deps:** override the esbuild under core-utils to close Dependabot alert 1 ([acdcca8](https://github.com/MythEclipse/pr-agent-server/commit/acdcca8983e7303d7c1567c0596475e92c9b5c87))

## [1.8.5](https://github.com/MythEclipse/pr-agent-server/compare/v1.8.4...v1.8.5) (2026-11-06)


### Bug Fixes

* make /api/metrics actually move, and drop the duplicate health procedure ([5eef30e](https://github.com/MythEclipse/pr-agent-server/commit/5eef30ed32d96084bf70bab2966c94fb454c3b24))

## [1.8.4](https://github.com/MythEclipse/pr-agent-server/compare/v1.8.3...v1.8.4) (2026-11-06)


### Bug Fixes

* stop enqueueing reviews for closed PRs, and repair the /api/docs script ([7638a91](https://github.com/MythEclipse/pr-agent-server/commit/7638a917291c41c086b13e6a9fbc7920617ba0ad))

## [1.8.3](https://github.com/MythEclipse/pr-agent-server/compare/v1.8.2...v1.8.3) (2026-11-06)


### Bug Fixes

* **github:** read GH_TOKEN from the environment before shelling out to gh ([71f1180](https://github.com/MythEclipse/pr-agent-server/commit/71f11806fdf99fcae81acca85a1b945bb35d1e58))

## [1.8.2](https://github.com/MythEclipse/pr-agent-server/compare/v1.8.1...v1.8.2) (2026-11-06)


### Bug Fixes

* **merge:** merge with the PAT first, so the merge actually deploys ([abe9d50](https://github.com/MythEclipse/pr-agent-server/commit/abe9d50c3d573486ef3c153b0572a3e030ca2295))

## [1.8.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.8.0...v1.8.1) (2026-11-05)


### Bug Fixes

* **lint:** sort imports in pipeline.ts to unblock CI ([3073aae](https://github.com/MythEclipse/pr-agent-server/commit/3073aae4b37aeafbb2af449a8307cb519971c255))

# [1.8.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.7.1...v1.8.0) (2026-11-05)


### Features

* enhance Dependabot PR handling with CI status checks for merging ([3fdc4ad](https://github.com/MythEclipse/pr-agent-server/commit/3fdc4add452e9b34b12543634dab1b916e4c491a))

## [1.7.1](https://github.com/MythEclipse/pr-agent-server/compare/v1.7.0...v1.7.1) (2026-11-05)


### Bug Fixes

* update handling of Dependabot PRs to offer fixes when CI is red ([0de94b3](https://github.com/MythEclipse/pr-agent-server/commit/0de94b3928bc90097d6876dc3c533290070a91d4))

# [1.7.0](https://github.com/MythEclipse/pr-agent-server/compare/v1.6.9...v1.7.0) (2026-11-05)


### Features

* merge Dependabot PRs with passing CI without AI review ([f453d26](https://github.com/MythEclipse/pr-agent-server/commit/f453d267a045db43a663c2b9e2ca67d98b7c8609))

## [1.6.9](https://github.com/MythEclipse/pr-agent-server/compare/v1.6.8...v1.6.9) (2026-11-05)


### Bug Fixes

* **deploy:** restart the worker service, not just its timer ([7af42bf](https://github.com/MythEclipse/pr-agent-server/commit/7af42bfa4926f60242ca56e350bc3a39da1f02ba))

## [1.6.8](https://github.com/MythEclipse/pr-agent-server/compare/v1.6.7...v1.6.8) (2026-11-05)


### Bug Fixes

* **model:** default every PR-agent model to claude-sonnet-5-5 ([e7188ec](https://github.com/MythEclipse/pr-agent-server/commit/e7188ec36808e951c980b7cf1136f641f11940fb))

## [1.6.7](https://github.com/MythEclipse/pr-agent-server/compare/v1.6.6...v1.6.7) (2026-11-05)


### Bug Fixes

* **deps:** stop the auto-merge gate reading its own check run ([8f25b8b](https://github.com/MythEclipse/pr-agent-server/commit/8f25b8b8e784197aeea8140b77d1b1599e1e3889))

## [1.6.6](https://github.com/MythEclipse/pr-agent-server/compare/v1.6.5...v1.6.6) (2026-11-05)


### Bug Fixes

* **sync-hooks:** stop the CI gate reading its own check run ([253c897](https://github.com/MythEclipse/pr-agent-server/commit/253c897f23d54222f4b1cb9cd4ddc17ad8e66cab))

## [1.6.5](https://github.com/MythEclipse/pr-agent-server/compare/v1.6.4...v1.6.5) (2026-11-05)


### Bug Fixes

* **sync-hooks:** write to the primary account, not the mirror destination ([376beba](https://github.com/MythEclipse/pr-agent-server/commit/376beba95b551c8aea9b5153161aaec779c2fd3c))

## [1.6.4](https://github.com/MythEclipse/pr-agent-server/compare/v1.6.3...v1.6.4) (2026-11-05)


### Bug Fixes

* **sync-hooks:** install the auto-merge workflow where GitHub runs it ([1e93c9d](https://github.com/MythEclipse/pr-agent-server/commit/1e93c9d2ebe2dab633a087aa7f8267de01b2ee52))

## [1.6.3](https://github.com/MythEclipse/pr-agent-server/compare/v1.6.2...v1.6.3) (2026-11-01)

## [1.6.2](https://github.com/asepharyana/pr-agent-server/compare/v1.6.1...v1.6.2) (2026-10-30)


### Bug Fixes

* auto-fix code quality ([8a839dc](https://github.com/asepharyana/pr-agent-server/commit/8a839dc36e4c9952a616878b4d3f93497371001a))

## [1.6.1](https://github.com/asepharyana/pr-agent-server/compare/v1.6.0...v1.6.1) (2026-10-27)

# [1.6.0](https://github.com/asepharyana/pr-agent-server/compare/v1.5.11...v1.6.0) (2026-10-26)


### Bug Fixes

* auto-fix code quality ([39c1b06](https://github.com/asepharyana/pr-agent-server/commit/39c1b0618e29c791400ead54fd4731b6745a32ed))


### Features

* **worker:** cover the manager table and the lockfile dispatch with tests ([6efd455](https://github.com/asepharyana/pr-agent-server/commit/6efd455fde3a9a5ad010e979688f56c251dd2d4f))
* **worker:** repair the lockfile of every package manager, not just bun and uv ([6c172b1](https://github.com/asepharyana/pr-agent-server/commit/6c172b17e4f58bf56da882a2a7b2a3db308dfe85))

## [1.5.11](https://github.com/asepharyana/pr-agent-server/compare/v1.5.10...v1.5.11) (2026-10-26)

## [1.5.10](https://github.com/asepharyana/pr-agent-server/compare/v1.5.9...v1.5.10) (2026-10-26)


### Bug Fixes

* **worker:** rebase and retry when the PR branch moves mid-run ([07747e3](https://github.com/asepharyana/pr-agent-server/commit/07747e350fc93286ab2b255422b4b7373b1ce305)), closes [GMW#125](https://github.com/GMW/issues/125)

## [1.5.9](https://github.com/asepharyana/pr-agent-server/compare/v1.5.8...v1.5.9) (2026-10-26)


### Bug Fixes

* **ci:** keep the generated CHANGELOG out of biome's scope ([1760ced](https://github.com/asepharyana/pr-agent-server/commit/1760cedc4c3b9c1e82e642563a1e4fadf279b438))

## [1.5.8](https://github.com/asepharyana/pr-agent-server/compare/v1.5.7...v1.5.8) (2026-10-26)


### Bug Fixes

* **queue:** score the CURRENT review, and stop losing re-requests ([3d8ece9](https://github.com/asepharyana/pr-agent-server/commit/3d8ece920dd20697551976d42c622c93965a38da)), closes [hub#61](https://github.com/hub/issues/61)

## [1.5.7](https://github.com/asepharyana/pr-agent-server/compare/v1.5.6...v1.5.7) (2026-10-26)

### Bug Fixes

- auto-fix code quality ([fca53a2](https://github.com/asepharyana/pr-agent-server/commit/fca53a2ba75db1b13970f2e237f9c3a4277f4791))
- **deps:** move @moonrepo/cli to 2.6.4 — 2.6.3 never shipped its platform binaries ([0727f91](https://github.com/asepharyana/pr-agent-server/commit/0727f913c5a5ca06aa1e6fd130da665f2c4e805b))

## [1.5.6](https://github.com/asepharyana/pr-agent-server/compare/v1.5.5...v1.5.6) (2026-10-26)

### Bug Fixes

- **worker:** stop pinning a timeout, and refuse a bump that cannot install ([89b2338](https://github.com/asepharyana/pr-agent-server/commit/89b2338a5d844644df77cdbc8a1cb82a3c323fb2)), closes [hub#61](https://github.com/hub/issues/61)

## [1.5.5](https://github.com/asepharyana/pr-agent-server/compare/v1.5.4...v1.5.5) (2026-10-21)

### Bug Fixes

- **review:** collapse newlines inside rendered issue fields ([8cdfeb7](https://github.com/asepharyana/pr-agent-server/commit/8cdfeb70d64220660e60660f94f1d8c052d8c935))

## [1.5.4](https://github.com/asepharyana/pr-agent-server/compare/v1.5.3...v1.5.4) (2026-10-21)

### Bug Fixes

- **review:** stop publishing reviews that say nothing, and stop attributing them to a model that never ran ([b8fed30](https://github.com/asepharyana/pr-agent-server/commit/b8fed30e0b62bf6d4fcc38bdb7b79f7c6c470ef7))

## [1.5.3](https://github.com/asepharyana/pr-agent-server/compare/v1.5.2...v1.5.3) (2026-10-21)

### Bug Fixes

- auto-fix code quality ([69af158](https://github.com/asepharyana/pr-agent-server/commit/69af1583102dda97abbe1599746fd776bf089d8a))
- auto-fix code quality ([7f843c9](https://github.com/asepharyana/pr-agent-server/commit/7f843c9bb0a976b623eb2b5531a7be02129d4de8))
- auto-fix code quality ([4f89596](https://github.com/asepharyana/pr-agent-server/commit/4f89596c3bbf0308e0add5ac957972ca79ca335f))

## [1.5.2](https://github.com/asepharyana/pr-agent-server/compare/v1.5.1...v1.5.2) (2026-10-21)

### Bug Fixes

- auto-fix code quality [skip ci] ([fc3a670](https://github.com/asepharyana/pr-agent-server/commit/fc3a67043fc9c6878fa3ba08952f9f9e8efc1db8))
- **worker:** a green verdict requires a real suite, and the fix commit must run CI ([331a1f0](https://github.com/asepharyana/pr-agent-server/commit/331a1f0da9c40cf30f9adf0f62423d82eaa10b2f)), closes [#19](https://github.com/asepharyana/pr-agent-server/issues/19) [#19](https://github.com/asepharyana/pr-agent-server/issues/19)

## [1.5.1](https://github.com/asepharyana/pr-agent-server/compare/v1.5.0...v1.5.1) (2026-10-21)

### Bug Fixes

- auto-fix code quality [skip ci] ([5b7004d](https://github.com/asepharyana/pr-agent-server/commit/5b7004dc439645e62b512e870ff22bf890a5a0cc))

# [1.5.0](https://github.com/asepharyana/pr-agent-server/compare/v1.4.4...v1.5.0) (2026-10-21)

### Features

- **worker:** fix until CI is green, with the real failure in the prompt ([d8f8de1](https://github.com/asepharyana/pr-agent-server/commit/d8f8de1d9f1d28df934daade41c49f48dd675351)), closes [mcpedia#28](https://github.com/mcpedia/issues/28) [mcpedia#28](https://github.com/mcpedia/issues/28)

## [1.4.4](https://github.com/asepharyana/pr-agent-server/compare/v1.4.3...v1.4.4) (2026-10-21)

### Bug Fixes

- **web:** explain the empty review history instead of guessing ([2d0e72a](https://github.com/asepharyana/pr-agent-server/commit/2d0e72a30b8bd142f7e753c13cadab0d39b3d9bd))

## [1.4.3](https://github.com/asepharyana/pr-agent-server/compare/v1.4.2...v1.4.3) (2026-10-21)

### Bug Fixes

- **auth:** new sign-ins are admins, so Google login reaches a usable dashboard ([ecb905b](https://github.com/asepharyana/pr-agent-server/commit/ecb905b5cfba93d1b7fc07c3ca29c6496508ab78))

## [1.4.2](https://github.com/asepharyana/pr-agent-server/compare/v1.4.1...v1.4.2) (2026-10-21)

### Bug Fixes

- **auth:** stop the allowlist locking the admin out of their own dashboard ([e93aa65](https://github.com/asepharyana/pr-agent-server/commit/e93aa65fa7ce3e00817b8cd751625d22eb24dee1))

## [1.4.1](https://github.com/asepharyana/pr-agent-server/compare/v1.4.0...v1.4.1) (2026-10-21)

### Bug Fixes

- **web:** show why a Google sign-in failed instead of a blank form ([1ad092a](https://github.com/asepharyana/pr-agent-server/commit/1ad092a0da8637ffc40683d896dab293d990aeb1))

# [1.4.0](https://github.com/asepharyana/pr-agent-server/compare/v1.3.2...v1.4.0) (2026-10-21)

### Features

- **auth:** Google sign-in, gated by an email allowlist ([72dc68b](https://github.com/asepharyana/pr-agent-server/commit/72dc68bf25cb46b80f14b6719aad5b2e3d7c38ac))

## [1.3.2](https://github.com/asepharyana/pr-agent-server/compare/v1.3.1...v1.3.2) (2026-10-21)

### Bug Fixes

- **web:** show local time in the review history, and refresh without a reload ([96af3f6](https://github.com/asepharyana/pr-agent-server/commit/96af3f6161e5ec808e229e0d6c43defdd7597513))

## [1.3.1](https://github.com/asepharyana/pr-agent-server/compare/v1.3.0...v1.3.1) (2026-10-21)

### Bug Fixes

- **tools:** describe and improve threw away good retries, silently ([532b06c](https://github.com/asepharyana/pr-agent-server/commit/532b06cbf659ef1274447765c8a8ce293619acf1))

# [1.3.0](https://github.com/asepharyana/pr-agent-server/compare/v1.2.3...v1.3.0) (2026-10-21)

### Bug Fixes

- **llm:** the review never worked — model fabricated a tool call we never offered ([0c4d84d](https://github.com/asepharyana/pr-agent-server/commit/0c4d84d4f5d1e69072fdcf3c25796bc5172aa826))


### Features

- **review:** stop truncating at 128k, and disclose what was not analysed ([26ff77e](https://github.com/asepharyana/pr-agent-server/commit/26ff77e13ee4d9ddda4fa99d95d17a4876c6743c))

## [1.2.3](https://github.com/asepharyana/pr-agent-server/compare/v1.2.2...v1.2.3) (2026-10-21)

### Bug Fixes

- **api:** survive a failed history write, and set the public auth origin ([bb5521d](https://github.com/asepharyana/pr-agent-server/commit/bb5521d38b1c4cbdc7a39ecb764a586850661959))

## [1.2.2](https://github.com/asepharyana/pr-agent-server/compare/v1.2.1...v1.2.2) (2026-10-21)

### Bug Fixes

- **api:** build dist/seed.js, the only way an admin account can exist ([40ad56e](https://github.com/asepharyana/pr-agent-server/commit/40ad56ebd8810f97acf8e97a9979a5e3903c2db6))

## [1.2.1](https://github.com/asepharyana/pr-agent-server/compare/v1.2.0...v1.2.1) (2026-10-21)

### Bug Fixes

- **web:** stop the dashboard rendering a blank white page ([9729398](https://github.com/asepharyana/pr-agent-server/commit/9729398db78a1ed5551ecf9a035a89d2347922ef))

# [1.2.0](https://github.com/asepharyana/pr-agent-server/compare/v1.1.13...v1.2.0) (2026-10-21)

### Bug Fixes

- **api:** honour the coalesced rerun the db queue promised ([98e1234](https://github.com/asepharyana/pr-agent-server/commit/98e12347d70cf2f7950b23815f5becd8e9676a25))
- **api:** stop the webhook dropping a queued job onto the floor ([d3dd8a7](https://github.com/asepharyana/pr-agent-server/commit/d3dd8a75e9ff70d59ecf7134e6da29483defbe8f))
- **worker:** make the notify tests wait for delivery, not for a resolution ([ecd2843](https://github.com/asepharyana/pr-agent-server/commit/ecd28437948a6887d57b9540320a80f42d39b075))
- **worker:** treat every non-passing CI conclusion as red ([d8cdd12](https://github.com/asepharyana/pr-agent-server/commit/d8cdd123d298af3e9c991e8ce2cb6998b6e42049))


### Features

- **api:** record review history — the dashboard has never had any ([3e43700](https://github.com/asepharyana/pr-agent-server/commit/3e43700e5f6c528f34e260f2f9b2d365dd7bd3eb))

## [1.1.13](https://github.com/asepharyana/pr-agent-server/compare/v1.1.12...v1.1.13) (2026-10-21)

### Bug Fixes

- auto-fix code quality [skip ci] ([ae75fa1](https://github.com/asepharyana/pr-agent-server/commit/ae75fa163aaa8a05b70f4176dc5afdec50db364d))

## [1.1.12](https://github.com/asepharyana/pr-agent-server/compare/v1.1.11...v1.1.12) (2026-10-20)

### Bug Fixes

- auto-fix code quality [skip ci] ([215c3e5](https://github.com/asepharyana/pr-agent-server/commit/215c3e588013b01eb615b14bd150cf2ab10125f3))

## [1.1.11](https://github.com/asepharyana/pr-agent-server/compare/v1.1.10...v1.1.11) (2026-10-19)

### Bug Fixes

- **worker:** stop the test suite posting to the live Discord channel ([132399c](https://github.com/asepharyana/pr-agent-server/commit/132399c18ce20e2fde99c4c8983fccea2a4a9461))

## [1.1.10](https://github.com/asepharyana/pr-agent-server/compare/v1.1.9...v1.1.10) (2026-10-19)

### Bug Fixes

- auto-fix code quality [skip ci] ([5be19b8](https://github.com/asepharyana/pr-agent-server/commit/5be19b8bd55ee8e14b3b182c56ef454ab69ecdab))

## [1.1.9](https://github.com/asepharyana/pr-agent-server/compare/v1.1.8...v1.1.9) (2026-10-19)

### Bug Fixes

- auto-fix code quality [skip ci] ([4284f69](https://github.com/asepharyana/pr-agent-server/commit/4284f695d10914dde56825ab4a45232cdef39acc))

## [1.1.8](https://github.com/asepharyana/pr-agent-server/compare/v1.1.7...v1.1.8) (2026-10-19)

## [1.1.7](https://github.com/asepharyana/pr-agent-server/compare/v1.1.6...v1.1.7) (2026-10-19)

### Bug Fixes

- **worker:** record the PUSHED head, so a landed fix stops re-inviting the agent ([92e8e45](https://github.com/asepharyana/pr-agent-server/commit/92e8e457b5ee80b580e6978160c85f7325a83372)), closes [hub#53](https://github.com/hub/issues/53) [GMW#114](https://github.com/GMW/issues/114)

## [1.1.6](https://github.com/asepharyana/pr-agent-server/compare/v1.1.5...v1.1.6) (2026-10-17)

### Bug Fixes

- **worker:** reclaim the prompt audits too — the leak beside the clone ([0be3963](https://github.com/asepharyana/pr-agent-server/commit/0be3963d057836158cb07de8e642df5ab55e27bf))

## [1.1.5](https://github.com/asepharyana/pr-agent-server/compare/v1.1.4...v1.1.5) (2026-10-17)

### Bug Fixes

- **worker:** the sweep's empty-scan guard switched it off exactly when it was needed ([4bb0edc](https://github.com/asepharyana/pr-agent-server/commit/4bb0edcfdcca856b229cc36e3ef0cdaf969e8f10))

## [1.1.4](https://github.com/asepharyana/pr-agent-server/compare/v1.1.3...v1.1.4) (2026-10-17)

### Bug Fixes

- **worker:** run the workdir sweep before the empty-queue return, with an age floor ([581fd3f](https://github.com/asepharyana/pr-agent-server/commit/581fd3f86543727684f15a4e34db235629d5f95a))

## [1.1.3](https://github.com/asepharyana/pr-agent-server/compare/v1.1.2...v1.1.3) (2026-10-17)

### Bug Fixes

- **worker:** sweep clone workdirs for closed PRs — the leak that filled /tmp ([4a5ed06](https://github.com/asepharyana/pr-agent-server/commit/4a5ed061f9044576d9fba43fce45012a12c5949c))

## [1.1.2](https://github.com/asepharyana/pr-agent-server/compare/v1.1.1...v1.1.2) (2026-10-17)

### Bug Fixes

- **ci:** gate deploy on github.ref, not event_name — a dispatch can target a branch ([81b3e58](https://github.com/asepharyana/pr-agent-server/commit/81b3e58dccd421aeb85240912d241c07f5b78a86))

## [1.1.1](https://github.com/asepharyana/pr-agent-server/compare/v1.1.0...v1.1.1) (2026-10-16)

### Bug Fixes

- auto-fix code quality [skip ci] ([054deff](https://github.com/asepharyana/pr-agent-server/commit/054deff1ba70f36965ced65a90f1687156a268dc))
- auto-fix code quality [skip ci] ([bea6fd7](https://github.com/asepharyana/pr-agent-server/commit/bea6fd75f7019086adff8a1a46b7eb04550a7ef4))

# [1.1.0](https://github.com/asepharyana/pr-agent-server/compare/v1.0.12...v1.1.0) (2026-10-16)

### Features

- **worker:** invert close policy — close human PRs, never close dependabot ([52c5110](https://github.com/asepharyana/pr-agent-server/commit/52c5110b3becee26b5c48c9ee40b2a3e8cd69847))

## [1.0.12](https://github.com/asepharyana/pr-agent-server/compare/v1.0.11...v1.0.12) (2026-10-16)

### Bug Fixes

- **worker:** count red-CI waits on human PRs too, not only dependabot ([fca1778](https://github.com/asepharyana/pr-agent-server/commit/fca1778f7629cfdcd553ec2c1abcd84bd5237d78)), closes [GMW#109](https://github.com/GMW/issues/109)

## [1.0.11](https://github.com/asepharyana/pr-agent-server/compare/v1.0.10...v1.0.11) (2026-10-16)

### Bug Fixes

- **worker:** size PRUNE_THRESHOLD to the scan, not to a round number ([70aab59](https://github.com/asepharyana/pr-agent-server/commit/70aab595eb9b35422795af7ee8901f13db884008))

## [1.0.10](https://github.com/asepharyana/pr-agent-server/compare/v1.0.9...v1.0.10) (2026-10-16)

### Bug Fixes

- **worker:** prune fix-state entries for PRs that are no longer open ([0ee066a](https://github.com/asepharyana/pr-agent-server/commit/0ee066ad56756b9cb9dd1e32ffb8f93a6664664a)), closes [23-#28](https://github.com/23-/issues/28)

## [1.0.9](https://github.com/asepharyana/pr-agent-server/compare/v1.0.8...v1.0.9) (2026-10-16)

### Bug Fixes

- **worker:** a no-commit "fix" must not lock the agent out forever ([200b3e9](https://github.com/asepharyana/pr-agent-server/commit/200b3e9556bc8293296549b6b9d3639ca4524f26)), closes [mcpedia#28](https://github.com/mcpedia/issues/28)

## [1.0.8](https://github.com/asepharyana/pr-agent-server/compare/v1.0.7...v1.0.8) (2026-10-15)

### Bug Fixes

- auto-fix code quality [skip ci] ([44204b2](https://github.com/asepharyana/pr-agent-server/commit/44204b214ba70a0cc05d616444db27642d66a070))

## [1.0.7](https://github.com/asepharyana/pr-agent-server/compare/v1.0.6...v1.0.7) (2026-10-15)

### Bug Fixes

- auto-fix code quality [skip ci] ([0a95622](https://github.com/asepharyana/pr-agent-server/commit/0a95622f0eb1055def1577e09d57d9eb1a0945b3))

## [1.0.6](https://github.com/asepharyana/pr-agent-server/compare/v1.0.5...v1.0.6) (2026-10-15)

### Bug Fixes

- **worker:** never approve a PR whose mergeability is unknown ([8b34c58](https://github.com/asepharyana/pr-agent-server/commit/8b34c58f6f17cfedc0bbc79b81bb872de4ff5f81))

## [1.0.5](https://github.com/asepharyana/pr-agent-server/compare/v1.0.4...v1.0.5) (2026-10-15)

### Bug Fixes

- **worker:** a merge 405 is not necessarily branch protection ([71dfa00](https://github.com/asepharyana/pr-agent-server/commit/71dfa00f1e97057287d38ba4e464c73719e59b9c)), closes [hub#46](https://github.com/hub/issues/46) [pr-agent-server#5](https://github.com/pr-agent-server/issues/5) [#7](https://github.com/asepharyana/pr-agent-server/issues/7)

## [1.0.4](https://github.com/asepharyana/pr-agent-server/compare/v1.0.3...v1.0.4) (2026-10-15)

### Bug Fixes

- **worker:** a transient gateway failure must not pin a PR forever ([f29427d](https://github.com/asepharyana/pr-agent-server/commit/f29427d4cb062e53af61d5b743c06fb81fece870)), closes [hub#46](https://github.com/hub/issues/46) [pr-agent-server#5](https://github.com/pr-agent-server/issues/5)

## [1.0.3](https://github.com/asepharyana/pr-agent-server/compare/v1.0.2...v1.0.3) (2026-10-14)

### Bug Fixes

- auto-fix code quality [skip ci] ([32c38fd](https://github.com/asepharyana/pr-agent-server/commit/32c38fd3b4981b17efed37c27e3e5437f0d903c3))
- auto-fix code quality [skip ci] ([262acc4](https://github.com/asepharyana/pr-agent-server/commit/262acc4068f6da3f26c978c0b879ea5d83486dd0))
- auto-fix code quality [skip ci] ([0d97c7d](https://github.com/asepharyana/pr-agent-server/commit/0d97c7d394e237d59f4ace13c4a79f6541e4896f))
- auto-fix code quality [skip ci] ([d6bc9a3](https://github.com/asepharyana/pr-agent-server/commit/d6bc9a3e535557b705d7d706ea186d2c8f9d5fd5))
- auto-fix code quality [skip ci] ([11e41d3](https://github.com/asepharyana/pr-agent-server/commit/11e41d3ff054fa8c095fce604fe40f6db0e3befc))
- auto-fix code quality [skip ci] ([6c22cfc](https://github.com/asepharyana/pr-agent-server/commit/6c22cfce5289f85dc8683c12f6179c6d777992c9))
- auto-fix code quality [skip ci] ([8ceca5e](https://github.com/asepharyana/pr-agent-server/commit/8ceca5e1c5b33a909ce60e65014ba224733647b0))
- auto-fix code quality [skip ci] ([1a501fe](https://github.com/asepharyana/pr-agent-server/commit/1a501fec1eeefd5d1f9aea76e20746efc3d8ab84))

## [1.0.2](https://github.com/asepharyana/pr-agent-server/compare/v1.0.1...v1.0.2) (2026-10-14)

### Bug Fixes

- auto-fix code quality [skip ci] ([0fa7f55](https://github.com/asepharyana/pr-agent-server/commit/0fa7f55de12db25436b8a217515411286a4860c0))

## [1.0.1](https://github.com/asepharyana/pr-agent-server/compare/v1.0.0...v1.0.1) (2026-10-14)

# 1.0.0 (2026-10-14)

### Bug Fixes

- **api:** let the migrate step run without unrelated secrets ([19048a3](https://github.com/asepharyana/pr-agent-server/commit/19048a39486bfe3d402c13bf1eca9f2b9b21b839))
- **api:** never let the SPA catch-all answer an /api/* path ([9113417](https://github.com/asepharyana/pr-agent-server/commit/9113417056fa1a266c94619d18bdcd11de5d292c))
- **ci:** fetch full history so moon can resolve the base branch on PRs ([1f18087](https://github.com/asepharyana/pr-agent-server/commit/1f1808728b5b5cde5699a7808d4aad7ca8a4d94f))
- **ci:** never read an unreadable check-runs reply as "no CI configured" ([08f4c51](https://github.com/asepharyana/pr-agent-server/commit/08f4c51f77eb487945ea7045ae3c93025fa5acce))
- **ci:** pin moon as a devDependency so the runner resolves it ([fca37cb](https://github.com/asepharyana/pr-agent-server/commit/fca37cb941c3018ccbeaf527699939624d480449))
- **ci:** robust SSH key handling (base64/raw) + validation ([7ae7b66](https://github.com/asepharyana/pr-agent-server/commit/7ae7b6662d7b870fc6f1df7f45c0bc5c765f2082))
- **ci:** verify moon through pnpm exec, not a bare shell ([71dd4a4](https://github.com/asepharyana/pr-agent-server/commit/71dd4a422172fa2c1d1aa82ce6747137b3aaf40e))
- **cli:** fallback to user-local private key + record analytics ([4fa7d8b](https://github.com/asepharyana/pr-agent-server/commit/4fa7d8b6d0bb79b7f816702ac8b067f430ece13d))
- **deploy-worker:** run the test gate as the invoking user, not pr-agent ([294e534](https://github.com/asepharyana/pr-agent-server/commit/294e534e5e4323a59f964b44543c2b5f8bd7e70e))
- **deploy:** make the deploy workflow actually able to deploy ([fc6d971](https://github.com/asepharyana/pr-agent-server/commit/fc6d971d57f5b737e2780b9eb18a82a5f9849a47))
- **deploy:** make the remote half work — sudo, node install, unit install ([6f5b2d9](https://github.com/asepharyana/pr-agent-server/commit/6f5b2d9337213470fce71a414a0c0632911a82bb))
- **deploy:** pass StrictHostKeyChecking to the scp and health-poll calls ([b4fb52b](https://github.com/asepharyana/pr-agent-server/commit/b4fb52b80fa3ec57cf6d69a58ef14717947e94de))
- **deploy:** refuse to ship a stale worker bundle ([2bf2874](https://github.com/asepharyana/pr-agent-server/commit/2bf2874f300d50ffba040229048f7711635fc7c4))
- **deploy:** run migrate.js through bws-exec so it sees DATABASE_URL ([4cfc4a2](https://github.com/asepharyana/pr-agent-server/commit/4cfc4a29a3b953814bf0185387dc531088ad51ea))
- **deploy:** scp the systemd unit, and sudo the worker half ([9a5bdfe](https://github.com/asepharyana/pr-agent-server/commit/9a5bdfed6ace88e55ab2d9974bec8233a8d7f544))
- **deploy:** stop the legacy Bun server before starting the Node one ([2240d2f](https://github.com/asepharyana/pr-agent-server/commit/2240d2fe4ffe8593a5636b67b7b3154ef450d840))
- **deploy:** the worker has been running stateless since the cutover ([ce4e624](https://github.com/asepharyana/pr-agent-server/commit/ce4e624ddbb9ad2a38a1d6505f746fcab8fc800b))
- **discord:** review score scale is 0-100 not /10 ([3917437](https://github.com/asepharyana/pr-agent-server/commit/391743780d6d66edbbdab7a24bbccd1bf1e78feb))
- **discord:** strip HTML table markup from review notifications ([296f825](https://github.com/asepharyana/pr-agent-server/commit/296f8253476fb9004aacc05fdce8952d33632491))
- give the webhook the App key, and stop reporting failures as done ([d6b5f01](https://github.com/asepharyana/pr-agent-server/commit/d6b5f016ceaed8e80ffa3a243130da42f1d48e91)), closes [kbbi-api#7](https://github.com/kbbi-api/issues/7) [kbbi-api#8](https://github.com/kbbi-api/issues/8)
- health watchdog false 504s — Caddy header timeout + per-model logic ([2293428](https://github.com/asepharyana/pr-agent-server/commit/2293428421c352f7f3973ecfb10dc9f74ea1840e))
- health-check BWS token read as non-root cron user ([875ddfc](https://github.com/asepharyana/pr-agent-server/commit/875ddfcca96751ea2851a4fc4701dd815f0f3005))
- **health-check:** handle PermissionError on on-disk key file ([d516a0b](https://github.com/asepharyana/pr-agent-server/commit/d516a0b563ad1979068dd2590f601c3973f219cc))
- **health-check:** read key from on-disk file first, no BWS dependency ([ae5356a](https://github.com/asepharyana/pr-agent-server/commit/ae5356a4ead38970bf93c5af711f751029512d63))
- let a bad LLM body fall through to the next model ([93bf3c7](https://github.com/asepharyana/pr-agent-server/commit/93bf3c722cf86e25a625ce05aa91a02b01393572))
- monkey-patch litellm acompletion timeout 600s for 9router review diffs ([31f009b](https://github.com/asepharyana/pr-agent-server/commit/31f009bb89226481a660cf292e84e4b4a422b7fe))
- **nix:** add libstdc++ for tokenizers native dep ([09ed866](https://github.com/asepharyana/pr-agent-server/commit/09ed86652515f937870a197df41b16dee28b60c8))
- **nix:** restrict flake to x86_64-linux (nixpkgs 26.11 dropped darwin) ([081b2ad](https://github.com/asepharyana/pr-agent-server/commit/081b2ad4b57434f9af17b094aec8ae14d0eed6c3))
- parse PR-Agent analytics record-wrapped JSON format ([407819b](https://github.com/asepharyana/pr-agent-server/commit/407819b6470a65664d0bb6a2db9ca69794f90f72))
- pin autofix agent to claude-sonnet-5 via custom:9router provider ([0157029](https://github.com/asepharyana/pr-agent-server/commit/0157029da802e31203cf43d67d040c9ceaa3d78e))
- **pr:** say when a merge 403 had no owner PAT to retry with ([7342874](https://github.com/asepharyana/pr-agent-server/commit/7342874b94486126b0b62f1736b228bbf8a3359e))
- **pr:** stop the turn on an unknown CI gate, and call a 5xx merge a retry ([dde314e](https://github.com/asepharyana/pr-agent-server/commit/dde314e542de240f13d7b75f31ef818654da90ff))
- re-arm a failed review job, and restore the Discord channel ([f2340b8](https://github.com/asepharyana/pr-agent-server/commit/f2340b8081b13cc180138b0fc92a1198670a4682)), closes [#7](https://github.com/asepharyana/pr-agent-server/issues/7)
- repair instructions left stale by the move into apps/ ([c833a3c](https://github.com/asepharyana/pr-agent-server/commit/c833a3c5c1a2be06ab2183c955f48bb1be3cd296))
- repair two real LLM YAML shapes that killed reviews intermittently ([6c62ab9](https://github.com/asepharyana/pr-agent-server/commit/6c62ab9cb3289b680a93d3bc045432b803a1c66c))
- replace broken openai/auto fallback models with working 9router aliases ([06f3314](https://github.com/asepharyana/pr-agent-server/commit/06f331481906aae6e7b5128f6da16796fc875d94))
- restore auto-fix and auto-merge on two silent config bugs ([22a653e](https://github.com/asepharyana/pr-agent-server/commit/22a653ecffd6f3cd5326a018bac2d333aea64716))
- restore PR reviews, drop lost work, and unbreak the ops channel ([2bfd1cc](https://github.com/asepharyana/pr-agent-server/commit/2bfd1cc50a679336c3d1f2ca558c6944d2d678b2))
- route litellm via ANTHROPIC_API_* for 9router (no openai/ prefix) ([13156e7](https://github.com/asepharyana/pr-agent-server/commit/13156e76a53995fbbc4a4bc71e90b438536fbfc2))
- **scripts:** run the real suite in the worker deploy gate, and update docs ([7abb61e](https://github.com/asepharyana/pr-agent-server/commit/7abb61e7eb2947c2b45802973f32f21f3014aec5))
- **server:** parse-guard review, real Bun network errors, single-layer improve fallback ([22e4cfb](https://github.com/asepharyana/pr-agent-server/commit/22e4cfbc9c1900974abfadea22e0921628742760))
- **server:** re-queue a PR whose deduped webhook arrived mid-review ([f3585fb](https://github.com/asepharyana/pr-agent-server/commit/f3585fb032f8ce73732e3c812be9074d0564c822)), closes [owner/repo#pr](https://github.com/owner/repo/issues/pr)
- **server:** repoint e2e.ts to core/token after core/ extraction ([ef37a86](https://github.com/asepharyana/pr-agent-server/commit/ef37a86080e7b4528d63caefa048b1d320337635))
- **sync:** restore the pr-opened Discord post the port had dropped ([f59a88c](https://github.com/asepharyana/pr-agent-server/commit/f59a88cd78105c7e8c07a1ec1afbdb1f8435b055))
- **sync:** trim the commit detail, require a report port, make pr-path reachable ([8a7d48e](https://github.com/asepharyana/pr-agent-server/commit/8a7d48edfbdd4a69f88acfa0bc3409e934fc07c5))
- **test:** claim the test's own lock file, not the production one ([ae82ffe](https://github.com/asepharyana/pr-agent-server/commit/ae82ffe32461f0a4c880c5a1af4e881e700b835a))
- **tsconfig:** drop baseUrl, which TypeScript 7 removed ([57ef3bd](https://github.com/asepharyana/pr-agent-server/commit/57ef3bd563782cea2bcec8063dc2d1b34e1afd9c)), closes [#2](https://github.com/asepharyana/pr-agent-server/issues/2)
- unterminated triple-quote in setup_all.py secrets template ([e0e591a](https://github.com/asepharyana/pr-agent-server/commit/e0e591a63cdc3d25020d9f7fa3639af716ec3ed8))
- use 9router-compatible model names (claude-opus-5, no openai/ prefix) ([889a8d0](https://github.com/asepharyana/pr-agent-server/commit/889a8d0a8d4db938ee16c5b54ac55ec27d718d47))
- **web:** generate the route tree in the typecheck script ([c59ab43](https://github.com/asepharyana/pr-agent-server/commit/c59ab43bcf11882df80df24cea9c2a81074bc49c))
- **worker:** make a repeating failure escalate instead of looping forever ([09891b5](https://github.com/asepharyana/pr-agent-server/commit/09891b5051dbd8a067a36476dcbefd39ee9e2dfd)), closes [GMW#109](https://github.com/GMW/issues/109)
- **worker:** make the fix-state mutators persist like the Python ones ([3e2f40c](https://github.com/asepharyana/pr-agent-server/commit/3e2f40c0282060ed25f06f3d526dd96951f8c844))
- **worker:** make the Report suite hermetic and resolve its config at call time ([7e51933](https://github.com/asepharyana/pr-agent-server/commit/7e519339eedadcdcb4ffd32fc9fb7f1c47c7d038))
- **worker:** pure --dry runs + Claude Code MCP-server hang ([0653f6c](https://github.com/asepharyana/pr-agent-server/commit/0653f6c508487a522dd26b9b22c330514df26acb))
- **worker:** redact credentials from reported git errors ([80f12a8](https://github.com/asepharyana/pr-agent-server/commit/80f12a867e3f83642c4f48cb7f28801a2c2cdb56))
- **worker:** redact the agent snippet, keep Python's KeyError on a missing filename ([c862e39](https://github.com/asepharyana/pr-agent-server/commit/c862e396602c21863d26c49163be78ffd0195eca))
- **worker:** redact the gateway key from the success snippet too ([cc15d06](https://github.com/asepharyana/pr-agent-server/commit/cc15d060183b28c29cbe5eeb4b7b72dad2d8f675))
- **worker:** restore Python's three-way lockfile guard and its silent skip ([c9975ea](https://github.com/asepharyana/pr-agent-server/commit/c9975ead60971b8a43631278470034b7b1b99927))
- **worker:** resume the worktree instead of re-cloning from zero every attempt ([c6f7e5d](https://github.com/asepharyana/pr-agent-server/commit/c6f7e5d49b147baf1954751e934b33f91544b3dc))
- **worker:** retry a response whose body is truncated mid-stream ([1ba93f3](https://github.com/asepharyana/pr-agent-server/commit/1ba93f3a37d65bc421d9ef61a3cd7b11c3eda723))
- **worker:** send a provider slug the gateway can actually resolve ([c002d3e](https://github.com/asepharyana/pr-agent-server/commit/c002d3e1b61d804cfde9c76949858e3a1b84bcfe))
- **worker:** share TMP_BASE between the autofix and lockfix workdirs ([5eacae0](https://github.com/asepharyana/pr-agent-server/commit/5eacae01f88d5bdd393d185e38380bf01eb4c212))
- **worker:** typecheck the test suite and fail a missing key cleanly ([f603912](https://github.com/asepharyana/pr-agent-server/commit/f603912a931be4af054e5ee83a87c11a42964944))
- **worker:** unblock the PR queue — verdict parsing, prompt leaks, fix loop ([1ef9e02](https://github.com/asepharyana/pr-agent-server/commit/1ef9e029cb1e7ac677569ce15e33dcfa0e274078)), closes [GMW#109](https://github.com/GMW/issues/109) [GMW#109](https://github.com/GMW/issues/109)


### Features

- add dependabot config (npm) ([33928c7](https://github.com/asepharyana/pr-agent-server/commit/33928c78f5cff810a9c84726cb46ec6b6033ddec))
- add health watchdog, key auto-sync, analytics, Discord notifications, trivial-PR merge ([690f96a](https://github.com/asepharyana/pr-agent-server/commit/690f96aacbc6fef1c0edfedba8943ca3ba627e65))
- **api:** add oRPC, better-auth, and split the legacy routes onto Hono ([6b8ee80](https://github.com/asepharyana/pr-agent-server/commit/6b8ee805f769b5098e833fb9f9de8bb4b4dca25f))
- **api:** add Postgres + Drizzle, and make the review queue restart-safe ([653ffae](https://github.com/asepharyana/pr-agent-server/commit/653ffae840f0f9bfadcbdd016bc66f2f3b863e07))
- **api:** serve the SPA, expose OpenAPI, and fix the missing auth migration ([8027505](https://github.com/asepharyana/pr-agent-server/commit/802750550db07a35227943d5cd07fe54a482102c))
- **ops:** add PR queue worker with toolchain pin guard ([835552c](https://github.com/asepharyana/pr-agent-server/commit/835552c5cabf305723dfe7b98c4b30576c4ceb85))
- PR-Agent GitHub App server — sanitized source + Nix flake + CI deploy ([163a1ef](https://github.com/asepharyana/pr-agent-server/commit/163a1ef7abc11d88f9bd3c5e927c045ec295d6da))
- run the AI fix through the Claude Code CLI, not the Hermes gateway ([0cd4dd5](https://github.com/asepharyana/pr-agent-server/commit/0cd4dd586b49a357010c9974b78051fb37495e27)), closes [#4](https://github.com/asepharyana/pr-agent-server/issues/4)
- **server:** Bun/TypeScript re-implementation of PR review engine ([055501a](https://github.com/asepharyana/pr-agent-server/commit/055501aed1f922473de010033cbc48cc15b0d070)), closes [asepharyana/nextjs-template#19](https://github.com/asepharyana/nextjs-template/issues/19)
- **server:** in-process review queue with dedupe and concurrency cap ([1a6b92e](https://github.com/asepharyana/pr-agent-server/commit/1a6b92e2190aa97af96cdb6a4d0d77f44148c292))
- **server:** port /describe and /improve tools + real analytics ([608b52a](https://github.com/asepharyana/pr-agent-server/commit/608b52a0e5dc09c927de6e515735f4e07ea1b11c)), closes [#19](https://github.com/asepharyana/pr-agent-server/issues/19)
- **server:** production cut-over to Bun — notify_review, setup/callback, key resolution ([bc69998](https://github.com/asepharyana/pr-agent-server/commit/bc69998d8e27ed0c492d7a33232ecb8048ea75f0))
- update models to claude-opus-5/sonnet-5/haiku-4-5-20251001 (tested live on 9router) ([017656d](https://github.com/asepharyana/pr-agent-server/commit/017656d97b19d6d79bdb27a00d079b021da15505))
- **web:** add the review history browser ([76a24be](https://github.com/asepharyana/pr-agent-server/commit/76a24bea1983918ae42fc4d340fffa8a1f32e2e0))
- **worker:** cut over to the Bun worker, deployed as a systemd timer ([91e7479](https://github.com/asepharyana/pr-agent-server/commit/91e74792aebf8ba4a3f61c2ea792a9858e7008c7))
- **worker:** drive Hermes gateway API server instead of claude -p ([99d47c8](https://github.com/asepharyana/pr-agent-server/commit/99d47c8ff884e4b1367ff6ad63cfc2bda83d6804))
- **worker:** git helpers with push-url strategy and error classification ([51195d0](https://github.com/asepharyana/pr-agent-server/commit/51195d08909cf729d49af77113f4a612b3ad1734))
- **worker:** github api client with RS256 jwt, retry and token cache ([1cc7d52](https://github.com/asepharyana/pr-agent-server/commit/1cc7d52da2bbb4163f3bb4e9c3ae06b6f12f1c21))
- **worker:** hermes api client and discord ops notifier ([b631179](https://github.com/asepharyana/pr-agent-server/commit/b63117910f7a461efb7585a9f530b9b845d6f589))
- **worker:** lockfile fixes, ai autofix and merge actions ([10b80e4](https://github.com/asepharyana/pr-agent-server/commit/10b80e49a2db782518a4ebe6b45671568363d7a3))
- **worker:** migrate pr-ops-notifier to ops/syncHooks (ts) ([9398642](https://github.com/asepharyana/pr-agent-server/commit/93986422c75d47875ef7f0c7f33553c8ec78acca))
- **worker:** per-fork session header + 3600s sync timeout + merge salvage ([66b567a](https://github.com/asepharyana/pr-agent-server/commit/66b567a6bcf078d6bc869084f47e3dac103262f3))
- **worker:** per-pr pipeline, tick runner and CLI flags ([4c42890](https://github.com/asepharyana/pr-agent-server/commit/4c428906fa3f7bceedfb7d5de388449143bf8806))
- **worker:** pr scan, review trigger, safety, ci and toolchain pins ([42cb809](https://github.com/asepharyana/pr-agent-server/commit/42cb809e496179de376e83642e5762c095009628))
- **worker:** scaffold TS worker with lock, state and report ([758d7ca](https://github.com/asepharyana/pr-agent-server/commit/758d7ca8270be3ede240a4a71d056628711a4682))
- **worker:** skip-on-error no loop + conflict auto-fix + deduped notif ([1dc4d09](https://github.com/asepharyana/pr-agent-server/commit/1dc4d098fa304eaf747d980c71fe963ade2a2dac))
- **worker:** upstream fork auto-sync — pull+merge fork repos hourly ([c48adea](https://github.com/asepharyana/pr-agent-server/commit/c48adea6c35f9a774e51cd4c614a7c0bc9f67d1a))
- **worker:** upstream fork sync with salvage, protected-pr path and ci revert ([f765ce4](https://github.com/asepharyana/pr-agent-server/commit/f765ce438e465e4c4d9ba95248ac97e5795ee161))
- **worker:** wire the fork-config sync to a gated CLI mode ([1064879](https://github.com/asepharyana/pr-agent-server/commit/1064879d94ec6af661ea6b2c2a2a03f5443f4110))

# Changelog

All notable changes to pr-agent-server are documented here.
Versions follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html)
and are derived automatically from
[Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/).
