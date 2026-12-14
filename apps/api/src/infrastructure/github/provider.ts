// GitHub App provider — port of pr_agent.git_providers.github_provider.
// Split out of the old src/github.ts (Task 3): App auth lives in ./client,
// the PR operations the review pipeline needs live here. Rate-limit-aware retry.

import { createHash } from "node:crypto"
import type { Octokit } from "@octokit/rest"
import { EditType, type FilePatchInfo, isGeneratedOrInvalidFile } from "../../legacy/diff/index.ts"
import type { Config } from "../config/legacy-config.ts"
import { AppAuthClient } from "./client.ts"
import { buildLargeDiff } from "./large-diff.ts"

export interface PullRequestData {
	number: number
	title: string
	body: string
	state: string
	head: { ref: string; sha: string; repo?: { name: string; owner?: { login: string } } }
	base: { ref: string; sha: string }
	htmlUrl: string
	additions: number
	deletions: number
	changedFiles: number
}

export interface GhComment {
	appId?: number | null
	id: number
	body: string
	htmlUrl: string
	createdAt: string
}

const MAX_FILES_ALLOWED_FULL = 50

/**
 * Page size for every list endpoint this provider walks.
 *
 * GitHub's default is 30, and the PR file list default was 30 too — `listFiles`
 * used to ask for `per_page: 100` and stop there, so a PR with more than 100
 * files was reviewed from a silent subset: no error, no notice, just a review
 * that claimed to cover the whole diff. The same class of truncation applies to
 * commits and issue comments.
 */
const LIST_PAGE_SIZE = 100

/**
 * Hard stop for the page walk (30 × 100 = 3000 items).
 *
 * GitHub caps a PR's file list at 3000 anyway, and a server that ignored `page`
 * would otherwise spin forever returning the same full page. Reaching this cap
 * means the list was truncated by GitHub, not by this loop.
 */
const MAX_LIST_PAGES = 30

function matchesPersistentHeader(body: string, header: string): boolean {
	if (body.startsWith(header)) return true
	return body.split("\n").some((line) => {
		const trimmed = line.trim()
		return trimmed.startsWith(header) && !trimmed.startsWith(">")
	})
}

export class GitHubProvider {
	private authClient: AppAuthClient
	private octokit: Octokit
	readonly repo: string // owner/name
	readonly prNumber: number
	private pr: PullRequestData | null = null
	private diffs: FilePatchInfo[] | null = null

	constructor(
		private cfg: Config,
		repoOwner: string,
		repoName: string,
		prNumber: number,
		privateKeyPem: string,
	) {
		this.repo = `${repoOwner}/${repoName}`
		this.prNumber = prNumber
		this.authClient = new AppAuthClient(cfg, privateKeyPem)
		this.octokit = this.authClient.createInstallationOctokit()
	}

	/** Prefetch the installation token so the sync auth hook always has one.
	 *  Every public method that touches `this.octokit` awaits this first (S10). */
	private async ensureToken(): Promise<void> {
		const [owner, repo] = this.repo.split("/")
		await this.authClient.installationToken(owner, repo)
	}

	/**
	 * Walk a paginated list endpoint until a short page, so a list is never
	 * silently truncated at the first 100 entries.
	 *
	 * `per_page` alone is not pagination: `listFiles({ per_page: 100 })` returns
	 * ONE page, and a PR with 101 changed files was reviewed from 100 of them
	 * with no indication that the rest existed. The caller sees the same array
	 * shape as before; only the number of requests changed.
	 */
	private async listAll<T>(fetchPage: (page: number) => Promise<T[]>): Promise<T[]> {
		const all: T[] = []
		for (let page = 1; page <= MAX_LIST_PAGES; page += 1) {
			const batch = await this.retry(() => fetchPage(page))
			all.push(...batch)
			if (batch.length < LIST_PAGE_SIZE) break
		}
		return all
	}

	async getPr(): Promise<PullRequestData> {
		if (this.pr) return this.pr
		await this.ensureToken()
		const [owner, repo] = this.repo.split("/")
		const { data } = await this.retry(() =>
			this.octokit.pulls.get({ owner, repo, pull_number: this.prNumber }),
		)
		this.pr = {
			number: data.number,
			title: data.title,
			body: data.body ?? "",
			state: data.state ?? "",
			head: {
				ref: data.head.ref,
				sha: data.head.sha,
				repo: {
					name: data.head.repo?.name,
					owner: { login: data.head.repo?.owner?.login },
				},
			},
			base: { ref: data.base.ref, sha: data.base.sha },
			htmlUrl: data.html_url,
			additions: data.additions ?? 0,
			deletions: data.deletions ?? 0,
			changedFiles: data.changed_files ?? 0,
		}
		return this.pr
	}

