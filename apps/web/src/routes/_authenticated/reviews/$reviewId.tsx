// One review in full: the metadata the pipeline recorded plus the markdown it
// published to GitHub, so an operator can see what the model said without
// opening the PR.

import { useSuspenseQuery } from "@tanstack/react-query"
import { createFileRoute, Link } from "@tanstack/react-router"
import { Badge, STATUS_LABEL, STATUS_TONE } from "#/components/ui/badge.tsx"
import { Button } from "#/components/ui/button.tsx"
import { Card, CardContent, CardHeader, CardTitle } from "#/components/ui/card.tsx"
import { formatWhen } from "#/libs/format-when.ts"
import { orpc } from "#/libs/orpc/client.ts"
import { reviewKeys } from "./-apis/review-keys.ts"

export const Route = createFileRoute("/_authenticated/reviews/$reviewId")({
	component: ReviewDetail,
})

function ReviewDetail() {
	const { reviewId } = Route.useParams()
	const id = Number(reviewId)
	const isValidId = Number.isInteger(id) && id > 0

	if (!isValidId) {
		return (
			<Card>
				<CardHeader>
					<CardTitle>Invalid review ID</CardTitle>
					<p className="text-sm text-slate-500">Review IDs must be positive integers.</p>
				</CardHeader>
				<CardContent>
					<Link to="/reviews" className="text-sm text-blue-600 hover:underline">
						← Back to reviews
					</Link>
				</CardContent>
			</Card>
		)
	}

	return <ReviewDetailView id={id} />
}

function ReviewDetailView({ id }: { id: number }) {
	const { data: row } = useSuspenseQuery(
		orpc.review.get.queryOptions({
			input: { id },
			queryKey: reviewKeys.detail(id),
			// Follow a review that is still moving. Without this the page is a
			// snapshot: opened on a `queued` row it says `queued` forever, however
			// long ago the review actually finished — the same staleness the list
			// had, on the page an operator opens precisely to watch one run.
			refetchInterval: (query) => {
				const s = query.state.data?.status
				return s === "queued" || s === "running" ? 3_000 : false
			},
		}),
	)

	const started = row.startedAt ? new Date(row.startedAt) : null
	const finished = row.finishedAt ? new Date(row.finishedAt) : null

	return (
		<div className="flex flex-col gap-4">
			<header className="flex items-center justify-between">
				<div>
					<Link to="/reviews" className="text-sm text-slate-500 hover:text-slate-900">
						← Review history
					</Link>
					<h1 className="text-xl font-semibold">
						{row.owner}/{row.repo} #{row.pr}
					</h1>
				</div>
				<Badge tone={STATUS_TONE[row.status] ?? "neutral"}>
					{STATUS_LABEL[row.status] ?? row.status}
				</Badge>
			</header>

			<Card>
				<CardHeader>
					<CardTitle>Review details</CardTitle>
				</CardHeader>
				<CardContent>
					<dl className="grid grid-cols-2 gap-x-6 gap-y-2 text-sm md:grid-cols-4">
						<div>
							<dt className="text-slate-500">Tool</dt>
							<dd>{row.kind}</dd>
						</div>
						<div>
							<dt className="text-slate-500">Score</dt>
							<dd className="tabular-nums">{row.score ?? "—"}</dd>
						</div>
						<div>
							<dt className="text-slate-500">Model</dt>
							{/*
							 * Show the SERVED model next to the requested one when they
							 * differ. The gateway is configured with same-named "combo"
							 * aliases that resolve to free-tier models, so a review
							 * requested as `claude-sonnet-5` can be written by
							 * `cat-jam-free`. Rendering only the request made the page
							 * an attribution it could not support.
							 */}
							<dd>
								{row.model ?? "—"}
								{row.servedModel && row.servedModel !== row.model ? (
									<span className="text-amber-600"> → served {row.servedModel}</span>
								) : null}
							</dd>
						</div>
						<div>
							<dt className="text-slate-500">Reviewed commit</dt>
							<dd className="truncate font-mono text-xs">{row.headSha?.slice(0, 12) ?? "—"}</dd>
						</div>
						<div>
							<dt className="text-slate-500">Started</dt>
							<dd>{formatWhen(started)}</dd>
						</div>
						<div>
							<dt className="text-slate-500">Finished</dt>
							<dd>{formatWhen(finished)}</dd>
						</div>
						<div>
							<dt className="text-slate-500">GitHub comment</dt>
							<dd className="truncate font-mono text-xs">{row.githubCommentId ?? "—"}</dd>
						</div>
						<div>
							<dt className="text-slate-500">Duration</dt>
							<dd>
								{started && finished
									? `${Math.round((finished.getTime() - started.getTime()) / 1000)}s`
									: "—"}
							</dd>
						</div>
					</dl>
				</CardContent>
			</Card>

			{row.error ? (
				<Card className="border-red-200">
					<CardHeader>
						<CardTitle className="text-red-700">Review failed</CardTitle>
					</CardHeader>
					<CardContent>
						<pre className="overflow-x-auto text-sm whitespace-pre-wrap text-red-700">
							{row.error}
						</pre>
					</CardContent>
				</Card>
			) : null}

			<Card>
				<CardHeader>
					<CardTitle>Review</CardTitle>
				</CardHeader>
				<CardContent>
					{row.markdown ? (
						<pre className="overflow-x-auto text-sm whitespace-pre-wrap">{row.markdown}</pre>
					) : (
						<p className="text-sm text-slate-500">
							{row.status === "queued"
								? "Queued for review. Results will appear here when the review finishes."
								: row.status === "running"
									? "Review in progress. This page updates automatically."
									: "No review content was recorded."}
						</p>
					)}
				</CardContent>
			</Card>

			<div>
				<Button
					variant="outline"
					size="sm"
					onClick={() => {
						window.open(
							`https://github.com/${row.owner}/${row.repo}/pull/${row.pr}`,
							"_blank",
							"noopener",
						)
					}}
				>
					View PR on GitHub
				</Button>
			</div>
		</div>
	)
}
