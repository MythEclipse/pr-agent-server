/**
 * Fail-closed PR-workflow detector for `checkCiWithSuiteRequirement`.
 *
 * `checkCiWithSuiteRequirement` demands evidence that a real GitHub Actions
 * workflow ran on the head after an AI fix (`fix_commits > 0`), so a `[skip ci]`
 * commit cannot be merged on a third-party app's green check alone.
 *
 * However, repositories with NO PR-triggered GitHub Actions workflows (e.g.
 * `MythEclipse/web-design-skill`, whose `.github/workflows/` only contains
 * `dependabot-auto-merge.yml`) can never produce a `github-actions` CI run.
 * Without checking whether any PR workflow is configured, those PRs stall
 * forever on `"⚠️ No real CI ran on this head ... — likely a [skip ci] commit"`.
 *
 * This module inspects `.github/workflows` at the head SHA (and optionally
 * `/actions/workflows` for disabled workflows) and returns:
 *   - `"no"` only when we have positive proof that no active, non-self workflow
 *     can trigger on PR commits;
 *   - `"yes"` when any active workflow triggers on PR commits;
 *   - `"unknown"` on any API error, unexpected shape, or unparseable YAML
 *     (fail-closed: never waive the suite requirement on uncertainty).
 */

import type { GhClient } from "./scan.ts"

export const SELF_WORKFLOW_FILES: readonly string[] = [
	"dependabot-auto-merge.yml",
	"dependabot-auto-merge.yaml",
]

const MAX_WORKFLOW_FILES = 20

const NON_PR_EVENTS = new Set([
	"workflow_dispatch",
	"workflow_call",
	"schedule",
	"release",
	"workflow_run",
	"issues",
	"issue_comment",
	"repository_dispatch",
	"merge_group",
	"deployment",
	"deployment_status",
	"page_build",
	"watch",
	"fork",
	"discussion",
	"discussion_comment",
	"label",
	"milestone",
	"project",
	"project_card",
	"project_column",
	"public",
	"create",
	"delete",
	"gollum",
	"registry_package",
	"package",
	"status",
	"check_run",
	"check_suite",
	"pull_request_review",
	"pull_request_review_comment",
	"branch_protection_rule",
	"member",
	"team_add",
])

const DEFAULT_BRANCHES = new Set(["main", "master"])
const GLOB_OR_NEGATION_RE = /[*?[\]!+]/

/** Strip `# ...` comments outside single/double quotes. */
function stripYamlComment(line: string): string {
	let inSingle = false
	let inDouble = false
	for (let i = 0; i < line.length; i++) {
		const ch = line[i]
		if (ch === "'" && !inDouble) {
			inSingle = !inSingle
		} else if (ch === '"' && !inSingle && line[i - 1] !== "\\") {
			inDouble = !inDouble
		} else if (ch === "#" && !inSingle && !inDouble) {
			if (i === 0 || /\s/.test(line[i - 1])) {
				return line.slice(0, i).trimEnd()
			}
		}
	}
	return line
}

function unquoteYamlScalar(raw: string): string {
	const s = raw.trim()
	if (s.length >= 2) {
		if ((s.startsWith('"') && s.endsWith('"')) || (s.startsWith("'") && s.endsWith("'"))) {
			return s.slice(1, -1)
		}
	}
	return s
}

function leadingSpaces(line: string): number {
	let n = 0
	while (n < line.length && line[n] === " ") n++
	return n
}

function isBlockScalarHeader(val: string): boolean {
	return /^[|>][+-]?\d*$/.test(val.trim())
}

/**
 * Extract top-level `name:` from a GitHub Actions workflow YAML, or `null`.
 */
export function extractWorkflowName(yaml: string): string | null {
	const lines = yaml
		.replace(/^\uFEFF/, "")
		.replace(/\r\n/g, "\n")
		.split("\n")
	let blockIndent: number | null = null

	for (const rawLine of lines) {
		const trimmed = rawLine.trim()
		if (!trimmed || trimmed.startsWith("#")) continue
		const indent = leadingSpaces(rawLine)
		if (blockIndent !== null) {
			if (indent > blockIndent) continue
			blockIndent = null
		}
		if (indent !== 0) continue

		const clean = stripYamlComment(rawLine).trim()
		const match = /^name\s*:\s*(.*)$/.exec(clean)
		if (!match) continue
		const val = match[1].trim()
		if (!val || isBlockScalarHeader(val)) return null
		const name = unquoteYamlScalar(val).trim()
		return name || null
	}
	return null
}