	async getPrDescription(full = true): Promise<string> {
		await this.ensureToken()
		const pr = await this.getPr()
		return (full ? pr.body : pr.body) || ""
	}

	async getTitle(): Promise<string> {
		const pr = await this.getPr()
		return pr.title
	}

	async getPrBranch(): Promise<string> {
		await this.ensureToken()
		const pr = await this.getPr()
		return pr.head.ref
	}

	async getCommits(): Promise<string[]> {
		await this.ensureToken()
		const [owner, repo] = this.repo.split("/")
		const data = await this.listAll((page) =>
			this.octokit.pulls
				.listCommits({ owner, repo, pull_number: this.prNumber, per_page: LIST_PAGE_SIZE, page })
				.then((r) => r.data),
		)
		return data.map((c) => c.commit?.message ?? "")
	}

	async getCommitMessagesStr(_maxTokens: number): Promise<string> {
		const messages = await this.getCommits()
		const str = messages.map((m, i) => `${i + 1}. ${m}`).join("\n")
		return str // caller clips with maxTokens
	}

	async getLanguages(): Promise<Record<string, number>> {
		await this.ensureToken()
		const [owner, repo] = this.repo.split("/")
		const resp = await this.retry(() => this.octokit.rest.repos.listLanguages({ owner, repo }))
		return resp.data as unknown as Record<string, number>
	}

	async getRepoFileContent(path: string, ref: string): Promise<string> {
		await this.ensureToken()
		const [owner, repo] = this.repo.split("/")
		try {
			const { data } = await this.retry(() =>
				this.octokit.repos.getContent({ owner, repo, path, ref }),
			)
			if (Array.isArray(data)) return ""
			if (!("content" in data) || typeof data.content !== "string") return ""
			return Buffer.from(data.content, "base64").toString("utf-8")
		} catch {
			return ""
		}
	}

	async getMergeBaseSha(): Promise<string> {
		await this.ensureToken()
		const pr = await this.getPr()
		const [owner, repo] = this.repo.split("/")
		try {
			const { data } = await this.retry(() =>
				this.octokit.repos.compareCommits({
					owner,
					repo,
					base: pr.base.sha,
					head: pr.head.sha,
				}),
			)
			return data.merge_base_commit?.sha ?? pr.base.sha
		} catch {
			return pr.base.sha
		}
	}

	async getRawDiffFiles(): Promise<{ filename: string; patch: string }[]> {
		await this.ensureToken()
		const [owner, repo] = this.repo.split("/")
		const files = await this.listAll((page) =>
			this.octokit.pulls
				.listFiles({ owner, repo, pull_number: this.prNumber, per_page: LIST_PAGE_SIZE, page })
				.then((r) => r.data),
		)
		return files
			.filter((f): f is typeof f & { filename: string } => Boolean(f.filename))
			.map((f) => ({ filename: f.filename, patch: f.patch ?? "" }))
	}

	async getDiffFiles(): Promise<FilePatchInfo[]> {
		await this.ensureToken()
		if (this.diffs) return this.diffs
		const pr = await this.getPr()
		const mergeBaseSha = await this.getMergeBaseSha()
		const [owner, repo] = this.repo.split("/")

		const files = await this.listAll((page) =>
			this.octokit.pulls
				.listFiles({ owner, repo, pull_number: this.prNumber, per_page: LIST_PAGE_SIZE, page })
				.then((r) => r.data),
		)

		const diffFiles: FilePatchInfo[] = []
		let counterValid = 0
		for (const f of files) {
			const filename = f.filename
			if (!filename || isGeneratedOrInvalidFile(filename)) continue

			let patch = f.patch ?? ""
			let newContent = ""
			let baseContent = ""
			counterValid++
			const avoidLoad = counterValid >= MAX_FILES_ALLOWED_FULL && patch.length > 0
			if (!avoidLoad) {
				if (f.status !== "removed") {
					newContent = await this.getRepoFileContent(filename, pr.head.sha)
				}
				if (f.status !== "added") {
					baseContent = await this.getRepoFileContent(f.previous_filename ?? filename, mergeBaseSha)
				}
			}
			if (newContent.includes("\0") || baseContent.includes("\0")) continue
			if (!patch) {
				// build diff from base/head
				patch = buildLargeDiff(filename, baseContent, newContent)
				if (!patch && f.status === "renamed" && f.previous_filename) {
					patch = `@@ -0,0 +0,0 @@\n# Renamed from ${f.previous_filename} to ${filename}`
				}
			}
			if (!patch) continue

			let editType: EditType
			switch (f.status) {
				case "added":
					editType = EditType.ADDED
					break
				case "removed":
					editType = EditType.DELETED
					break
				case "renamed":
					editType = EditType.RENAMED
					break
				default:
					editType = EditType.MODIFIED
			}
			const numPlus = f.additions ?? 0
			const numMinus = f.deletions ?? 0
			diffFiles.push({
				filename,
				baseFile: baseContent,
				headFile: newContent,
				patch,
				editType,
				numPlusLines: numPlus,
				numMinusLines: numMinus,
			})
		}
		this.diffs = diffFiles
		return diffFiles
	}

