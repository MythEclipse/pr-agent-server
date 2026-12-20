// biome-ignore-all lint/suspicious/noExplicitAny: the agent's own output is untyped text
/**
 * Hermes Agent — the AI-fix and upstream-sync engine.
 *
 * MIGRATED FROM THE CLAUDE CODE CLI (2026-12-13). This used to spawn the
 * `claude` binary with `-p … --dangerously-skip-permissions`. It now runs
 * Hermes Agent in-process through `hermes-driver.py`, which imports Hermes'
 * `AIAgent` and drives one turn.
 *
 * WHY THE DRIVER RATHER THAN THE `hermes` CLI
 * - EVERY CLI headless path needs a GATEWAY DAEMON. `-z`, `chat -q`,
 *   `chat --oneshot` and `chat --query-file` all route the turn through
 *   `hermes_cli.gateway_chat_startup.launch_gateway_chat`, and the classic CLI
 *   builds a `GatewayAgent`. A host already running Hermes as a service
 *   refuses a second gateway ("One gateway per host serves every profile"),
 *   and a private HERMES_HOME cannot reserve the profiles the live gateway
 *   owns. Probed 2026-12-13: every CLI variant answered `Gateway could not
 *   start`, while importing `AIAgent` directly ran the turn with no gateway.
 *   That is the same reasoning that removed the gateway from this path in
 *   2026-10-13 — a hidden long-running dependency that can be down or
 *   misconfigured independently of the worker.
 * - THE CLI EXIT CODE CANNOT CARRY THE CONTRACT. `hermes` exits 0 both when a
 *   turn hits its iteration cap (it returns a model-written summary) and when
 *   the provider rejects the credential. Claude Code exited non-zero in both
 *   cases, so the old `code !== 0` arm was the whole failure story. The driver
 *   returns a JSON result instead, and `turn_exit_reason ==
 *   max_iterations_reached(N/N)` is what makes a capped turn visible.
 *
 * THE TWO INVARIANTS THIS FILE EXISTS TO KEEP
 *
 * 1. IT MUST NOT RUN AS ROOT. The agent runs unattended with no prompts, which
 *    is exactly why it must not be privileged. The worker unit is
 *    `User=pr-agent` for this reason — do not "simplify" it to root.
 *    `assertNotRoot` turns a root regression into a clear failure instead of a
 *    puzzling refusal from a tool.
 *
 * 2. THE AGENT MUST NOT PUSH. The worker validates the agent's commits and
 *    pushes them itself, so a pushing agent can put unvalidated code on a
 *    branch. That boundary lives in the prompt (`buildAiFixPrompt`) and is
 *    enforced by `runAiFix` refusing to trust the agent's own claim.
 *
 * NON-INTERACTIVE BY CONSTRUCTION: no TTY, no stdin. The driver is spawned
 * with a spec file and writes its result to a file, so a tick that waits for a
 * human is impossible — there is nobody to prompt.
 */
import { accessSync, constants, readFileSync, rmSync, writeFileSync } from "node:fs"
import { dirname, join } from "node:path"
import { type ProcResult, spawnSyncCompat } from "./lib/proc.ts"

/**
 * Where the Hermes install root is expected, in priority order.
 *
 * The install root is the checkout containing `run_agent.py`, NOT the launcher
 * script. `PR_AGENT_HERMES_ROOT` wins so an install can be relocated without a
 * rebuild.
 */
export const HERMES_ROOT_CANDIDATES = [
	"/opt/hermes/hermes-agent",
	"/home/code/.hermes/hermes-agent",
	"/usr/local/lib/hermes-agent",
] as const

/**
 * Where the driver script lives, relative to this module.
 *
 * `esbuild` bundles every TS module into `dist/index.js`, so
 * `import.meta.dirname` is `dist/` in production. `build.mjs` copies
 * `hermes-driver.py` there beside the bundle — the same mechanism the sync-hook
 * templates use, and for the same reason: a Python file is data to esbuild.
 */
export const DRIVER_FILE = "hermes-driver.py"

/**
 * The OpenAI-compatible endpoint Hermes talks to.
 *
 * Hermes speaks the OpenAI shape (`{base}/v1`), unlike Claude Code's Anthropic
 * Messages API — so this is the `…/v1` form, matching the review path.
 */
export const DEFAULT_HERMES_BASE_URL = "https://9router.asepharyana.my.id/v1"

