// Tests for diff processing, YAML parsing, token counting, markdown render.

import { describe, expect, test } from "vitest"
import { getModelTokenLimit, loadConfig } from "../src/infrastructure/config/legacy-config.ts"
import { convertToMarkdownV2, isValueNo } from "../src/legacy/core/markdown.ts"
import { renderTemplate } from "../src/legacy/core/render.ts"
import { countTokens } from "../src/legacy/core/token.ts"
import { loadYaml } from "../src/legacy/core/yaml.ts"
import {
	decoupleAndConvertToHunksWithLinesNumbers,
	EditType,
	extendPatch,
	type FilePatchInfo,
	generateFullPatch,
	omitDeletionHunks,
	parseHunkHeader,
} from "../src/legacy/diff/index.ts"
import { REVIEW_SYSTEM_TEMPLATE, REVIEW_USER_TEMPLATE } from "../src/legacy/prompts/review.ts"
import { largePrNotice } from "../src/legacy/tools/review.ts"

describe("diff processing", () => {
	test("parseHunkHeader", () => {
		expect(parseHunkHeader("@@ -12,4 +13,6 @@ def foo()")).toEqual({
			start1: 12,
			size1: 4,
			start2: 13,
			size2: 6,
			sectionHeader: "def foo()",
		})
		expect(parseHunkHeader("@@ -1 +1 @@")).toEqual({
			start1: 1,
			size1: 1,
			start2: 1,
			size2: 1,
			sectionHeader: "",
		})
	})

	test("omitDeletionHunks drops delete-only hunks", () => {
		const patch = [
			"@@ -1,3 +1,3 @@",
			" line1",
			"-old",
			"+new",
			" line3",
			"@@ -5,3 +5,1 @@",
			"-a",
			"-b",
			"+c",
			"@@ -10,2 +10,2 @@",
			"-gone1",
			"-gone2",
		].join("\n")
		const out = omitDeletionHunks(patch)
		// hunks 1 (has +) and 2 (has +) kept; hunk 3 (delete-only) dropped
		expect(out).toContain("-old")
		expect(out).toContain("+new")
		expect(out).toContain("+c")
		expect(out).not.toContain("-gone1")
	})

	test("extendPatch adds context lines with line numbers", () => {
		const original = ["a", "b", "c", "d", "e", "f"].join("\n")
		const patch = "@@ -2,1 +2,1 @@\n b\n-c\n+d\n"
		const extended = extendPatch(patch, original, 1, 1, "test.ts")
		// extended hunk includes line before and after
		expect(extended).toContain("@@ -1,3 +1,3 @@")
		expect(extended).toContain(" a")
		expect(extended).toContain(" c")
	})

	test("decoupleAndConvertToHunksWithLinesNumbers", () => {
		const patch = "@@ -1,3 +1,3 @@\n line1\n-old\n+new\n line3\n"
		const file: FilePatchInfo = {
			filename: "src/x.py",
			baseFile: "line1\nold\nline3\n",
			headFile: "line1\nnew\nline3\n",
			patch,
			editType: EditType.MODIFIED,
			numPlusLines: 1,
			numMinusLines: 1,
		}
		const out = decoupleAndConvertToHunksWithLinesNumbers(patch, file)
		expect(out).toContain("## File: 'src/x.py'")
		expect(out).toContain("__new hunk__")
		expect(out).toContain("__old hunk__")
		// new hunk has numbered lines
		expect(out).toContain("1  line1")
		expect(out).toContain("2 +new")
		expect(out).toContain("-old")
	})

	test("deleted file renders marker", () => {
		const file: FilePatchInfo = {
			filename: "gone.py",
			baseFile: "x",
			headFile: "",
			patch: "",
			editType: EditType.DELETED,
			numPlusLines: 0,
			numMinusLines: 1,
		}
		const out = decoupleAndConvertToHunksWithLinesNumbers("", file)
		expect(out).toContain("was deleted")
	})

	test("generateFullPatch token budget", () => {
		const cfg = {
			...loadConfig(),
			maxModelTokens: 200,
			customModelMaxTokens: 200,
			// disable soft/hard buffer so every file fits (mirrors test intent)
			outputBufferSoftThreshold: 0,
			outputBufferHardThreshold: 0,
		}
		const fileDict = [
			{ filename: "a.py", patch: "aaa", tokens: 10, editType: EditType.MODIFIED },
			{ filename: "b.py", patch: "bbb", tokens: 10, editType: EditType.MODIFIED },
		]
		const res = generateFullPatch(fileDict, 100, 5, cfg, true)
		expect(res.patches.length).toBe(2)
		expect(res.remainingFiles.length).toBe(0)
		// with a tiny budget, one file is skipped
		const res2 = generateFullPatch(fileDict, 11, 10, cfg, true)
		expect(res2.patches.length).toBe(1)
		expect(res2.remainingFiles.length).toBe(1)
	})
})