	// ── publishing ──────────────────────────────────────────────────────────

	async publishComment(body: string, _isTemporary = false): Promise<GhComment> {
		await this.ensureToken()
		const [owner, repo] = this.repo.split("/")
		const { data } = await this.retry(() =>
			this.octokit.issues.createComment({
				owner,
				repo,
				issue_number: this.prNumber,
				body,
			}),
		)
		return {
			id: data.id,
			body: data.body ?? "",
			htmlUrl: data.html_url,
			createdAt: data.created_at,
		}
	}

	async editComment(commentId: number, body: string): Promise<void> {
		await this.ensureToken()
		const [owner, repo] = this.repo.split("/")
		await this.retry(() =>
			this.octokit.issues.updateComment({ owner, repo, comment_id: commentId, body }),
		)
	}

	async deleteComment(commentId: number): Promise<void> {
		await this.ensureToken()
		const [owner, repo] = this.repo.split("/")
		await this.retry(() =>
			this.octokit.issues.deleteComment({ owner, repo, comment_id: commentId }),
		)
	}

	async listIssueComments(): Promise<GhComment[]> {
		await this.ensureToken()
		const [owner, repo] = this.repo.split("/")
		const data = await this.listAll((page) =>
			this.octokit.issues
				.listComments({
					owner,
					repo,
					issue_number: this.prNumber,
					per_page: LIST_PAGE_SIZE,
					page,
				})
				.then((r) => r.data),
		)
		return data.map((c) => ({
			id: c.id,
			body: c.body ?? "",
			htmlUrl: c.html_url,
			createdAt: c.created_at,
			appId: c.performed_via_github_app?.id ?? null,
		}))
	}

	async addLabels(labelNames: string[]): Promise<void> {
		await this.ensureToken()
		const [owner, repo] = this.repo.split("/")
		if (!labelNames.length) return
		await this.retry(() =>
			this.octokit.issues.addLabels({
				owner,
				repo,
				issue_number: this.prNumber,
				labels: labelNames,
			}),
		)
	}

	async getLabels(): Promise<string[]> {
		await this.ensureToken()
		const [owner, repo] = this.repo.split("/")
		// Paged like every other list: a missing label is not cosmetic here —
		// callers use this to decide whether the worker has already handled a PR,
		// and a label past the first page read as absent.
		const data = await this.listAll((page) =>
			this.octokit.issues
				.listLabelsOnIssue({
					owner,
					repo,
					issue_number: this.prNumber,
					per_page: LIST_PAGE_SIZE,
					page,
				})
				.then((r) => r.data),
		)
		return data.map((l) => l.name)
	}

	/** Update the PR title/body (PATCH /pulls/{n}). Mirrors
	 *  git_provider.publish_description. */
	async updateDescription(title: string | null, body: string): Promise<void> {
		await this.ensureToken()
		const [owner, repo] = this.repo.split("/")
		await this.retry(() =>
			this.octokit.pulls.update({
				owner,
				repo,
				pull_number: this.prNumber,
				...(title !== null ? { title } : {}),
				body,
			}),
		)
	}

	/** Link to the relevant line in the PR diff files view. Mirrors
	 *  pr_agent get_line_link: SHA-256 hex of the filename as the diff anchor,
	 *  /pull/{n}/files#diff-<sha>R<start>-R<end>. */
	async getLineLink(
		filename: string,
		relevantLineStart = 1,
		relevantLineEnd?: number,
	): Promise<string> {
		// Warm the PR cache: getPr() memoises into this.pr, which getLineLink relies
		// on. The returned value is intentionally unused here.
		await this.getPr()
		const shaFile = createHash("sha256").update(filename, "utf8").digest("hex")
		let anchor: string
		if (relevantLineStart === -1) {
			anchor = `#diff-${shaFile}`
		} else if (relevantLineEnd && relevantLineEnd > relevantLineStart) {
			anchor = `#diff-${shaFile}R${relevantLineStart}-R${relevantLineEnd}`
		} else {
			anchor = `#diff-${shaFile}R${relevantLineStart}`
		}
		return `https://github.com/${this.repo}/pull/${this.prNumber}/files${anchor}`
	}