/**
 * The model. Overridable with `PR_AGENT_HERMES_MODEL` so a different install
 * (or a cheaper fix pass) does not need a rebuild.
 */
export const DEFAULT_HERMES_MODEL = "claude-sonnet-5-5"

/** The agent's own tool loop cap. Hermes defaults to unlimited. */
export const AI_FIX_MAX_TURNS = 100

/** Python `SYNC_CLAUDE_TIMEOUT` (line 988) — conflict resolution + verification. */
export const SYNC_AGENT_TIMEOUT = 3600

/** Python `AI_FIX_TIMEOUT` (line 76) — seconds per PR, tools included. */
export const AI_FIX_TIMEOUT = 1800

/** Reported, never enforced here (the port kept it that way). */
export const SNIPPET_TAIL = 400
const DETAIL_HEAD = 300

/**
 * The toolsets the turn may use. `terminal` is the shell and `file` is
 * read/write/patch/search — everything a code-editing turn needs, and nothing
 * else. Deliberately narrow: a wider set (web, browser, skills) would let the
 * agent wander outside the worktree.
 */
export const HERMES_TOOLSETS = ["terminal", "file"] as const

/**
 * Notification credentials that must never reach the agent's child process.
 *
 * The agent is a code-editing turn, not an operator: it has no reason to post to
 * Discord, and the commands it runs inside a PR worktree are exactly the kind
 * that would. See `buildEnv` for the incident this encodes.
 *
 * `PR_AGENT_NOTIFY_URL` is included because it redirects the worker's own
 * `notifyReview`; leaving it set would let the agent aim that client at a host of
 * its choosing with the worker's identity.
 */
export const NOTIFY_ENV_VARS = [
	"DISCORD_WEBHOOK_URL",
	"DISCORD_ALERT_WEBHOOK_URL",
	"PR_AGENT_NOTIFY_URL",
] as const

/**
 * Ruling 5: byte-exact. This string tells the agent it is in a PR worktree and
 * that it must not push. It is asserted as a literal in the tests rather than
 * compared against a constant, which would be a tautology.
 *
 * It is passed to the driver as the turn's `system_message`, which is how the
 * no-push boundary survives a model that never reads the task prompt.
 */
export const AGENT_SYSTEM_PROMPT =
	"You are an autonomous coding agent inside a git worktree. Use your terminal and file tools to complete the task. Work ONLY inside the current working directory. Do NOT push."

export interface PostOptions {
	/** The git worktree the agent may edit. Also the driver's cwd. */
	workdir?: string
	/** Audit filename stem: `<label>.prompt.txt` is written beside the workdir. */
	label?: string
	timeoutSec?: number
	/** Continues a prior transcript (upstream sync). Unused by the driver. */
	sessionId?: string
}

export interface PostResult {
	ok: boolean
	/** Tail of the agent's output, for the report. Never contains a credential. */
	snippet: string
}

/** What the driver wrote to its result file. */
export type DriverResult = {
	ok: boolean
	completed?: boolean
	failed?: boolean
	partial?: boolean
	interrupted?: boolean
	apiCalls?: number | null
	error?: string | null
	failureReason?: string | null
	failureRetryable?: boolean | null
	turnExitReason?: string | null
	finalResponse?: string
	traceback?: string
}

/** What `AgentClient` needs from the outside world, so tests stay hermetic. */
export type Spawner = (
	argv: string[],
	opts: { cwd: string; timeoutMs: number; env: NodeJS.ProcessEnv },
) => ProcResult

/** The default spawner: the real binary, bounded, never throwing. */
const defaultSpawn: Spawner = (argv, opts) =>
	spawnSyncCompat(argv, { cwd: opts.cwd, timeout: opts.timeoutMs, env: opts.env })

export type AgentClientOptions = {
	/** Explicit python interpreter; otherwise the first candidate that exists. */
	python?: string
	/** Explicit Hermes install root; otherwise the first candidate that exists. */
	root?: string
	/** Explicit driver path; defaults to the copy beside the bundle. */
	driver?: string
	spawn?: Spawner
	timeoutSec?: number
	/** Bound on the agent's own tool loop. */
	maxTurns?: number
	model?: string
	baseUrl?: string
	/** Injection seam for the root guard, so the rule is testable. */
	isRoot?: () => boolean
}

/**
 * Root is refused because the agent runs unattended with no prompts, so fail
 * here with a message that names the cause instead of letting a tool print a
 * refusal the operator has to decode. `isRoot` is injected so this is testable.
 */