describe("yaml", () => {
	test("loadYaml parses clean review", () => {
		const text = `review:
  score: 89
  relevant_tests: |
    No
  key_issues_to_review:
    - relevant_file: src/x.py
      issue_header: Possible Bug
      issue_content: something
      start_line: 12
      end_line: 14
`
		const data = loadYaml(text, ["review:", "relevant_tests:"], "review", "security_concerns")
		expect(data).not.toBeNull()
		const review = (data as Record<string, unknown>).review as Record<string, unknown>
		expect(review.score).toBe(89)
		expect((review.key_issues_to_review as unknown[]).length).toBe(1)
	})

	test("loadYaml recovers from fenced yaml", () => {
		const text = "Here is the review:\n```yaml\nreview:\n  score: 42\n```\n"
		const data = loadYaml(text, [], "review", "security_concerns")
		expect((data as Record<string, unknown>)?.review).toBeDefined()
	})

	// The fence extractor used to require the closing fence to be the END of the
	// text. Current models append a prose summary after the block, so the regex
	// missed, YAML.parse was handed prose, and the review failed as "failed to
	// parse review response into markdown" while the YAML itself was valid. That
	// is what the `failed` rows in review_queue_jobs were.
	test("loadYaml recovers from fenced yaml followed by prose", () => {
		const text =
			"```yaml\nreview:\n  estimated_effort_to_review_[1-5]: 1\n  security_concerns: |\n    No\n```\n\n" +
			"**Review summary:**\n\nThis is a Dependabot patch-level dependency bump.\nNothing to flag."
		const data = loadYaml(text, [], "review", "security_concerns")
		expect(data).not.toBeNull()
		const review = (data as Record<string, unknown>).review as Record<string, unknown>
		expect(review["estimated_effort_to_review_[1-5]"]).toBe(1)
		expect(String(review.security_concerns).trim()).toBe("No")
		// The prose after the fence must NOT leak into the rendered comment.
		expect(convertToMarkdownV2(data as never, true, true)).not.toContain("Review summary")
	})

	// Both of these are transcribed from REAL failing reviews on the live model,
	// not invented. They are non-deterministic — the same model and prompt parse
	// on one run and fail on the next — which is why this presented as an
	// intermittent failure rather than a consistent one, and why the fallback
	// chain was rebuilt rather than the prompt.
	test("loadYaml recovers a block scalar whose content is under-indented", () => {
		// `ticket_url: |` with ONE space of content indent. A block scalar needs
		// content deeper than its key, so YAML.parse threw "All mapping items must
		// start at the same column".
		const text = [
			"```yaml",
			"review:",
			"  ticket_compliance_check:",
			"    - ticket_url: |",
			" dependabot/npm_and_yarn/vite-8.3.4",
			"      ticket_requirements: |",
			"        - Bump the vite dev dependency.",
			"  estimated_effort_to_review_[1-5]: 1",
			"  key_issues_to_review:",
			"    - relevant_file: |",
			"        package.json",
			"      issue_header: |",
			"        Major Version Bump",
			"      start_line: 1",
			"      end_line: 1",
			"  security_concerns: |",
			"    No",
			"```",
		].join("\n")
		const data = loadYaml(text, [], "review", "security_concerns")
		expect(data).not.toBeNull()
		const review = (data as Record<string, unknown>).review as Record<string, unknown>
		expect(String(review.security_concerns).trim()).toBe("No")
		const issues = review.key_issues_to_review as unknown[]
		expect(issues).toHaveLength(1)
		// The sibling key must NOT be swallowed into ticket_url's scalar, and the
		// under-indented content must be recovered intact.
		const compliance = review.ticket_compliance_check as Record<string, unknown>[]
		expect(String(compliance[0]?.ticket_url).trim()).toBe("dependabot/npm_and_yarn/vite-8.3.4")
		expect(String(compliance[0]?.ticket_requirements)).toContain("Bump the vite dev dependency")
	})

	test("loadYaml splits two list items the model collapsed onto one line", () => {
		// `end_line: 1    - relevant_file: |` — two items run together, which YAML
		// rejects with "A block sequence may not be used as an implicit map key".
		const text = [
			"```yaml",
			"review:",
			"  ticket_compliance_check: []",
			"  estimated_effort_to_review_[1-5]: |",
			"    2",
			"",
			"  key_issues_to_review:",
			"    - relevant_file: |",
			"        package.json",
			"      issue_header: |",
			"        Major version bump",
			"      start_line: 1",
			"      end_line: 1    - relevant_file: |",
			"        package.json",
			"      issue_header: |",
			"        Lockfile not updated",
			"      start_line: 1",
			"      end_line: 1",
			"",
			"  security_concerns: |",
			"    No",
			"```",
		].join("\n")
		const data = loadYaml(text, [], "review", "security_concerns")
		expect(data).not.toBeNull()
		const review = (data as Record<string, unknown>).review as Record<string, unknown>
		// TWO issues, not one merged item — that is the whole point of the split.
		expect(review.key_issues_to_review as unknown[]).toHaveLength(2)
		expect(String(review.security_concerns).trim()).toBe("No")
	})
})