/**
 * Parse a YAML flow sequence like `[a, "b", 'c']` into scalar items, or `null`
 * if malformed / nested.
 */
function parseFlowSequence(raw: string): string[] | null {
	const s = raw.trim()
	if (!s.startsWith("[") || !s.endsWith("]")) return null
	const inner = s.slice(1, -1).trim()
	if (!inner) return []
	const items: string[] = []
	let cur = ""
	let inSingle = false
	let inDouble = false
	for (let i = 0; i < inner.length; i++) {
		const ch = inner[i]
		if (ch === "'" && !inDouble) {
			inSingle = !inSingle
			cur += ch
		} else if (ch === '"' && !inSingle && inner[i - 1] !== "\\") {
			inDouble = !inDouble
			cur += ch
		} else if ((ch === "[" || ch === "{") && !inSingle && !inDouble) {
			return null
		} else if (ch === "," && !inSingle && !inDouble) {
			const item = unquoteYamlScalar(cur).trim()
			if (!item) return null
			items.push(item)
			cur = ""
		} else {
			cur += ch
		}
	}
	if (inSingle || inDouble) return null
	const last = unquoteYamlScalar(cur).trim()
	if (last) items.push(last)
	return items
}

function isDefaultBranchOnlyList(items: string[]): boolean {
	if (items.length === 0) return false
	return items.every((b) => !GLOB_OR_NEGATION_RE.test(b) && DEFAULT_BRANCHES.has(b))
}

/**
 * Evaluate a `push:` mapping block (lines strictly indented under `push:`).
 * Returns `true` (fail-closed) unless `push:` has no `branches-ignore`, and
 * either has `tags:` without `branches:`, or has `branches:` containing only
 * exact `main` / `master` literals.
 */
function pushBlockTriggersOnPr(lines: string[]): boolean {
	let hasBranches = false
	let hasTags = false
	let branchesDefaultOnly = false

	let i = 0
	while (i < lines.length) {
		const raw = lines[i]
		const clean = stripYamlComment(raw).trim()
		if (!clean) {
			i++
			continue
		}
		const indent = leadingSpaces(raw)
		const match = /^([A-Za-z0-9_-]+)\s*:\s*(.*)$/.exec(clean)
		if (!match) return true
		const key = match[1]
		const val = match[2].trim()

		if (key === "branches-ignore") return true
		if (key === "tags") {
			hasTags = true
			i++
			while (
				i < lines.length &&
				(!stripYamlComment(lines[i]).trim() || leadingSpaces(lines[i]) > indent)
			) {
				i++
			}
			continue
		}
		if (key === "branches") {
			hasBranches = true
			if (val.startsWith("[")) {
				let combined = val
				while (!combined.includes("]") && i + 1 < lines.length) {
					i++
					combined += ` ${stripYamlComment(lines[i]).trim()}`
				}
				const parsed = parseFlowSequence(combined)
				if (!parsed || !isDefaultBranchOnlyList(parsed)) return true
				branchesDefaultOnly = true
				i++
				continue
			}
			if (val) {
				const single = unquoteYamlScalar(val).trim()
				if (!isDefaultBranchOnlyList(single ? [single] : [])) return true
				branchesDefaultOnly = true
				i++
				continue
			}
			// Block sequence under `branches:`
			const items: string[] = []
			i++
			while (i < lines.length) {
				const subClean = stripYamlComment(lines[i]).trim()
				if (!subClean) {
					i++
					continue
				}
				if (leadingSpaces(lines[i]) <= indent) break
				if (!subClean.startsWith("-")) return true
				const item = unquoteYamlScalar(subClean.slice(1)).trim()
				if (!item) return true
				items.push(item)
				i++
			}
			if (!isDefaultBranchOnlyList(items)) return true
			branchesDefaultOnly = true
			continue
		}

		// Other keys under `push:` (e.g. `paths:`, `paths-ignore:`, `tags-ignore:`)
		i++
		while (
			i < lines.length &&
			(!stripYamlComment(lines[i]).trim() || leadingSpaces(lines[i]) > indent)
		) {
			i++
		}
	}

	if (hasBranches) return !branchesDefaultOnly
	if (hasTags) return false
	return true
}