function assertNotRoot(isRoot: boolean): void {
	if (isRoot) {
		throw new Error(
			"Hermes Agent must not run as root: the turn is unattended with no approval prompts. " +
				"Run the worker as a non-root user (the unit is User=pr-agent); " +
				"do not work around this by running the driver as root.",
		)
	}
}

/**
 * The environment the driver needs.
 *
 * `SHELL=/bin/sh` matters: `pr-agent`'s passwd shell is `/usr/sbin/nologin`, and
 * the agent's terminal tool spawns `$SHELL`, so without this every command exits
 * 1 with no output and the agent concludes it cannot do anything.
 *
 * The `PATH` is explicit and minimal. Cron gives a scrubbed environment where
 * `git` is not on the PATH, and the agent's whole task is git.
 *
 * NOTIFICATION CREDENTIALS ARE WITHHELD. The agent runs project scripts inside
 * the PR worktree — `pnpm test` is the obvious one — and `...process.env` used
 * to hand it the live `DISCORD_WEBHOOK_URL`. On 2026-10-19 that produced 120
 * junk embeds in `#notif`: the worker's own suite posts to the ops webhook, its
 * hermeticity had an env-shaped hole, and the agent ran it with production
 * credentials. The agent never needs to post to Discord, so those variables are
 * dropped from the child environment entirely rather than merely overridden —
 * an override could be undone by the project's own dotenv loading, and a
 * `delete` cannot.
 *
 * `HERMES_HOME` IS PINNED PER RUN. A shared home would let two ticks share one
 * session store and one lock; the driver also runs with the operator's identity
 * files skipped, so the home is only scratch. The caller passes a per-run dir.
 */
const ALLOWED_INHERITED_ENV = [
	"USER",
	"LANG",
	"LC_ALL",
	"TZ",
	"TMPDIR",
	"XDG_CACHE_HOME",
	"XDG_CONFIG_HOME",
	"XDG_DATA_HOME",
	"CARGO_HOME",
	"RUSTUP_HOME",
	"NVM_DIR",
	"NODE_EXTRA_CA_CERTS",
	"SSL_CERT_FILE",
	"HTTP_PROXY",
	"HTTPS_PROXY",
	"NO_PROXY",
] as const

function buildEnv(opts: {
	hermesHome: string
	apiKey: string
	extra: NodeJS.ProcessEnv
}): NodeJS.ProcessEnv {
	const inherited: NodeJS.ProcessEnv = {}
	for (const key of ALLOWED_INHERITED_ENV) {
		if (process.env[key] !== undefined) inherited[key] = process.env[key]
	}
	const env: NodeJS.ProcessEnv = {
		...inherited,
		...opts.extra,
		PATH: "/opt/node/bin:/usr/local/bin:/usr/bin:/bin:/usr/local/sbin:/usr/sbin:/sbin",
		HOME: process.env.HOME || "/var/lib/pr-agent-server",
		SHELL: "/bin/sh",
		// Non-interactive: never prompt, never page, never colour-code.
		CI: "1",
		NO_COLOR: "1",
		TERM: "dumb",
		// The credential travels in the environment, never argv and never the
		// spec file: argv is world-readable in `ps`, and the spec is a file the
		// agent itself could read.
		PR_AGENT_HERMES_API_KEY: opts.apiKey,
		// Per-run scratch home. See the note above.
		HERMES_HOME: opts.hermesHome,
	}
	// A fix agent that can post to Discord is a notification leak with extra
	// steps: it runs arbitrary project commands, and any of them can notify.
	for (const key of NOTIFY_ENV_VARS) delete env[key]
	// Never inherit the worker's own run identity into the agent's turn.
	delete env.PR_AGENT_KEY_PATH
	return env
}

export class AgentClient {
	private readonly python: string | undefined
	private readonly root: string | undefined
	private readonly driver: string
	private readonly spawn: Spawner
	private readonly timeoutSec: number
	private readonly maxTurns: number
	private readonly model: string
	private readonly baseUrl: string
	/** Injected for the root guard; defaults to the real uid check. */
	private readonly isRoot: () => boolean

