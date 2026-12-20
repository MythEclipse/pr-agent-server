// A GREEN VERDICT FOR A HEAD THAT WAS NEVER TESTED.
//
// Found by running the fix-until-green loop against a real PR, not by reading code.
// The AI fix committed with `fix: auto-fix code quality [skip ci]` — a message
// transcribed from the Python — and `[skip ci]` is honoured by GitHub Actions. So no
// workflow ran on the commit the agent had just pushed. The only check on that head
// was a third-party security app.
//
// `checkCiPassed` then counted zero failing and zero pending checks and answered
// `✅ 1 checks green`. That is the "no CI configured is a pass" rule working exactly
// as written, and it was catastrophic here: the fix was never verified, AND the merge
// gate would have approved and merged on it. A red PR could be merged by its own
// unverified fix.
//
// These tests pin the two halves of the fix: the marker is gone from the prompt, and a
// head with no real suite reporting is refused rather than believed.

import { describe, expect, it } from "vitest"
import { buildAiFixPrompt } from "../src/pr/autofix.ts"
import { checkCiWithSuiteRequirement } from "../src/pr/ci.ts"
import { EXPECTED_CI_CHECKS } from "../src/pr/fix-loop.ts"
import type { GhClient } from "../src/pr/scan.ts"
import { extractWorkflowName, workflowTriggersOnPr } from "../src/pr/workflows.ts"

function apiWith(
	checks: Array<{
		name: string
		status?: string
		conclusion?: string | null
		/** The owning app's slug; `github-actions` is what a workflow run reports. */
		app?: string
	}>,
): GhClient {
	return {
		async request(_m: string, path: string) {
			if (path.endsWith("/status"))
				return { status: 200, data: { state: "pending", total_count: 0, statuses: [] } }
			return {
				status: 200,
				data: {
					check_runs: checks.map((c) => ({
						name: c.name,
						status: c.status ?? "completed",
						conclusion: c.conclusion === undefined ? "success" : c.conclusion,
						app: c.app === undefined ? undefined : { slug: c.app },
					})),
				},
			}
		},
	} as unknown as GhClient
}

describe("a head with no real suite is NOT green", () => {
	it("refuses green when only a third-party check reported (the real [skip ci] shape)", async () => {
		// Exactly what the probe PR looked like: one security app, no workflow run.
		const api = apiWith([{ name: "GitGuardian Security Checks" }])
		const got = await checkCiWithSuiteRequirement(api, "t", "o/r", "sha", EXPECTED_CI_CHECKS)
		expect(got.ok).toBe(false)
		expect(got.unknown).toBe(true)
		expect(got.msg).toContain("No real CI ran")
	})

	it("accepts green when the real job DID report", async () => {
		const api = apiWith([{ name: "verify" }, { name: "GitGuardian Security Checks" }])
		const got = await checkCiWithSuiteRequirement(api, "t", "o/r", "sha", EXPECTED_CI_CHECKS)
		expect(got.ok).toBe(true)
	})

	it("passes a RED verdict through untouched", async () => {
		// The requirement only ADDS refusal. A red suite must stay red, and must not
		// be relabelled "unknown" — the caller reports those differently.
		const api = apiWith([{ name: "verify", conclusion: "failure" }])
		const got = await checkCiWithSuiteRequirement(api, "t", "o/r", "sha", EXPECTED_CI_CHECKS)
		expect(got.ok).toBe(false)
		expect(got.unknown).toBeUndefined()
		expect(got.msg).toContain("CI FAILED")
	})

	it("passes a PENDING verdict through untouched", async () => {
		const api = apiWith([{ name: "verify", status: "queued", conclusion: null }])
		const got = await checkCiWithSuiteRequirement(api, "t", "o/r", "sha", EXPECTED_CI_CHECKS)
		expect(got.ok).toBe(false)
		expect(got.unknown).toBeUndefined()
		expect(got.msg).toContain("pending")
	})

	it("accepts a GitHub Actions run whose job is named something OTHER than verify", async () => {
		// THE FLEET BUG. The requirement used to be a literal `verify`, which is
		// THIS repo's job name. Every other repo names its jobs `Test`, `Build`,
		// `CI`, … so after an AI fix pushed a commit, `checkHeadCi` demanded
		// `verify`, found none, answered `unknown`, and the merge gate refused it
		// forever. The evidence that matters is that Actions RAN on this head —
		// that is what `[skip ci]` suppresses and what no third-party app can
		// stand in for.
		const api = apiWith([{ name: "Test", app: "github-actions" }])
		const got = await checkCiWithSuiteRequirement(api, "t", "o/r", "sha", EXPECTED_CI_CHECKS)
		expect(got.ok).toBe(true)
	})

	it("still refuses a third-party app's green check as CI evidence", async () => {
		// The mirror of the case above: a security scanner is NOT a test suite.
		// Accepting every green check would re-open the `[skip ci]` trap.
		const api = apiWith([{ name: "GitGuardian Security Checks", app: "gitguardian" }])
		const got = await checkCiWithSuiteRequirement(api, "t", "o/r", "sha", EXPECTED_CI_CHECKS)
		expect(got.ok).toBe(false)
		expect(got.unknown).toBe(true)
		expect(got.msg).toContain("No real CI ran")
	})

	it("with an empty requirement, behaves exactly like the old gate", async () => {
		// Callers with no expectation (a repo with no CI at all) must not be broken
		// by the stricter check.
		const api = apiWith([{ name: "whatever" }])
		const got = await checkCiWithSuiteRequirement(api, "t", "o/r", "sha", [])
		expect(got.ok).toBe(true)
	})
})

