/**
 * `AgentClient` — the Hermes Agent engine.
 *
 * MIGRATED FROM `claude-agent.test.ts` (2026-12-13). The assertions that still
 * matter are the same ones, restated against the new contract:
 *
 *   - the turn is non-interactive and carries the workdir;
 *   - the credential travels in the ENVIRONMENT, never on argv (argv is
 *     world-readable in `ps`);
 *   - the agent's own identity files and memory are skipped, because a probe
 *     with the defaults loaded the operator's SOUL rules and committed twice on
 *     its own while answering a coding instruction;
 *   - a failure is reported in the `[INFRA]` shape the pipeline classifies;
 *   - a capped turn is a FAILURE even though the driver exits 0;
 *   - the audit prompt file is written OUTSIDE the worktree.
 *
 * The spawner is injected, so none of this runs Python.
 */
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { dirname, join } from "node:path"
import { afterEach, describe, expect, test } from "vitest"

import {
	AGENT_SYSTEM_PROMPT,
	AgentClient,
	AI_FIX_MAX_TURNS,
	HERMES_ROOT_CANDIDATES,
	HERMES_TOOLSETS,
	NOTIFY_ENV_VARS,
	type Spawner,
	SYNC_AGENT_TIMEOUT,
} from "../src/hermes-agent.ts"

const dirs: string[] = []

afterEach(() => {
	for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true })
})

/** A workdir + a driver that writes the given result JSON, and records argv. */
function harness(result: unknown) {
	const base = mkdtempSync(join(tmpdir(), "hermes-agent-"))
	dirs.push(base)
	const workdir = join(base, "wd")
	const root = join(base, "hermes")
	writeFileSync(join(base, ".keep"), "")
	mkdirSync(workdir, { recursive: true })
	mkdirSync(root, { recursive: true })
	// `resolveRoot`/`firstExistingPython` probe these for R_OK/X_OK, so a fake
	// install has to look like one on disk — `.venv/bin/python` is the layout
	// `uv sync` produces and the first candidate the resolver tries.
	writeFileSync(join(root, "run_agent.py"), "")
	mkdirSync(join(root, ".venv", "bin"), { recursive: true })
	writeFileSync(join(root, ".venv", "bin", "python"), "", { mode: 0o755 })

	// The spec is captured HERE, inside the spawn, and not read back from disk
	// afterwards: `post()` deletes its scratch files on every exit path, so a
	// post-hoc read is an ENOENT that looks like a missing spec rather than the
	// cleanup working correctly.
	const calls: {
		argv: string[]
		cwd: string
		env: NodeJS.ProcessEnv
		timeoutMs: number
		spec: Record<string, unknown>
	}[] = []
	const spawn: Spawner = (argv, opts) => {
		// The spec path is the third argv element; the driver's job is to write
		// the result file it names.
		const spec = JSON.parse(readFileSync(argv[2], "utf8"))
		calls.push({ argv, ...opts, spec })
		writeFileSync(spec.resultFile, JSON.stringify(result))
		return { code: 0, stdout: "", stderr: "", exitedDueToTimeout: false }
	}
	return { base, workdir, root, calls, spawn }
}

/** The last call's spec, captured at spawn time. */
function specOf(calls: { spec: Record<string, unknown> }[]) {
	return calls[calls.length - 1].spec
}

const OK_RESULT = {
	ok: true,
	completed: true,
	failed: false,
	partial: false,
	interrupted: false,
	apiCalls: 3,
	turnExitReason: "text_response(finish_reason=stop)",
	finalResponse: "DONE",
}

