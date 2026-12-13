import type { WorkerDeps } from "../pr/pipeline.ts"
import type { Report } from "../report.ts"

/** Runtime collaborators shared by the CLI modes; configuration stays in the entry point. */
export interface WorkerCliContext {
	buildDeps(opts: { dry: boolean; report: Report }): WorkerDeps
	webhookSecret: string
	/** Register the active lock so the entry point can release it on SIGTERM. */
	setReleaseHeld(release: (() => void) | null): void
	/**
	 * The lock file the timer modes claim. Defaults to `LOCK_FILE`.
	 *
	 * A TEST SEAM, and a necessary one: `/tmp/pr-queue-worker.lock` is the path a
	 * LIVE worker holds on this host every five minutes. A test that writes or
	 * deletes that path either dies on `EPERM` (the file belongs to `pr-agent`,
	 * the test runs as another user) or — worse — unlinks a lock a running tick
	 * believes it holds, letting a second worker in. Neither is a thing a test
	 * may do to the production lock. Production passes nothing, so the default
	 * stands and `run-worker.sh --maintain` is unchanged.
	 */
	lockPath?: string
}
