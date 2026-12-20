// Review dashboard: the list every visit lands on.
//
// Layout: headline counters (per-status from the same table the list reads,
// plus the worker queue's own pending/running counters), a filter bar with a
// repository search and status tabs, and the history table. The page is the
// operator's only view of what the worker is doing, so anything that changes
// on its own (queued → running → completed) polls while work is live and
// stops polling when the queue is idle.

import { keepPreviousData, useQuery, useSuspenseQuery } from "@tanstack/react-query"
import { createFileRoute, Link, useNavigate } from "@tanstack/react-router"
import { useEffect, useState } from "react"
import { Badge, KIND_LABEL, STATUS_LABEL, STATUS_TONE } from "#/components/ui/badge.tsx"
import { Button } from "#/components/ui/button.tsx"
import { Card, CardContent } from "#/components/ui/card.tsx"
import { Input } from "#/components/ui/input.tsx"
import { cn } from "#/libs/clsx.ts"
import { elapsedSeconds, formatDuration, formatWhen } from "#/libs/format-when.ts"
import { orpc } from "#/libs/orpc/client.ts"
import { queueKeys, reviewKeys } from "./-apis/review-keys.ts"

const VALID_STATUSES = new Set(["success", "failed", "running", "queued"])

export const Route = createFileRoute("/_authenticated/reviews/")({
	validateSearch: (search: Record<string, unknown>): { status?: string } => ({
		status:
			typeof search.status === "string" && VALID_STATUSES.has(search.status)
				? search.status
				: undefined,
	}),
	component: ReviewsPage,
})

const STATUSES = ["", "success", "failed", "running", "queued"] as const
const PAGE_SIZE = 25

/**
 * How often the live counters are re-read.
 *
 * The header is the only place `queued` and `running` are visible as NUMBERS, so
 * it has to be able to notice a review that starts or finishes on its own. Ten
 * seconds against one `GROUP BY` is cheap; the alternative — a header that only
 * moves when the operator clicks Refresh — is what made the old numbers look
 * frozen and wrong.
 */
const COUNTS_POLL_MS = 10_000

/**
 * How often the LIST is re-read, and only while there is live work.
 *
 * A row used to sit on `queued` until somebody pressed Refresh, because the
 * transition to `running`/`success` happened server-side after the fetch. The
 * status column was therefore correct at fetch time and wrong from then on,
 * which reads as a broken queue rather than a stale page.
 */
const LIVE_POLL_MS = 4_000

function scoreClass(score: number | string | null | undefined): string {
	const value = typeof score === "number" ? score : Number(score)
	if (score === null || score === undefined || !Number.isFinite(value)) {
		return "bg-slate-100 text-slate-500 ring-slate-200"
	}
	if (value >= 8) return "bg-emerald-50 text-emerald-700 ring-emerald-200"
	if (value >= 5) return "bg-amber-50 text-amber-800 ring-amber-200"
	return "bg-red-50 text-red-700 ring-red-200"
}

function SearchIcon() {
	return (
		<svg viewBox="0 0 24 24" fill="none" className="size-4" aria-hidden="true">
			<circle cx="11" cy="11" r="6" stroke="currentColor" strokeWidth="2" />
			<path d="m16 16 4 4" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
		</svg>
	)
}

function RefreshIcon({ spinning }: { spinning: boolean }) {
	return (
		<svg
			viewBox="0 0 24 24"
			fill="none"
			className={cn("size-4", spinning && "animate-spin")}
			aria-hidden="true"
		>
			<path
				d="M20 12a8 8 0 1 1-2.34-5.66M20 4v4h-4"
				stroke="currentColor"
				strokeWidth="2"
				strokeLinecap="round"
				strokeLinejoin="round"
			/>
		</svg>
	)
}