describe("the fix commit must let CI run", () => {
	it("does NOT ask for [skip ci] in the commit message", () => {
		// `[skip ci]` suppressed the run on the very commit meant to fix CI.
		const prompt = buildAiFixPrompt(1, "o/r", "t", "main", ["a.ts"])
		expect(prompt).not.toContain("[skip ci]")
		expect(prompt).toContain('git commit --message="fix: auto-fix code quality"')
	})

	it("still forbids pushing (the worker validates before it pushes)", () => {
		const prompt = buildAiFixPrompt(1, "o/r", "t", "main", ["a.ts"])
		expect(prompt).toContain("Do NOT push")
	})
})

function apiWithWorkflows(
	checks: Array<{ name: string; status?: string; conclusion?: string | null; app?: string }>,
	routes: Record<string, { status: number; data?: unknown }>,
): GhClient {
	return {
		async request(_m: string, path: string) {
			if (path.endsWith("/status"))
				return { status: 200, data: { state: "pending", total_count: 0, statuses: [] } }
			if (path.includes("/check-runs")) {
				return {
					status: 200,
					data: {
						check_runs: checks.map((c) => ({
							name: c.name,
							status: c.status ?? "completed",
							conclusion: c.conclusion === undefined ? "success" : c.conclusion,
							app: c.app === undefined ? undefined : { slug: c.app },
						})),
					},
				}
			}
			for (const [prefix, reply] of Object.entries(routes)) {
				if (path.startsWith(prefix)) return reply
			}
			return { status: 404, data: {} }
		},
	} as unknown as GhClient
}

const b64 = (s: string) => Buffer.from(s, "utf8").toString("base64")