describe("AgentClient — Hermes Agent", () => {
	test("runs the driver with the spec path, in the workdir", async () => {
		const h = harness(OK_RESULT)
		process.env.PR_AGENT_HERMES_API_KEY = "test-key"
		const c = new AgentClient({
			spawn: h.spawn,
			root: h.root,
			python: join(h.root, ".venv", "bin", "python"),
			driver: "/driver.py",
			isRoot: () => false,
		})
		const r = await c.post("do the thing", { workdir: h.workdir, label: "pr_7" })
		expect(r.ok).toBe(true)
		expect(h.calls).toHaveLength(1)
		expect(h.calls[0].argv[0]).toBe(join(h.root, ".venv", "bin", "python"))
		expect(h.calls[0].argv[1]).toBe("/driver.py")
		expect(h.calls[0].cwd).toBe(h.workdir)
		delete process.env.PR_AGENT_HERMES_API_KEY
	})

	test("the spec carries the workdir, cap, model, base URL and toolsets", async () => {
		const h = harness(OK_RESULT)
		process.env.PR_AGENT_HERMES_API_KEY = "test-key"
		const c = new AgentClient({
			spawn: h.spawn,
			root: h.root,
			python: "python3",
			driver: "/driver.py",
			isRoot: () => false,
		})
		await c.post("p", { workdir: h.workdir, label: "pr_7" })
		const spec = specOf(h.calls)
		expect(spec.workdir).toBe(h.workdir)
		expect(spec.maxTurns).toBe(AI_FIX_MAX_TURNS)
		expect(spec.baseUrl).toBe("https://9router.asepharyana.my.id/v1")
		expect(spec.model).toBe("claude-sonnet-5-5")
		expect(spec.toolsets).toEqual([...HERMES_TOOLSETS])
		expect(spec.installRoot).toBe(h.root)
		delete process.env.PR_AGENT_HERMES_API_KEY
	})

	// THE CREDENTIAL MUST NOT BE ON ARGV. `ps` shows every process's argv to
	// every user on the host, and the worker shares it with the agent's own
	// child processes. The environment is private to the process tree.
	test("the credential travels in the environment, never on argv or in the spec", async () => {
		const h = harness(OK_RESULT)
		process.env.PR_AGENT_HERMES_API_KEY = "sk-secret-value"
		const c = new AgentClient({
			spawn: h.spawn,
			root: h.root,
			python: "python3",
			driver: "/driver.py",
			isRoot: () => false,
		})
		await c.post("p", { workdir: h.workdir, label: "pr_7" })
		const { argv, env } = h.calls[0]
		expect(argv.join(" ")).not.toContain("sk-secret-value")
		expect(JSON.stringify(specOf(h.calls))).not.toContain("sk-secret-value")
		expect(env.PR_AGENT_HERMES_API_KEY).toBe("sk-secret-value")
		delete process.env.PR_AGENT_HERMES_API_KEY
	})

	// The agent runs project scripts (`pnpm test` is the obvious one) inside the
	// PR worktree. On 2026-10-19 that posted 120 junk embeds to #notif because
	// the production webhook was inherited. A fix agent never needs to notify,
	// so the variables are REMOVED rather than blanked — a blank can be undone by
	// the project's own dotenv loading, a delete cannot.
	test("notification credentials are removed from the child environment", async () => {
		const h = harness(OK_RESULT)
		process.env.PR_AGENT_HERMES_API_KEY = "k"
		process.env.DISCORD_WEBHOOK_URL = "https://discord.com/api/webhooks/live/secret"
		const c = new AgentClient({
			spawn: h.spawn,
			root: h.root,
			python: "python3",
			driver: "/driver.py",
			isRoot: () => false,
		})
		await c.post("p", { workdir: h.workdir, label: "pr_7" })
		for (const key of NOTIFY_ENV_VARS) expect(h.calls[0].env[key]).toBeUndefined()
		delete process.env.PR_AGENT_HERMES_API_KEY
		delete process.env.DISCORD_WEBHOOK_URL
	})

	test("the child gets a non-interactive environment", async () => {
		const h = harness(OK_RESULT)
		process.env.PR_AGENT_HERMES_API_KEY = "k"
		const c = new AgentClient({
			spawn: h.spawn,
			root: h.root,
			python: "python3",
			driver: "/driver.py",
			isRoot: () => false,
		})
		await c.post("p", { workdir: h.workdir, label: "pr_7" })
		const { env } = h.calls[0]
		expect(env.CI).toBe("1")
		expect(env.NO_COLOR).toBe("1")
		expect(env.TERM).toBe("dumb")
		// `pr-agent`'s passwd shell is nologin; the agent's terminal tool spawns
		// $SHELL, so an inherited nologin makes every command exit 1 silently.
		expect(env.SHELL).toBe("/bin/sh")
		// A per-run scratch home: a shared one lets two ticks share a lock.
		expect(env.HERMES_HOME).toContain("hermes")
		// AND IT MUST NOT BE INSIDE THE WORKTREE. Hermes provisions its toolchain
		// into HERMES_HOME, and a home inside the git clone made the agent's own
		// `git status` report hundreds of files (a measured production probe
		// downloaded a full Node and Python toolchain into the worktree). The
		// audit file has the same shape of bug for the same reason.
		expect(env.HERMES_HOME?.startsWith(h.workdir)).toBe(false)
		expect(env.HERMES_HOME?.startsWith(dirname(h.workdir))).toBe(true)
		delete process.env.PR_AGENT_HERMES_API_KEY
	})

	test("refuses to run as root", async () => {
		const h = harness(OK_RESULT)
		process.env.PR_AGENT_HERMES_API_KEY = "k"
		const c = new AgentClient({ spawn: h.spawn, root: h.root, isRoot: () => true })
		const r = await c.post("p", { workdir: h.workdir, label: "pr_7" })
		expect(r.ok).toBe(false)
		expect(r.snippet).toContain("[INFRA]")
		expect(r.snippet).toContain("must not run as root")
		// Nothing was spawned: the refusal is before the child exists.
		expect(h.calls).toHaveLength(0)
		delete process.env.PR_AGENT_HERMES_API_KEY
	})

	// An operator typo must say what is wrong with the path they named, not
	// "no interpreter" from the next check.
	test("a bad PR_AGENT_HERMES_ROOT is an [INFRA] failure naming the path", async () => {
		const h = harness(OK_RESULT)
		process.env.PR_AGENT_HERMES_API_KEY = "k"
		const c = new AgentClient({ spawn: h.spawn, isRoot: () => false })
		process.env.PR_AGENT_HERMES_ROOT = "/nonexistent/hermes"
		const r = await c.post("p", { workdir: h.workdir, label: "pr_7" })
		expect(r.ok).toBe(false)
		expect(r.snippet).toContain("[INFRA]")
		expect(r.snippet).toContain("/nonexistent/hermes")
		expect(r.snippet).toContain("run_agent.py")
		expect(h.calls).toHaveLength(0)
		delete process.env.PR_AGENT_HERMES_ROOT
		delete process.env.PR_AGENT_HERMES_API_KEY
	})

	test("a missing credential is an [INFRA] failure, and names the Bitwarden key", async () => {
		const h = harness(OK_RESULT)
		delete process.env.PR_AGENT_HERMES_API_KEY
		const c = new AgentClient({
			spawn: h.spawn,
			root: h.root,
			python: "python3",
			driver: "/driver.py",
			isRoot: () => false,
		})
		const r = await c.post("p", { workdir: h.workdir, label: "pr_7" })
		expect(r.ok).toBe(false)
		expect(r.snippet).toContain("[INFRA]")
		expect(r.snippet).toContain("pr_agent_hermes_api_key")
		expect(h.calls).toHaveLength(0)
	})

	// A REJECTED CREDENTIAL is permanent: the driver returns `failureReason:
	// "auth"` with exit 0, so the status cannot carry it. Retrying costs a
	// request per tick forever and never fixes the key.
	test("a rejected credential is a permanent [INFRA] failure", async () => {
		const h = harness({ ok: true, completed: false, failed: true, failureReason: "auth" })
		process.env.PR_AGENT_HERMES_API_KEY = "stale"
		const c = new AgentClient({
			spawn: h.spawn,
			root: h.root,
			python: "python3",
			driver: "/driver.py",
			isRoot: () => false,
		})
		const r = await c.post("p", { workdir: h.workdir, label: "pr_7" })
		expect(r.ok).toBe(false)
		expect(r.snippet).toContain("not authenticated")
		expect(r.snippet).toContain("pr_agent_hermes_api_key")
		delete process.env.PR_AGENT_HERMES_API_KEY
	})

	// THE ARM CLAUDE CODE GAVE US FOR FREE. It exited non-zero with "Reached max
	// turns"; Hermes returns a summary and exit 0. The reason string is the only
	// signal, and it must read as a budget exhaustion so the worker counts it
	// against the ceiling instead of pinning the PR.
	test("a capped turn is a FAILURE even though the driver exited 0", async () => {
		const h = harness({
			ok: true,
			completed: false,
			turnExitReason: "max_iterations_reached(100/100)",
			finalResponse: "I ran out of turns.",
		})
		process.env.PR_AGENT_HERMES_API_KEY = "k"
		const c = new AgentClient({
			spawn: h.spawn,
			root: h.root,
			python: "python3",
			driver: "/driver.py",
			isRoot: () => false,
		})
		const r = await c.post("p", { workdir: h.workdir, label: "pr_7" })
		expect(r.ok).toBe(false)
		expect(r.snippet).toContain("[INFRA]")
		expect(r.snippet).toContain("turn budget")
		delete process.env.PR_AGENT_HERMES_API_KEY
	})

	test("a timeout is an [INFRA] failure naming the budget", async () => {
		const base = mkdtempSync(join(tmpdir(), "hermes-agent-"))
		dirs.push(base)
		const workdir = join(base, "wd")
		mkdirSync(workdir, { recursive: true })
		const root = join(base, "hermes")
		writeFileSync(join(base, ".keep"), "")
		mkdirSync(join(root, ".venv", "bin"), { recursive: true })
		writeFileSync(join(root, "run_agent.py"), "")
		writeFileSync(join(root, ".venv", "bin", "python"), "", { mode: 0o755 })
		process.env.PR_AGENT_HERMES_API_KEY = "k"
		const c = new AgentClient({
			root,
			python: "python3",
			driver: "/driver.py",
			timeoutSec: 42,
			isRoot: () => false,
			spawn: () => ({ code: 124, stdout: "", stderr: "", exitedDueToTimeout: true }),
		})
		const r = await c.post("p", { workdir, label: "pr_7" })
		expect(r.ok).toBe(false)
		expect(r.snippet).toContain("[INFRA]")
		expect(r.snippet).toContain("timed out after 42s")
		delete process.env.PR_AGENT_HERMES_API_KEY
	})

	// The driver writes a result for every outcome it can observe, so a missing
	// file means the DRIVER broke (bad interpreter, syntax error, killed). That
	// is the one place the exit status is trusted.
	test("a driver that wrote no result is an [INFRA] failure carrying the output", async () => {
		const base = mkdtempSync(join(tmpdir(), "hermes-agent-"))
		dirs.push(base)
		const workdir = join(base, "wd")
		mkdirSync(workdir, { recursive: true })
		const root = join(base, "hermes")
		writeFileSync(join(base, ".keep"), "")
		mkdirSync(join(root, ".venv", "bin"), { recursive: true })
		writeFileSync(join(root, "run_agent.py"), "")
		writeFileSync(join(root, ".venv", "bin", "python"), "", { mode: 0o755 })
		process.env.PR_AGENT_HERMES_API_KEY = "k"
		const c = new AgentClient({
			root,
			python: "python3",
			driver: "/driver.py",
			isRoot: () => false,
			spawn: () => ({
				code: 1,
				stdout: "",
				stderr: "Traceback: ModuleNotFoundError: run_agent",
				exitedDueToTimeout: false,
			}),
		})
		const r = await c.post("p", { workdir, label: "pr_7" })
		expect(r.ok).toBe(false)
		expect(r.snippet).toContain("[INFRA]")
		expect(r.snippet).toContain("ModuleNotFoundError")
		delete process.env.PR_AGENT_HERMES_API_KEY
	})

	test("a successful turn returns the agent's own closing words", async () => {
		const h = harness({ ...OK_RESULT, finalResponse: "Rewrote the lockfile and committed." })
		process.env.PR_AGENT_HERMES_API_KEY = "k"
		const c = new AgentClient({
			spawn: h.spawn,
			root: h.root,
			python: "python3",
			driver: "/driver.py",
			isRoot: () => false,
		})
		const r = await c.post("p", { workdir: h.workdir, label: "pr_7" })
		expect(r.ok).toBe(true)
		expect(r.snippet).toContain("Rewrote the lockfile")
		delete process.env.PR_AGENT_HERMES_API_KEY
	})

	test("runSync uses the sync timeout, not the per-PR fix budget", async () => {
		const h = harness(OK_RESULT)
		process.env.PR_AGENT_HERMES_API_KEY = "k"
		const c = new AgentClient({
			spawn: h.spawn,
			root: h.root,
			python: "python3",
			driver: "/driver.py",
			timeoutSec: 60,
			isRoot: () => false,
		})
		await c.runSync({ workdir: h.workdir, prompt: "p", label: "sync_1", fork: "o/r" })
		expect(h.calls[0].timeoutMs).toBe(SYNC_AGENT_TIMEOUT * 1000)
		delete process.env.PR_AGENT_HERMES_API_KEY
	})

	// `uv sync` writes `.venv/bin/python`, and that is the interpreter carrying
	// Hermes' dependencies. A resolver that only knew `venv/bin/python3` would
	// silently fall through to the system python, whose import then fails — the
	// install looks broken when only the path was wrong.
	test("the install's own .venv interpreter is discovered", async () => {
		const h = harness(OK_RESULT)
		process.env.PR_AGENT_HERMES_API_KEY = "k"
		const c = new AgentClient({
			spawn: h.spawn,
			root: h.root,
			driver: "/driver.py",
			isRoot: () => false,
		})
		await c.post("p", { workdir: h.workdir, label: "pr_7" })
		expect(h.calls[0].argv[0]).toBe(join(h.root, ".venv", "bin", "python"))
		delete process.env.PR_AGENT_HERMES_API_KEY
	})
	// THE PER-RUN HOME IS A DIRECTORY AND MUST BE REMOVED. Hermes provisions its
	// toolchain into `HERMES_HOME`; one measured sync run left 620M behind
	// because `cleanup()` never listed it AND `rmSync` without `recursive` throws
	// EISDIR, which the empty catch swallowed. So this asserts BOTH: the path is
	// passed to cleanup, and the removal actually recurses.
	test("the per-run HERMES_HOME is removed after a successful run", async () => {
		const h = harness(OK_RESULT)
		process.env.PR_AGENT_HERMES_API_KEY = "k"
		// Make the fake spawn provision the home the way Hermes really does, so a
		// non-recursive removal fails instead of passing on a directory that was
		// never there.
		const realSpawn = h.spawn
		const spawn: Spawner = (argv, opts) => {
			const home = opts.env.HERMES_HOME as string
			mkdirSync(join(home, "tools", "python"), { recursive: true })
			writeFileSync(join(home, "tools", "python", "marker"), "provisioned")
			return realSpawn(argv, opts)
		}
		const c = new AgentClient({
			spawn,
			root: h.root,
			python: "python3",
			driver: "/driver.py",
			isRoot: () => false,
		})
		const r = await c.post("p", { workdir: h.workdir, label: "pr_7" })
		expect(r.ok).toBe(true)
		const home = h.calls[0].env.HERMES_HOME as string
		expect(existsSync(home)).toBe(false)
		delete process.env.PR_AGENT_HERMES_API_KEY
	})

	// Same invariant on the timeout path, which is the one that leaked in
	// production: a run that exceeds its budget is exactly when nobody returns to
	// tidy up.
	test("the per-run HERMES_HOME is removed after a timeout", async () => {
		const h = harness(OK_RESULT)
		process.env.PR_AGENT_HERMES_API_KEY = "k"
		const spawn: Spawner = (argv, opts) => {
			mkdirSync(join(opts.env.HERMES_HOME as string, "cache"), { recursive: true })
			// Record the call the harness way, so the assertion below reads the home
			// the CLIENT built rather than one this test guessed.
			h.calls.push({
				argv,
				...opts,
				spec: JSON.parse(readFileSync(argv[2], "utf8")),
			})
			return { code: 124, stdout: "", stderr: "", exitedDueToTimeout: true }
		}
		const c = new AgentClient({
			spawn,
			root: h.root,
			python: "python3",
			driver: "/driver.py",
			isRoot: () => false,
		})
		const r = await c.post("p", { workdir: h.workdir, label: "pr_7" })
		expect(r.ok).toBe(false)
		expect(r.snippet).toContain("timed out")
		// Read the home from the spec the client built, not from a value the test
		// guessed — the stem carries the pid and a timestamp.
		const home = h.calls[0]?.env.HERMES_HOME as string | undefined
		expect(home).toBeTruthy()
		expect(existsSync(home as string)).toBe(false)
		delete process.env.PR_AGENT_HERMES_API_KEY
	})
})