	constructor(opts: AgentClientOptions = {}) {
		this.python = opts.python
		this.root = opts.root
		this.driver = opts.driver ?? join(import.meta.dirname, DRIVER_FILE)
		this.spawn = opts.spawn ?? defaultSpawn
		this.timeoutSec = opts.timeoutSec ?? SYNC_AGENT_TIMEOUT
		this.maxTurns = opts.maxTurns ?? AI_FIX_MAX_TURNS
		this.model = opts.model ?? process.env.PR_AGENT_HERMES_MODEL ?? DEFAULT_HERMES_MODEL
		this.baseUrl = opts.baseUrl ?? process.env.PR_AGENT_HERMES_BASE_URL ?? DEFAULT_HERMES_BASE_URL
		this.isRoot =
			opts.isRoot ?? (() => typeof process.getuid === "function" && process.getuid() === 0)
	}

	/**
	 * Upstream-sync entry point — the same driver run, tagged with the fork it is
	 * reconciling.
	 *
	 * The driver has no notion of a "session" to continue, so this is `post` plus
	 * the `fork` label that the audit file and the report key off. Keeping it a
	 * separate method (rather than widening `PostOptions`) preserves the shape
	 * `sync/types.ts` declares and keeps the two call sites' contracts distinct.
	 */
	async runSync(opts: {
		workdir: string
		prompt: string
		label: string
		fork: string
		dry?: boolean
	}): Promise<PostResult> {
		return this.post(opts.prompt, {
			workdir: opts.workdir,
			label: opts.label,
			// Conflict resolution across a whole upstream history is the long pole,
			// so it gets the sync budget rather than the per-PR fix budget.
			timeoutSec: SYNC_AGENT_TIMEOUT,
		})
	}