/**
 * Determine whether a GitHub Actions workflow YAML can trigger on PR commits.
 * Fail-closed: returns `true` for any missing, unrecognized, or unparseable trigger.
 */
export function workflowTriggersOnPr(yaml: string): boolean {
	const rawLines = yaml
		.replace(/^\uFEFF/, "")
		.replace(/\r\n/g, "\n")
		.split("\n")

	let onLineIdx = -1
	let onInlineVal = ""
	let blockIndent: number | null = null

	for (let i = 0; i < rawLines.length; i++) {
		const raw = rawLines[i]
		const trimmed = raw.trim()
		if (!trimmed || trimmed.startsWith("#")) continue
		const indent = leadingSpaces(raw)
		if (blockIndent !== null) {
			if (indent > blockIndent) continue
			blockIndent = null
		}
		if (indent !== 0) continue

		const clean = stripYamlComment(raw).trim()
		const match = /^(?:on|'on'|"on")\s*:\s*(.*)$/.exec(clean)
		if (match) {
			onLineIdx = i
			onInlineVal = match[1].trim()
			break
		}
		const anyKey = /^[^:#\s][^:]*:\s*(.*)$/.exec(clean)
		if (anyKey && isBlockScalarHeader(anyKey[1])) {
			blockIndent = 0
		}
	}

	if (onLineIdx === -1) return true

	if (onInlineVal) {
		if (onInlineVal.startsWith("[")) {
			let combined = onInlineVal
			let j = onLineIdx
			while (!combined.includes("]") && j + 1 < rawLines.length) {
				j++
				combined += ` ${stripYamlComment(rawLines[j]).trim()}`
			}
			const events = parseFlowSequence(combined)
			if (!events || events.length === 0) return true
			return events.some((ev) => !NON_PR_EVENTS.has(ev))
		}
		const single = unquoteYamlScalar(onInlineVal).trim()
		if (!single || isBlockScalarHeader(single)) return true
		return !NON_PR_EVENTS.has(single)
	}

	// Collect block lines under `on:` (indent > 0 until next column-0 key).
	const onBlock: string[] = []
	for (let i = onLineIdx + 1; i < rawLines.length; i++) {
		const raw = rawLines[i]
		const clean = stripYamlComment(raw).trim()
		if (!clean) continue
		if (leadingSpaces(raw) === 0) break
		onBlock.push(raw)
	}
	if (onBlock.length === 0) return true

	const firstClean = stripYamlComment(onBlock[0]).trim()
	if (firstClean.startsWith("-")) {
		for (const raw of onBlock) {
			const clean = stripYamlComment(raw).trim()
			if (!clean.startsWith("-")) return true
			const ev = unquoteYamlScalar(clean.slice(1)).trim()
			if (!ev || !NON_PR_EVENTS.has(ev)) return true
		}
		return false
	}

	const baseIndent = leadingSpaces(onBlock[0])
	let i = 0
	while (i < onBlock.length) {
		const raw = onBlock[i]
		const clean = stripYamlComment(raw).trim()
		const indent = leadingSpaces(raw)
		if (indent !== baseIndent) return true

		const match = /^([A-Za-z0-9_'-]+|"[^"]+")\s*:\s*(.*)$/.exec(clean)
		if (!match) return true
		const ev = unquoteYamlScalar(match[1]).trim()

		// Collect nested lines belonging to this event key.
		const subLines: string[] = []
		i++
		while (i < onBlock.length && leadingSpaces(onBlock[i]) > baseIndent) {
			subLines.push(onBlock[i])
			i++
		}

		if (ev === "pull_request" || ev === "pull_request_target") return true
		if (ev === "push") {
			if (subLines.length === 0) return true
			if (pushBlockTriggersOnPr(subLines)) return true
			continue
		}
		if (!NON_PR_EVENTS.has(ev)) return true
	}

	return false
}

async function getWithPatFallback(
	api: GhClient,
	token: string,
	pat: string,
	path: string,
): Promise<{ status: number; data: unknown }> {
	const res = await api.request("GET", path, { token })
	if ((res.status === 401 || res.status === 403) && pat) {
		return api.request("GET", path, { token: pat })
	}
	return res
}

/**
 * Check whether `repo` at `sha` has any active, non-self GitHub Actions
 * workflow configured to trigger on PR commits.
 */
export async function hasConfiguredPrWorkflow(
	api: GhClient,
	token: string,
	repo: string,
	sha: string,
	pat = "",
	selfCheckNames: readonly string[] = [],
): Promise<"yes" | "no" | "unknown"> {
	const dirRes = await getWithPatFallback(
		api,
		token,
		pat,
		`/repos/${repo}/contents/.github/workflows?ref=${encodeURIComponent(sha)}`,
	)
	if (dirRes.status === 404) return "no"
	if (dirRes.status !== 200 || !Array.isArray(dirRes.data)) return "unknown"

	const candidates = dirRes.data.filter(
		(entry): entry is { name: string; path?: string; type?: string } => {
			if (!entry || typeof entry !== "object") return false
			const e = entry as { name?: unknown; type?: unknown }
			if (e.type !== undefined && e.type !== "file") return false
			if (typeof e.name !== "string" || !/\.ya?ml$/i.test(e.name)) return false
			return !SELF_WORKFLOW_FILES.includes(e.name.toLowerCase())
		},
	)
	if (candidates.length === 0) return "no"
	if (candidates.length > MAX_WORKFLOW_FILES) return "unknown"

	// Optional: filter out workflows disabled in repo Actions settings.
	const wfMeta = new Map<string, { state: string; name: string }>()
	const wfRes = await getWithPatFallback(
		api,
		token,
		pat,
		`/repos/${repo}/actions/workflows?per_page=100`,
	)
	if (
		wfRes.status === 200 &&
		wfRes.data &&
		typeof wfRes.data === "object" &&
		Array.isArray((wfRes.data as { workflows?: unknown }).workflows)
	) {
		for (const wf of (wfRes.data as { workflows: unknown[] }).workflows) {
			if (!wf || typeof wf !== "object") continue
			const w = wf as { path?: unknown; state?: unknown; name?: unknown }
			if (typeof w.path === "string" && typeof w.state === "string") {
				wfMeta.set(w.path, {
					state: w.state,
					name: typeof w.name === "string" ? w.name : "",
				})
			}
		}
	}

	const activeCandidates = candidates.filter((c) => {
		const wfPath = c.path ?? `.github/workflows/${c.name}`
		const meta = wfMeta.get(wfPath)
		if (!meta) return true
		if (meta.state !== "active") return false
		if (meta.name && selfCheckNames.includes(meta.name)) return false
		return true
	})
	if (activeCandidates.length === 0) return "no"

	for (const c of activeCandidates) {
		const wfPath = c.path ?? `.github/workflows/${c.name}`
		const encodedPath = wfPath
			.split("/")
			.map((seg) => encodeURIComponent(seg))
			.join("/")
		const fileRes = await getWithPatFallback(
			api,
			token,
			pat,
			`/repos/${repo}/contents/${encodedPath}?ref=${encodeURIComponent(sha)}`,
		)
		if (fileRes.status !== 200 || !fileRes.data || typeof fileRes.data !== "object") {
			return "unknown"
		}
		const file = fileRes.data as { content?: unknown; encoding?: unknown }
		if (typeof file.content !== "string") return "unknown"
		let yaml: string
		if (file.encoding === undefined || file.encoding === "base64") {
			yaml = Buffer.from(file.content.replace(/\s+/g, ""), "base64").toString("utf8")
		} else if (file.encoding === "utf8" || file.encoding === "utf-8") {
			yaml = file.content
		} else {
			return "unknown"
		}

		const wfName = extractWorkflowName(yaml)
		if (wfName && selfCheckNames.includes(wfName)) continue
		if (workflowTriggersOnPr(yaml)) return "yes"
	}

	return "no"
}