describe("prompt audit trail", () => {
	// THE FILE MUST NOT LAND IN THE WORKTREE. `workdir` is the PR clone and the
	// prompt is written BEFORE the agent runs, so an audit file inside it is an
	// untracked file the agent's own `git add -A` sweeps onto the branch. That
	// produced 50+ commits titled `fix: auto-fix code quality [skip ci]` across
	// six PRs, each carrying an unrelated prompt file, and made `git status`
	// permanently dirty.
	test("the prompt is written beside the workdir, never inside it", async () => {
		const h = harness(OK_RESULT)
		process.env.PR_AGENT_HERMES_API_KEY = "k"
		const c = new AgentClient({
			spawn: h.spawn,
			root: h.root,
			python: "python3",
			driver: "/driver.py",
			isRoot: () => false,
		})
		await c.post("THE PROMPT", { workdir: h.workdir, label: "claude_pr_7" })
		const audit = join(h.base, "claude_pr_7.prompt.txt")
		expect(existsSync(audit)).toBe(true)
		expect(readFileSync(audit, "utf8")).toBe("THE PROMPT")
		expect(existsSync(join(h.workdir, "claude_pr_7.prompt.txt"))).toBe(false)
		delete process.env.PR_AGENT_HERMES_API_KEY
	})

	test("a trailing separator on the workdir still resolves the real parent", async () => {
		const h = harness(OK_RESULT)
		process.env.PR_AGENT_HERMES_API_KEY = "k"
		const c = new AgentClient({
			spawn: h.spawn,
			root: h.root,
			python: "python3",
			driver: "/driver.py",
			isRoot: () => false,
		})
		await c.post("P", { workdir: `${h.workdir}/`, label: "claude_pr_8" })
		expect(existsSync(join(h.base, "claude_pr_8.prompt.txt"))).toBe(true)
		delete process.env.PR_AGENT_HERMES_API_KEY
	})

	test("no label means no audit file", async () => {
		const h = harness(OK_RESULT)
		process.env.PR_AGENT_HERMES_API_KEY = "k"
		const c = new AgentClient({
			spawn: h.spawn,
			root: h.root,
			python: "python3",
			driver: "/driver.py",
			isRoot: () => false,
		})
		await c.post("P", { workdir: h.workdir })
		expect(existsSync(join(h.base, "undefined.prompt.txt"))).toBe(false)
		delete process.env.PR_AGENT_HERMES_API_KEY
	})
})