	/**
	 * Run one agent turn to completion. Never throws: a cron tick must degrade,
	 * not crash, and every caller branches on `ok`.
	 */
	async post(prompt: string, opts: PostOptions = {}): Promise<PostResult> {
		const workdir = opts.workdir ?? process.cwd()
		const timeout = opts.timeoutSec ?? this.timeoutSec

		if (opts.workdir && opts.label) {
			// The prompt is written to disk so a failed run can be replayed by hand
			// with the exact same instructions.
			//
			// OUTSIDE the worktree, and this is load-bearing. `workdir` is the git
			// clone of the PR branch, and the prompt is written BEFORE the agent
			// runs — so the agent then sees an untracked `claude_pr_<n>.prompt.txt`
			// sitting in its working directory, and its own instruction is
			// `git add -A`. That `add -A` swept the audit file onto the PR branch:
			// 50+ commits titled `fix: auto-fix code quality [skip ci]` across
			// six PRs, each carrying a prompt file that has nothing to do with the
			// dependency bump it was fixing. The file also made `git status`
			// permanently dirty, so a later tick that legitimately found nothing
			// to change read as "the agent did nothing" and reported
			// `ran but no commit/push` forever.
			//
			// Writing beside the workdir instead keeps the audit trail without
			// putting it inside the tree the agent commits from.
			//
			// `node:path`'s `dirname`, not string surgery: `dirname("/tmp/wd/")`
			// is `/tmp`, where a trailing-slash strip followed by "remove the last
			// component" collapses the real parent one level too far. The worker
			// builds its paths by string concatenation, so a trailing separator is
			// a shape this can actually be handed.
			writeBestEffort(dirname(opts.workdir), `${opts.label}.prompt.txt`, prompt)
		}

		try {
			assertNotRoot(this.isRoot())
		} catch (e) {
			return { ok: false, snippet: `[INFRA] ${(e as Error).message}` }
		}

		const resolved = this.root ? { root: this.root } : resolveRoot()
		if ("error" in resolved) {
			return { ok: false, snippet: resolved.error }
		}
		const root = resolved.root

		const python = this.python ?? firstExistingPython(root)
		if (!python) {
			return {
				ok: false,
				snippet:
					`[INFRA] No Python interpreter for the Hermes install at ${root}. ` +
					"Expected the install's own venv interpreter or a system python3 that can import run_agent.",
			}
		}

		const apiKey = process.env.PR_AGENT_HERMES_API_KEY ?? ""
		if (!apiKey) {
			return {
				ok: false,
				snippet:
					"[INFRA] no Hermes credential in the worker environment. " +
					"Expected PR_AGENT_HERMES_API_KEY from Bitwarden (pr_agent_hermes_api_key).",
			}
		}

		// Scratch dirs beside the workdir, so they inherit its filesystem and are
		// swept with it. `hermesHome` is per-run: a shared one would let two ticks
		// share a session store and a lock.
		const stem = `${opts.label ?? "agent"}-${process.pid}-${Date.now()}`
		const scratch = dirname(workdir)
		const specPath = join(scratch, `${stem}.spec.json`)
		const resultPath = join(scratch, `${stem}.result.json`)
		const hermesHome = join(scratch, `${stem}.hermes`)

		const spec = {
			workdir,
			prompt,
			systemMessage: AGENT_SYSTEM_PROMPT,
			maxTurns: this.maxTurns,
			model: this.model,
			baseUrl: this.baseUrl,
			resultFile: resultPath,
			toolsets: [...HERMES_TOOLSETS],
			installRoot: root,
		}
		try {
			writeFileSync(specPath, JSON.stringify(spec))
		} catch (e) {
			return { ok: false, snippet: `[INFRA] cannot write the agent spec: ${errorText(e)}` }
		}

		const argv = [python, this.driver, specPath]
		const env = buildEnv({ hermesHome, apiKey, extra: {} })

		let r: ProcResult
		try {
			r = this.spawn(argv, { cwd: workdir, timeoutMs: timeout * 1000, env })
		} catch (e) {
			cleanup([specPath, resultPath, hermesHome])
			return { ok: false, snippet: `[INFRA] failed to launch ${python}: ${errorText(e)}` }
		}

		const output = `${r.stdout ?? ""}${r.stderr ?? ""}`.trim()

		if (r.exitedDueToTimeout) {
			cleanup([specPath, resultPath, hermesHome])
			return { ok: false, snippet: `[INFRA] Hermes Agent timed out after ${timeout}s` }
		}

		// The driver writes its result for every outcome it can observe, so a
		// missing file means the driver itself broke — a bad interpreter, a
		// syntax error, a killed process. The exit status carries that, and it is
		// the ONLY place the status is trusted: the agent's own failures (a
		// rejected credential, a capped turn) arrive as exit 0 with a result.
		const result = readResult(resultPath)
		cleanup([specPath, resultPath, hermesHome])

		if (!result) {
			const detail = output.replace(/\n/g, " ").slice(0, DETAIL_HEAD)
			const why = r.code === 0 ? "wrote no result" : `exited ${r.code}`
			return {
				ok: false,
				snippet: `[INFRA] Hermes Agent driver ${why}: ${detail || "(no output)"}`,
			}
		}

		if (!result.ok) {
			// The driver could not even start the turn: a missing key, an import
			// failure, a crash. `[INFRA]` because the branch had no say in it.
			const detail = (result.error ?? output).replace(/\n/g, " ").slice(0, DETAIL_HEAD)
			return { ok: false, snippet: `[INFRA] Hermes Agent could not run: ${detail}` }
		}

		// A REJECTED CREDENTIAL. Hermes reports it as a failed turn whose text
		// says the provider refused the key; the exit status is 0. Permanent, so
		// it must not be retried — the caller pins on this text.
		if (
			result.failureReason === "auth" ||
			/rejected your API key|API key required/i.test(result.error ?? "")
		) {
			return {
				ok: false,
				snippet:
					"[INFRA] Hermes Agent is not authenticated (the provider rejected PR_AGENT_HERMES_API_KEY). " +
					"Set pr_agent_hermes_api_key in Bitwarden.",
			}
		}

		// A CAPPED TURN IS NOT A SUCCESS, and this is the arm Claude Code gave us
		// for free: it exited non-zero with "Reached max turns". Hermes returns a
		// model-written summary and `completed: false`, so the reason string is
		// the signal. It is surfaced in the `[INFRA]` shape `isBudgetExhaustion`
		// recognises, which is what makes the worker retry-but-count rather than
		// pin the PR.
		if (/^max_iterations_reached/.test(result.turnExitReason ?? "")) {
			const detail = (result.finalResponse ?? "").replace(/\s+/g, " ").slice(0, DETAIL_HEAD)
			return {
				ok: false,
				snippet: `[INFRA] Hermes Agent reached its ${this.maxTurns}-turn budget: ${detail}`,
			}
		}

		if (result.failed || result.interrupted || result.partial) {
			const why = result.error ?? result.failureReason ?? result.turnExitReason ?? "turn failed"
			const detail = String(why).replace(/\n/g, " ").slice(0, DETAIL_HEAD)
			return { ok: false, snippet: `[INFRA] Hermes Agent turn failed: ${detail}` }
		}

		// `completed: false` with none of the flags above is the "unknown" shape:
		// the turn ended without a verdict. Treat it as a failure rather than
		// claiming the agent worked.
		if (!result.completed) {
			const detail = (result.finalResponse ?? output).replace(/\s+/g, " ").slice(0, DETAIL_HEAD)
			return {
				ok: false,
				snippet: `[INFRA] Hermes Agent turn did not complete: ${detail || "(no output)"}`,
			}
		}

		const said = result.finalResponse ?? ""
		return { ok: true, snippet: said.slice(-SNIPPET_TAIL).replace(/\s+/g, " ") }
	}
}