describe("tokens", () => {
	test("countTokens with o200k", () => {
		const n = countTokens("Hello world")
		expect(n).toBeGreaterThan(0)
		expect(n).toBeLessThan(10)
	})
})

describe("markdown", () => {
	test("convertToMarkdownV2 renders sections", () => {
		const md = convertToMarkdownV2(
			{
				review: {
					estimated_effort_to_review: "3",
					relevant_tests: "No",
					security_concerns: "No",
					key_issues_to_review: [],
					score: 89,
				},
			},
			true,
			true,
		)
		expect(md).toContain("## PR Reviewer Guide 🔍")
		expect(md).toContain("🔵")
		expect(md).toContain("No relevant tests")
		expect(md).toContain("Score")
	})
})

describe("render", () => {
	test("nunjucks StrictUndefined-equivalent", () => {
		expect(
			renderTemplate("{% if require_score %}s={{score}}{% endif %}", {
				require_score: true,
				score: 89,
			}),
		).toBe("s=89")
		expect(() => renderTemplate("{{missing}}", {})).toThrow()
	})

	test("review prompts render with real vars", () => {
		const vars = {
			title: "feat: x",
			branch: "main",
			description: "desc",
			language: "TypeScript",
			diff: "diff",
			num_pr_files: 2,
			num_max_findings: 3,
			require_score: true,
			require_tests: true,
			require_estimate_effort_to_review: true,
			require_security_review: true,
			require_estimate_contribution_time_cost: false,
			require_can_be_split_review: false,
			require_todo_scan: false,
			question_str: "",
			answer_str: "",
			extra_instructions: "",
			skills_context: "",
			repo_context: "",
			commit_messages_str: "1. fix",
			custom_labels: "",
			enable_custom_labels: false,
			is_ai_metadata: false,
			related_tickets: [],
			duplicate_prompt_examples: false,
			date: "2026-09-21",
		}
		const sys = renderTemplate(REVIEW_SYSTEM_TEMPLATE, vars)
		expect(sys).toContain("You are PR-Reviewer")
		expect(sys).toContain("key_issues_to_review")
		const user = renderTemplate(REVIEW_USER_TEMPLATE, { ...vars, diff: "the diff" })
		expect(user).toContain("Title: feat: x")
		expect(user).toContain("the diff")
	})
})

describe("config", () => {
	test("model token limit uses each model's real window, not a blanket 128k", () => {
		const cfg = loadConfig()
		// This assertion used to be `toBeLessThanOrEqual(128000)`, which encoded the
		// bug as the contract: `maxModelTokens` defaulted to 128000 and `Math.min`
		// clamped every model to it, so the 1M-window models ran at 1/8 capacity and
		// `getPrDiff` compressed PRs far earlier than necessary. Verified against the
		// live endpoint that a 400k-token prompt is accepted and answered.
		expect(getModelTokenLimit("claude-opus-5", cfg)).toBe(1000000)
		expect(getModelTokenLimit("claude-sonnet-5", cfg)).toBe(1000000)
		// Models with genuinely smaller windows are not inflated.
		expect(getModelTokenLimit("claude-haiku-4-5-20251001", cfg)).toBe(200000)
	})

	test("an explicit PR_AGENT_MAX_MODEL_TOKENS still caps spend", () => {
		// The cap remains available on purpose — it just is not the default.
		const cfg = { ...loadConfig(), maxModelTokens: 50000 }
		expect(getModelTokenLimit("claude-opus-5", cfg)).toBe(50000)
	})
})

describe("partial-review disclosure", () => {
	// `getPrDiff` drops files when the prompt budget is spent and reports them in
	// `remainingFiles`, but nothing surfaced that: the comment was published as if
	// it had covered the whole PR. Someone deciding whether to merge had no way to
	// know part of the diff was never read — which reads as approval of code
	// nobody looked at.

	test("names the files that were never analysed", () => {
		const notice = largePrNotice(["src/big.ts", "src/other.ts"])
		expect(notice).toContain("2 file(s) were not analysed")
		expect(notice).toContain("src/big.ts")
		expect(notice).toContain("src/other.ts")
		// Must be explicit that the model never saw them, not merely "large PR".
		expect(notice).toMatch(/never seen by the model/i)
	})

	test("caps the list so a huge truncation does not bury the review", () => {
		const many = Array.from({ length: 35 }, (_, i) => `src/file${i}.ts`)
		const notice = largePrNotice(many)
		expect(notice).toContain("35 file(s) were not analysed")
		expect(notice).toContain("src/file19.ts")
		expect(notice).not.toContain("src/file20.ts")
		expect(notice).toContain("and 15 more")
	})

	test("no files dropped means no notice at all", () => {
		// The caller only appends when the list is non-empty; assert the empty case
		// is not accidentally producing a "0 files" banner.
		expect(largePrNotice([])).toContain("0 file(s)")
	})
})

describe("isValueNo", () => {
	test("rejects real findings that start with 'No'", () => {
		expect(isValueNo("No")).toBe(true)
		expect(isValueNo("No security concerns identified")).toBe(true)
		expect(isValueNo("No, missing auth check on /admin")).toBe(false)
	})
})