describe("the agent's instruction boundary", () => {
	// Byte-exact. This is the agent's only statement that it must not push, and
	// the worker pushes on its behalf after validating the commits. Comparing it
	// against the constant would be a tautology, so the literal is repeated.
	test("AGENT_SYSTEM_PROMPT is the no-push boundary, verbatim", () => {
		expect(AGENT_SYSTEM_PROMPT).toBe(
			"You are an autonomous coding agent inside a git worktree. Use your terminal and file tools to complete the task. Work ONLY inside the current working directory. Do NOT push.",
		)
	})

	test("the system prompt reaches the driver through the spec", async () => {
		const h = harness(OK_RESULT)
		process.env.PR_AGENT_HERMES_API_KEY = "k"
		const c = new AgentClient({
			spawn: h.spawn,
			root: h.root,
			python: "python3",
			driver: "/driver.py",
			isRoot: () => false,
		})
		await c.post("p", { workdir: h.workdir, label: "pr_7" })
		expect(specOf(h.calls).systemMessage).toBe(AGENT_SYSTEM_PROMPT)
		delete process.env.PR_AGENT_HERMES_API_KEY
	})

	// The install root is the checkout holding `run_agent.py`, and the worker's
	// user cannot read `/home/code` — so the first candidate must be a location
	// an install can be placed at, not a developer's home.
	test("the search covers the shared install locations", () => {
		expect(HERMES_ROOT_CANDIDATES[0]).toBe("/opt/hermes/hermes-agent")
		expect(HERMES_ROOT_CANDIDATES).toContain("/home/code/.hermes/hermes-agent")
	})

	test("does not leak GH_TOKEN or GITHUB_WEBHOOK_SECRET into child env", async () => {
		const h = harness(OK_RESULT)
		process.env.PR_AGENT_HERMES_API_KEY = "k"
		process.env.GH_TOKEN = "ghp-secret"
		process.env.GITHUB_WEBHOOK_SECRET = "wh-secret"
		try {
			const c = new AgentClient({
				spawn: h.spawn,
				root: h.root,
				python: "python3",
				driver: "/driver.py",
				isRoot: () => false,
			})
			await c.post("p", { workdir: h.workdir, label: "pr_7" })
			expect(h.calls[0].env.GH_TOKEN).toBeUndefined()
			expect(h.calls[0].env.GITHUB_WEBHOOK_SECRET).toBeUndefined()
		} finally {
			delete process.env.PR_AGENT_HERMES_API_KEY
			delete process.env.GH_TOKEN
			delete process.env.GITHUB_WEBHOOK_SECRET
		}
	})
})