function StatCard({
	label,
	value,
	hint,
	accent,
}: {
	label: string
	value: number
	hint?: string
	accent: "slate" | "emerald" | "red" | "sky"
}) {
	const accents: Record<string, string> = {
		slate: "bg-slate-900",
		emerald: "bg-emerald-500",
		red: "bg-red-500",
		sky: "bg-sky-500",
	}
	return (
		<Card className="relative overflow-hidden">
			<CardContent className="flex flex-col gap-1 p-5">
				<span className={cn("absolute inset-x-0 top-0 h-0.5", accents[accent])} />
				<span className="text-xs font-medium tracking-wide text-slate-500 uppercase">{label}</span>
				<span className="text-2xl font-semibold tabular-nums text-slate-900">{value}</span>
				{hint ? <span className="text-xs text-slate-400">{hint}</span> : null}
			</CardContent>
		</Card>
	)
}

function ReviewsPage() {
	const navigate = useNavigate()
	const { status } = Route.useSearch()
	const [repoFilter, setRepoFilter] = useState("")
	const [debouncedRepo, setDebouncedRepo] = useState("")
	const [page, setPage] = useState(0)

	useEffect(() => {
		const timer = setTimeout(() => {
			setDebouncedRepo(repoFilter.trim())
		}, 250)
		return () => clearTimeout(timer)
	}, [repoFilter])

	const input = {
		status: (status || undefined) as never,
		repo: debouncedRepo || undefined,
		limit: PAGE_SIZE,
		offset: page * PAGE_SIZE,
	}

	// Per-status counts, from the same table the list reads, so the header and
	// the rows cannot disagree.
	const { data: counts, refetch: refetchCounts } = useSuspenseQuery(
		orpc.review.counts.queryOptions({
			queryKey: reviewKeys.counts(),
			refetchInterval: COUNTS_POLL_MS,
		}),
	)
	const live = (counts?.queued ?? 0) + (counts?.running ?? 0)
	const totalAll =
		(counts?.queued ?? 0) + (counts?.running ?? 0) + (counts?.success ?? 0) + (counts?.failed ?? 0)

	// The worker queue's own counters: pending is work waiting to start, and
	// `running` here is the worker side of the same idea as the review status.
	const { data: queue } = useQuery(
		orpc.queue.stats.queryOptions({
			queryKey: queueKeys.stats(),
			refetchInterval: live > 0 ? COUNTS_POLL_MS : 30_000,
		}),
	)

	const { data, isFetching, refetch } = useQuery(
		orpc.review.list.queryOptions({
			input,
			queryKey: reviewKeys.list(input),
			placeholderData: keepPreviousData,
			// Only while something is actually in flight: an idle history page
			// must not poll a database every 4 seconds forever.
			refetchInterval: live > 0 ? LIVE_POLL_MS : false,
		}),
	)

	const onRefresh = (): void => {
		void refetch()
		void refetchCounts()
	}

	const rows = data?.rows ?? []
	const total = data?.total ?? 0
	const totalPages = Math.max(1, Math.ceil(total / PAGE_SIZE))
	useEffect(() => {
		if (page >= totalPages) setPage(totalPages - 1)
	}, [page, totalPages])

	return (
		<div className="flex flex-col gap-6">
			<header className="flex flex-wrap items-end justify-between gap-4">
				<div>
					<h1 className="text-2xl font-semibold tracking-tight text-slate-900">Reviews</h1>
					<p className="mt-1 text-sm text-slate-500">
						Every pull request review the worker has run, newest first.
					</p>
				</div>
				<div className="flex items-center gap-2">
					{live > 0 ? (
						<span className="inline-flex items-center gap-2 rounded-full border border-sky-200 bg-sky-50 px-3 py-1.5 text-xs font-medium text-sky-700">
							<span className="size-1.5 animate-pulse rounded-full bg-sky-500" />
							{counts?.running ?? 0} reviewing · {counts?.queued ?? 0} queued
						</span>
					) : null}
					<Button variant="outline" size="sm" onClick={onRefresh} disabled={isFetching}>
						<RefreshIcon spinning={isFetching} />
						{isFetching ? "Refreshing…" : "Refresh"}
					</Button>
				</div>
			</header>

			<section className="grid grid-cols-2 gap-3 lg:grid-cols-4">
				<StatCard
					label="Total reviews"
					value={totalAll}
					hint="Tracked history, all statuses"
					accent="slate"
				/>
				<StatCard
					label="Completed"
					value={counts?.success ?? 0}
					hint="Finished without error"
					accent="emerald"
				/>
				<StatCard
					label="Failed"
					value={counts?.failed ?? 0}
					hint="Errored during review"
					accent="red"
				/>
				<StatCard
					label="In queue"
					value={live}
					hint={
						queue
							? `${queue.pending} pending · ${queue.running} running on the worker`
							: "Waiting or running now"
					}
					accent="sky"
				/>
			</section>

			<Card>
				<div className="flex flex-col gap-3 border-b border-slate-200 p-4 lg:flex-row lg:items-center lg:justify-between">
					<div className="relative w-full lg:max-w-xs">
						<span className="pointer-events-none absolute top-1/2 left-3 -translate-y-1/2 text-slate-400">
							<SearchIcon />
						</span>
						<Input
							placeholder="Filter by repository"
							value={repoFilter}
							onChange={(e) => {
								setRepoFilter(e.target.value)
								setPage(0)
							}}
							className="pl-9"
						/>
					</div>
					<div className="flex flex-wrap items-center gap-1.5">
						{STATUSES.map((s) => {
							const active = (status ?? "") === s
							return (
								<button
									key={s || "all"}
									type="button"
									onClick={() => {
										void navigate({
											to: "/reviews",
											search: s ? { status: s } : {},
										})
										setPage(0)
									}}
									className={cn(
										"inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-sm font-medium transition-colors",
										active
											? "bg-slate-900 text-white shadow-sm"
											: "text-slate-600 hover:bg-slate-100 hover:text-slate-900",
									)}
								>
									{STATUS_LABEL[s] ?? "All"}
									{/* The count beside each filter, so a status with no rows says so
									    instead of looking like a filter that does not work. */}
									{s && counts ? (
										<span
											className={cn(
												"rounded px-1.5 text-xs tabular-nums",
												active ? "bg-white/15 text-white" : "bg-slate-100 text-slate-500",
											)}
										>
											{counts[s]}
										</span>
									) : null}
								</button>
							)
						})}
					</div>
				</div>

				<CardContent className="p-0">
					{/* Desktop table */}
					<div className="hidden md:block">
						<table className="w-full text-sm">
							<thead className="border-b border-slate-200 bg-slate-50/70 text-left text-xs tracking-wide text-slate-500 uppercase">
								<tr>
									<th className="px-5 py-2.5 font-medium">Pull request</th>
									<th className="px-5 py-2.5 font-medium">Status</th>
									<th className="px-5 py-2.5 font-medium">Score</th>
									<th className="px-5 py-2.5 font-medium">Model</th>
									<th className="px-5 py-2.5 font-medium">Duration</th>
									<th className="px-5 py-2.5 font-medium">When</th>
									<th className="px-5 py-2.5" />
								</tr>
							</thead>
							<tbody>
								{rows.length === 0 ? (
									<tr>
										<td colSpan={7} className="px-5 py-14 text-center">
											<EmptyState hasFilter={Boolean(status || debouncedRepo)} />
										</td>
									</tr>
								) : (
									rows.map((row) => (
										<tr
											key={row.id}
											className="group border-b border-slate-100 last:border-0 hover:bg-slate-50/70"
										>
											<td className="px-5 py-3">
												<Link
													to="/reviews/$reviewId"
													params={{ reviewId: String(row.id) }}
													className="font-medium text-slate-900 hover:text-sky-700 hover:underline"
												>
													{row.owner}/{row.repo} <span className="text-slate-400">#{row.pr}</span>
												</Link>
												<span className="ml-2 rounded bg-slate-100 px-1.5 py-0.5 text-[11px] font-medium text-slate-500">
													{KIND_LABEL[row.kind] ?? row.kind}
												</span>
											</td>
											<td className="px-5 py-3">
												<Badge tone={STATUS_TONE[row.status] ?? "neutral"}>
													{STATUS_LABEL[row.status] ?? row.status}
												</Badge>
											</td>
											<td className="px-5 py-3">
												<span
													className={cn(
														"inline-flex min-w-9 justify-center rounded-md px-2 py-0.5 text-xs font-semibold tabular-nums ring-1 ring-inset",
														scoreClass(row.score),
													)}
												>
													{row.score ?? "—"}
												</span>
											</td>
											<td className="max-w-[14rem] px-5 py-3 text-slate-600">
												<span className="block truncate">{row.model ?? "—"}</span>
												{/* Served model in parens when the gateway substituted it. */}
												{row.servedModel && row.servedModel !== row.model ? (
													<span className="block truncate text-xs text-amber-600">
														served {row.servedModel}
													</span>
												) : null}
											</td>
											<td className="px-5 py-3 text-slate-600 tabular-nums">
												{formatDuration(elapsedSeconds(row.startedAt, row.finishedAt))}
											</td>
											<td className="px-5 py-3 whitespace-nowrap text-slate-600">
												{formatWhen(row.createdAt)}
											</td>
											<td className="px-5 py-3 text-right">
												<Link
													to="/reviews/$reviewId"
													params={{ reviewId: String(row.id) }}
													className="text-slate-300 transition-colors group-hover:text-slate-600"
													aria-label={`Open review ${row.id}`}
												>
													→
												</Link>
											</td>
										</tr>
									))
								)}
							</tbody>
						</table>
					</div>

					{/* Mobile cards */}
					<div className="divide-y divide-slate-100 md:hidden">
						{rows.length === 0 ? (
							<div className="px-5 py-12 text-center">
								<EmptyState hasFilter={Boolean(status || debouncedRepo)} />
							</div>
						) : (
							rows.map((row) => (
								<Link
									key={row.id}
									to="/reviews/$reviewId"
									params={{ reviewId: String(row.id) }}
									className="flex flex-col gap-2 p-4 hover:bg-slate-50"
								>
									<div className="flex items-start justify-between gap-3">
										<span className="font-medium text-slate-900">
											{row.owner}/{row.repo} <span className="text-slate-400">#{row.pr}</span>
										</span>
										<Badge tone={STATUS_TONE[row.status] ?? "neutral"}>
											{STATUS_LABEL[row.status] ?? row.status}
										</Badge>
									</div>
									<div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-slate-500">
										<span>{KIND_LABEL[row.kind] ?? row.kind}</span>
										<span className="tabular-nums">score {row.score ?? "—"}</span>
										<span>{formatWhen(row.createdAt)}</span>
									</div>
								</Link>
							))
						)}
					</div>
				</CardContent>
			</Card>

			{total > PAGE_SIZE ? (
				<div className="flex items-center justify-between gap-3">
					<span className="text-sm text-slate-500">
						Showing {page * PAGE_SIZE + 1}–{Math.min((page + 1) * PAGE_SIZE, total)} of {total}
					</span>
					<div className="flex items-center gap-2">
						<Button
							variant="outline"
							size="sm"
							disabled={page === 0}
							onClick={() => setPage((p) => p - 1)}
						>
							Previous
						</Button>
						<span className="text-sm text-slate-500 tabular-nums">
							Page {page + 1} of {totalPages}
						</span>
						<Button
							variant="outline"
							size="sm"
							disabled={(page + 1) * PAGE_SIZE >= total}
							onClick={() => setPage((p) => p + 1)}
						>
							Next
						</Button>
					</div>
				</div>
			) : null}
		</div>
	)
}

function EmptyState({ hasFilter }: { hasFilter: boolean }) {
	return (
		<div className="mx-auto flex max-w-sm flex-col items-center gap-2">
			<span className="flex size-10 items-center justify-center rounded-full bg-slate-100 text-slate-400">
				<SearchIcon />
			</span>
			<p className="text-sm font-medium text-slate-700">
				{hasFilter ? "No matching reviews" : "No reviews yet"}
			</p>
			{/* History is written when a review RUNS, so every job completed
			    before that was added left no row. Saying only "No reviews yet"
			    over an empty table reads as data loss to an operator who knows
			    reviews have happened — name the reason here instead of leaving
			    them to guess. */}
			<p className="text-xs text-slate-400">
				{hasFilter
					? "Try a different repository or status filter."
					: "Review history starts when tracking is enabled. Earlier reviews are not included. Open a PR to see new reviews."}
			</p>
		</div>
	)
}