describe("repos with no PR-triggered CI workflow do not stall", () => {
	it("allows green when .github/workflows returns 404", async () => {
		const api = apiWithWorkflows([{ name: "GitGuardian Security Checks", app: "gitguardian" }], {
			"/repos/o/r/contents/.github/workflows": { status: 404, data: {} },
		})
		const got = await checkCiWithSuiteRequirement(api, "t", "o/r", "sha", EXPECTED_CI_CHECKS)
		expect(got.ok).toBe(true)
	})

	it("allows green when .github/workflows only has dependabot-auto-merge.yml (web-design-skill shape)", async () => {
		const api = apiWithWorkflows([{ name: "GitGuardian Security Checks", app: "gitguardian" }], {
			"/repos/o/r/contents/.github/workflows": {
				status: 200,
				data: [
					{
						name: "dependabot-auto-merge.yml",
						path: ".github/workflows/dependabot-auto-merge.yml",
						type: "file",
					},
				],
			},
		})
		const got = await checkCiWithSuiteRequirement(api, "t", "o/r", "sha", EXPECTED_CI_CHECKS)
		expect(got.ok).toBe(true)
	})

	it("allows green when .github/workflows only has non-PR workflows (e.g. release.yml)", async () => {
		const releaseYaml =
			"name: Release\non:\n  push:\n    branches: [main, master]\n  workflow_dispatch:\n"
		const api = apiWithWorkflows([{ name: "GitGuardian Security Checks", app: "gitguardian" }], {
			"/repos/o/r/contents/.github/workflows?": {
				status: 200,
				data: [{ name: "release.yml", path: ".github/workflows/release.yml", type: "file" }],
			},
			"/repos/o/r/actions/workflows": {
				status: 200,
				data: {
					workflows: [{ path: ".github/workflows/release.yml", state: "active", name: "Release" }],
				},
			},
			"/repos/o/r/contents/.github/workflows/release.yml": {
				status: 200,
				data: { content: b64(releaseYaml), encoding: "base64" },
			},
		})
		const got = await checkCiWithSuiteRequirement(api, "t", "o/r", "sha", EXPECTED_CI_CHECKS)
		expect(got.ok).toBe(true)
	})

	it("allows green when the only PR workflow is disabled in Actions settings", async () => {
		const api = apiWithWorkflows([{ name: "GitGuardian Security Checks", app: "gitguardian" }], {
			"/repos/o/r/contents/.github/workflows?": {
				status: 200,
				data: [{ name: "ci.yml", path: ".github/workflows/ci.yml", type: "file" }],
			},
			"/repos/o/r/actions/workflows": {
				status: 200,
				data: {
					workflows: [{ path: ".github/workflows/ci.yml", state: "disabled_manually", name: "CI" }],
				},
			},
		})
		const got = await checkCiWithSuiteRequirement(api, "t", "o/r", "sha", EXPECTED_CI_CHECKS)
		expect(got.ok).toBe(true)
	})

	it("still refuses green when an active PR workflow IS configured (preserves [skip ci] guard)", async () => {
		const ciYaml = "name: CI\non:\n  pull_request:\n  push:\n    branches: [main]\n"
		const api = apiWithWorkflows([{ name: "GitGuardian Security Checks", app: "gitguardian" }], {
			"/repos/o/r/contents/.github/workflows?": {
				status: 200,
				data: [{ name: "ci.yml", path: ".github/workflows/ci.yml", type: "file" }],
			},
			"/repos/o/r/actions/workflows": {
				status: 200,
				data: { workflows: [{ path: ".github/workflows/ci.yml", state: "active", name: "CI" }] },
			},
			"/repos/o/r/contents/.github/workflows/ci.yml": {
				status: 200,
				data: { content: b64(ciYaml), encoding: "base64" },
			},
		})
		const got = await checkCiWithSuiteRequirement(api, "t", "o/r", "sha", EXPECTED_CI_CHECKS)
		expect(got.ok).toBe(false)
		expect(got.unknown).toBe(true)
		expect(got.msg).toContain("No real CI ran")
	})

	it("fails closed when .github/workflows lookup errors (HTTP 500)", async () => {
		const api = apiWithWorkflows([{ name: "GitGuardian Security Checks", app: "gitguardian" }], {
			"/repos/o/r/contents/.github/workflows": { status: 500, data: {} },
		})
		const got = await checkCiWithSuiteRequirement(api, "t", "o/r", "sha", EXPECTED_CI_CHECKS)
		expect(got.ok).toBe(false)
		expect(got.unknown).toBe(true)
	})
})

describe("workflowTriggersOnPr & extractWorkflowName", () => {
	it("extracts top-level workflow name", () => {
		expect(extractWorkflowName('name: "Dependabot auto-merge"\non: pull_request_target\n')).toBe(
			"Dependabot auto-merge",
		)
		expect(extractWorkflowName("on: push\n")).toBeNull()
	})

	it("detects PR vs non-PR triggers fail-closed", () => {
		expect(workflowTriggersOnPr("on: workflow_dispatch\n")).toBe(false)
		expect(workflowTriggersOnPr("on: [workflow_dispatch, release]\n")).toBe(false)
		expect(workflowTriggersOnPr("on:\n  - workflow_dispatch\n  - schedule\n")).toBe(false)
		expect(workflowTriggersOnPr("on:\n  push:\n    branches: [main, master]\n")).toBe(false)
		expect(workflowTriggersOnPr("on:\n  push:\n    tags:\n      - 'v*'\n")).toBe(false)

		expect(workflowTriggersOnPr("on: pull_request\n")).toBe(true)
		expect(workflowTriggersOnPr("on: [push, pull_request]\n")).toBe(true)
		expect(workflowTriggersOnPr("on:\n  push:\n")).toBe(true)
		expect(workflowTriggersOnPr("on:\n  push:\n    branches: ['feat/*']\n")).toBe(true)
		expect(workflowTriggersOnPr("on:\n  push:\n    branches-ignore: [gh-pages]\n")).toBe(true)
		expect(workflowTriggersOnPr("name: broken\n")).toBe(true)
	})
})