	async getPrUrl(): Promise<string> {
		const pr = await this.getPr()
		return pr.htmlUrl
	}

	/** Persistent comment: find a previous comment containing `header` and
	 *  update it in place; else create new. Cleans up any duplicate comments
	 *  from prior runs to keep the PR timeline tidy. Mirrors pr_agent behavior.
	 *
	 *  EVERY PUBLISHED BODY NAMES THE COMMIT IT REVIEWED, on both arms. The
	 *  marker used to be added only when an existing comment was EDITED, so the
	 *  first review on a PR carried no commit at all — and a consumer that has
	 *  to decide "is this review of the head I am looking at?" could not tell a
	 *  fresh review from a superseded one. The worker's `findReviewComment`
	 *  refuses a review with no marker for exactly that reason, so a create
	 *  without one would be re-triggered forever. */
	async publishPersistentComment(
		content: string,
		initialHeader: string,
		name = "review",
		finalUpdateMessage = true,
	): Promise<void> {
		const comments = await this.listIssueComments()
		const matching = comments.filter(
			(c) =>
				c.appId != null &&
				String(c.appId) === this.cfg.github.appId &&
				matchesPersistentHeader(c.body, initialHeader),
		)
		// `getLatestCommitUrl` returns the head SHA (not a URL, despite the name
		// it inherited): the marker is a commit identity, and the worker matches
		// it against the head it is processing.
		const latestCommitUrl = await this.getLatestCommitUrl()
		const updatedHeader = `${initialHeader}\n\n#### (${name.charAt(0).toUpperCase() + name.slice(1)} updated until commit ${latestCommitUrl})\n`
		// S9: always publish the fresh content. If it lacks the header (e.g. a
		// review with no findings renders without one) prepend the updated
		// header, otherwise the next run could not find this comment.
		const stamped = content.includes(initialHeader)
			? content.replace(initialHeader, updatedHeader)
			: `${updatedHeader}\n${content}`
		if (matching.length > 0) {
			const target = matching[matching.length - 1]
			const duplicates = matching.slice(0, -1)
			for (const dup of duplicates) {
				try {
					await this.deleteComment(dup.id)
				} catch {
					// best-effort cleanup of stale duplicates
				}
			}

			await this.editComment(target.id, stamped)
			if (finalUpdateMessage) {
				const commitHref = latestCommitUrl.startsWith("http")
					? latestCommitUrl
					: `${target.htmlUrl.replace(/\/pull\/\d+.*$/, "")}/commit/${latestCommitUrl}`
				await this.publishComment(
					`**[Persistent ${name}](<${target.htmlUrl}>)** updated to latest commit [${latestCommitUrl}](${commitHref})`,
				)
			}
			return
		}
		await this.publishComment(stamped)
	}

	async getLatestCommitUrl(): Promise<string> {
		const pr = await this.getPr()
		return pr.head.sha
	}

	async removeInitialComment(initialBodyContains: string): Promise<void> {
		const comments = await this.listIssueComments()
		for (const c of comments) {
			if (c.body.includes(initialBodyContains) && c.body.includes("Preparing review")) {
				await this.deleteComment(c.id)
			}
		}
	}

	private async retry<T>(fn: () => Promise<T>): Promise<T> {
		let lastErr: unknown
		for (let attempt = 0; attempt < this.cfg.github.rateLimitRetries; attempt++) {
			try {
				return await fn()
			} catch (e) {
				lastErr = e
				const err = e as {
					status?: number
					message?: string
					response?: { headers?: Record<string, string | undefined> }
				}
				const headers = err.response?.headers ?? {}
				const msg = (err.message ?? "").toLowerCase()
				const isRateLimit =
					err.status === 429 ||
					(err.status === 403 &&
						(headers["x-ratelimit-remaining"] === "0" ||
							headers["retry-after"] !== undefined ||
							msg.includes("rate limit") ||
							msg.includes("abuse") ||
							msg.includes("secondary rate"))) ||
					msg.includes("rate limit")
				if (isRateLimit) {
					const delay =
						this.cfg.github.rateLimitDelaySec * 2 ** attempt * 1000 + Math.random() * 1000
					await new Promise((r) => setTimeout(r, delay))
					continue
				}
				throw e
			}
		}
		throw lastErr
	}
}