/**
 * The install root to use, or a reason it is unusable.
 *
 * `PR_AGENT_HERMES_ROOT` is honoured but NOT trusted blindly: an operator typo
 * must surface as "the path you named does not contain run_agent.py", not as a
 * confusing "no Python interpreter" from the next check. A silent acceptance
 * here is how a wrong path turns into a misleading failure two steps later.
 */
function resolveRoot(): { root: string } | { error: string } {
	const explicit = process.env.PR_AGENT_HERMES_ROOT
	if (explicit) {
		if (isReadableFile(join(explicit, "run_agent.py"))) return { root: explicit }
		return {
			error:
				`[INFRA] PR_AGENT_HERMES_ROOT is set to ${explicit}, but it does not contain a readable run_agent.py. ` +
				"It must point at the Hermes install root (the checkout holding run_agent.py), not the launcher script.",
		}
	}
	for (const c of HERMES_ROOT_CANDIDATES) {
		// `R_OK` on `run_agent.py` is the real test: the file must be readable BY
		// THIS USER, which is the whole difficulty — the worker runs as
		// `pr-agent` and cannot read `/home/code`, so a developer-local install is
		// invisible even though it exists.
		if (isReadableFile(join(c, "run_agent.py"))) return { root: c }
	}
	return {
		error:
			`[INFRA] Hermes Agent install not found (looked in ${HERMES_ROOT_CANDIDATES.join(", ")}). ` +
			"The worker runs as a user that cannot read /home/code, so the install must be readable by it " +
			"(set PR_AGENT_HERMES_ROOT to point elsewhere).",
	}
}

function isReadableFile(path: string): boolean {
	try {
		accessSync(path, constants.R_OK)
		return true
	} catch {
		return false
	}
}

/**
 * The interpreter to run the driver with.
 *
 * The install's own environment first: it carries Hermes' dependencies, and
 * `uv sync` puts it at `.venv`. Both the `.venv` and the older `venv` layouts
 * are probed, because the two names have both been used by this project's
 * tooling and a silent miss here reads as "no Python at all". A system
 * `python3` is the last resort, and the driver reports the import error plainly
 * when it cannot load `run_agent`.
 */
function firstExistingPython(root: string): string | undefined {
	const candidates = [
		join(root, ".venv", "bin", "python"),
		join(root, ".venv", "bin", "python3"),
		join(root, "venv", "bin", "python3"),
		"/usr/bin/python3",
	]
	for (const c of candidates) {
		try {
			accessSync(c, constants.X_OK)
			return c
		} catch {}
	}
	return undefined
}

/** Read the driver's result file, or undefined when it is absent/unparseable. */
function readResult(path: string): DriverResult | undefined {
	let text: string
	try {
		text = readFileSync(path, "utf8")
	} catch {
		return undefined
	}
	try {
		const parsed = JSON.parse(text)
		return typeof parsed === "object" && parsed !== null ? (parsed as DriverResult) : undefined
	} catch {
		return undefined
	}
}

/**
 * Remove the run's scratch files.
 *
 * `recursive` is REQUIRED, not belt-and-braces: the per-run `HERMES_HOME` is a
 * DIRECTORY, and `rmSync` on a directory without `recursive` throws EISDIR. The
 * catch would swallow that and the leak would survive a "fixed" deploy — one
 * measured sync run left 620M of provisioned toolchain behind this way.
 */
function cleanup(paths: string[]): void {
	for (const p of paths) {
		try {
			rmSync(p, { recursive: true, force: true })
		} catch {}
	}
}

/** Best-effort audit write; a failed audit must never fail the run. */
function writeBestEffort(dir: string, name: string, content: string): void {
	try {
		writeFileSync(`${dir}/${name}`, content)
	} catch {
		/* the prompt is a convenience, not a contract */
	}
}

/** `str(exc)` — an Error's own toString would add a redundant "Error:" prefix. */
function errorText(err: unknown): string {
	if (err instanceof Error) return err.message
	return String(err)
}
