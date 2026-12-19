// The disk does not fail loudly, and that is the whole reason this exists.
//
// MEASURED on the box: `/` was 103G of 116G — 90% — with 13G left. The worker
// clones a repo into `/tmp/pr-queue-work` for every unit of work, and the pnpm
// store and cargo registry grow alongside it. Nothing pruned either. At 100% the
// failure is not "a review failed": the API cannot write its queue, the deploy
// job cannot unpack a tarball, and the service that would tell you about it is
// the one that is down.
//
// So the guard does three things, cheapest first:
//   1. MEASURE — one `statfs`, no writes.
//   2. REAP — delete workdirs this worker created and nobody is using any more.
//      Only names this project owns (`_vuln_`, `pr-queue-`) and only directories
//      older than the age floor, so an in-flight run cannot lose its tree.
//   3. PRUNE CACHES — the toolchain caches the worker's own runs accumulate in
//      its home: `uv cache clean`, `npm cache clean --force`, `pnpm store prune`.
//      Only caches with a tool-owned prune path; installed toolchains
//      (`~/.rustup`, `~/.cargo/bin`, `~/.local/bin`) are load-bearing and stay.
//
// If it is STILL above the hard limit after that, the caller refuses to start
// rather than fill the last gigabytes: a skipped run is recoverable, a full disk
// is an outage.

import { spawnSync } from "node:child_process"
import { readdirSync, rmSync, statfsSync, statSync } from "node:fs"
import { homedir } from "node:os"
import { dirname, join } from "node:path"

/** What the guard needs from the filesystem and the process runner. */
export type DiskGuardDeps = {
	/** Bytes free and total for a path. */
	usage: (path: string) => { freeBytes: number; totalBytes: number }
	/** Names inside a directory, or [] when it does not exist. */
	list: (path: string) => { name: string; isDirectory: boolean; mtimeMs: number }[]
	/** Remove a directory tree. */
	remove: (path: string) => void
	/** Run a cache-pruning command; returns whether it exited 0. */
	prune: (argv: string[]) => { code: number }
	/**
	 * The biggest directories under a path, for the report.
	 *
	 * WHY REPORT AT ALL. Measured on this box: `/` is 89% full and the top consumer
	 * is `/home` at 58G — `/var/lib/pr-agent-server` is 3.0G and the cargo registry
	 * 36M. So the reaper is correct hygiene for the worker's own growth and will
	 * never be the cure for this disk. Printing the real consumers is what makes
	 * the number actionable; guessing at caches is what makes a guard feel useless.
	 */
	scan?: (path: string) => { path: string; bytes: number }[]
	now: () => number
	log: (line: string) => void
}

export type DiskGuardOptions = {
	/** Where the worker's clones live. */
	base: string
	/**
	 * Used-space percentage that triggers the reaper. 85 leaves room to work.
	 */
	reapAtPct?: number
	/**
	 * Used-space percentage above which the caller must NOT start new work.
	 */
	refuseAtPct?: number
	/** Workdirs younger than this are left alone — they may be in flight. */
	maxAgeMs?: number
	/** Only names starting with one of these are ever removed. */
	ownedPrefixes?: readonly string[]
	/** Skip the cache prune (tests, or a box where it is not installed). */
	pruneCaches?: boolean
	/**
	 * The filesystem whose fullness breaks the machine, measured alongside `base`.
	 *
	 * THEY ARE NOT THE SAME FILESYSTEM AND THAT MATTERS. Measured on this box:
	 * `/tmp` is a 7.9G tmpfs at 15% while `/` is a 116G disk at 90% — so a guard
	 * that only looked at the clone directory reported "14%, nothing to do" while
	 * the disk that the deploy unpacks into was nearly full. The thresholds are
	 * applied to the WORST of the two.
	 */
	systemPath?: string
	/**
	 * The worker's own home, where its toolchain caches accumulate.
	 * Defaults to the process HOME (the unit sets HOME=/var/lib/pr-agent-server).
	 */
	cacheHome?: string
}

export type DiskGuardResult = {
	usedPctBefore: number
	usedPctAfter: number
	removed: number
	freedBytes: number
	pruned: string[]
	/** True when the caller must refuse to start new work. */
	refuse: boolean
}

/** Bytes → a short human string, because `13.4G` is what an operator reads. */
export function formatBytes(bytes: number): string {
	const units = ["B", "K", "M", "G", "T"]
	let value = bytes
	let unit = 0
	while (value >= 1024 && unit < units.length - 1) {
		value /= 1024
		unit += 1
	}
	return `${value.toFixed(unit === 0 ? 0 : 1)}${units[unit]}`
}

/**
 * Reap workdirs this project created that nobody is using any more.
 *
 * AGE FLOOR, NOT "everything but the newest": two runs can overlap (the 5-minute
 * tick and the nightly fixer take different locks only by convention), and a
 * directory mtime is touched when the clone is written, not when the run ends.
 * Six hours is far longer than any review or fix run takes and far shorter than
 * the disk filling up.
 */
export function reapWorkdirs(
	deps: Pick<DiskGuardDeps, "list" | "remove" | "now" | "log">,
	opts: Required<Pick<DiskGuardOptions, "base" | "maxAgeMs" | "ownedPrefixes">>,
): { removed: number; freedBytes: number } {
	const cutoff = deps.now() - opts.maxAgeMs
	let removed = 0
	const freedBytes = 0

	for (const entry of deps.list(opts.base)) {
		if (!entry.isDirectory) continue
		if (!opts.ownedPrefixes.some((prefix) => entry.name.startsWith(prefix))) continue
		if (entry.mtimeMs > cutoff) continue
		try {
			deps.remove(`${opts.base}/${entry.name}`)
			removed += 1
			// The size is not measured: walking a tree to report bytes costs the same
			// I/O the delete is trying to free, and the number an operator needs is
			// the free space AFTER, which is measured directly below.
		} catch (err) {
			deps.log(`   ⚠️ could not remove ${entry.name}: ${(err as Error).message}`)
		}
	}
	return { removed, freedBytes }
}

/**
 * The commands that clear the worker's own regenerable toolchain caches.
 *
 * WHY HOME AND NOT JUST THE PNPM STORE. MEASURED 2026-12-19: the box sat at 95%
 * and the guard refused every tick while the worker's own service home held
 * 8.0G — 5.0G of it `~/.cache/uv` (torch + CUDA pulled by an AI-fix run on a
 * Python PR) and 0.3G `~/.npm`. The guard reaped `/tmp/pr-queue-work`, which is
 * a tmpfs here, and ran `pnpm store prune`, which freed nothing: the caches that
 * actually fill `/` were invisible to it, so a refusal had no way back.
 *
 * ONLY CACHES WITH A TOOL-OWNED PRUNE PATH are listed. Installed toolchains
 * (`~/.rustup`, `~/.cargo/bin`, `~/.local/bin`) are load-bearing — the agent
 * needs them to run — and are never touched. `uv` lives in the service home's
 * `.local/bin`, which is not on the unit's PATH, so it is addressed absolutely.
 */
export function cachePruneCommands(home: string, list: DiskGuardDeps["list"]): string[][] {
	const names = (dir: string): string[] => list(dir).map((entry) => entry.name)
	const commands: string[][] = [["pnpm", "store", "prune"]]
	if (names(join(home, ".cache")).includes("uv")) {
		const uv = names(join(home, ".local", "bin")).includes("uv")
			? join(home, ".local", "bin", "uv")
			: "uv"
		commands.push([uv, "cache", "clean"])
	}
	if (names(join(home, ".npm")).includes("_cacache")) {
		commands.push(["npm", "cache", "clean", "--force"])
	}
	return commands
}

/**
 * Run the guard. Returns what happened; the CALLER decides what a refusal means
 * for its own work (the fixer reports and exits 0, the tick exits non-zero so
 * systemd notices).
 */
export function guardDisk(deps: DiskGuardDeps, opts: DiskGuardOptions): DiskGuardResult {
	const reapAtPct = opts.reapAtPct ?? 85
	const refuseAtPct = opts.refuseAtPct ?? 95
	const maxAgeMs = opts.maxAgeMs ?? 6 * 60 * 60 * 1000
	const ownedPrefixes = opts.ownedPrefixes ?? ["_vuln_", "pr-queue-"]
	const cacheHome = opts.cacheHome ?? process.env.HOME ?? homedir()

	const pct = (u: { freeBytes: number; totalBytes: number }): number =>
		u.totalBytes === 0 ? 0 : Math.round(((u.totalBytes - u.freeBytes) / u.totalBytes) * 100)

	const systemPath = opts.systemPath ?? "/"
	const worstPct = (): number => Math.max(pct(deps.usage(opts.base)), pct(deps.usage(systemPath)))

	const baseBefore = deps.usage(opts.base)
	const systemBefore = deps.usage(systemPath)
	const usedPctBefore = Math.max(pct(baseBefore), pct(systemBefore))
	let removed = 0
	let freedBytes = 0
	const pruned: string[] = []

	if (usedPctBefore >= reapAtPct) {
		deps.log(
			`disk: ${usedPctBefore}% used (${formatBytes(Math.min(baseBefore.freeBytes, systemBefore.freeBytes))} free) — reaping workdirs older than ${Math.round(maxAgeMs / 3_600_000)}h`,
		)
		const reaped = reapWorkdirs(deps, { base: opts.base, maxAgeMs, ownedPrefixes })
		removed = reaped.removed
		freedBytes = reaped.freedBytes
		if (removed > 0) deps.log(`disk: removed ${removed} stale workdir(s)`)

		// Caches only once the cheap reaping has not been enough: pruning them
		// costs a re-download on the next run, so it is the second resort.
		//
		// ONE COMMAND PER CACHE, and failures are REPORTED rather than dropped.
		// The first version ran `cargo cache clean` too, which is not installed
		// on this box — it exited 127 and vanished into the `if (code === 0)`
		// branch, so the log claimed a cleanup that never happened. `cargo`'s
		// registry is 36M here: not worth a destructive delete for a disk that
		// is 89% full.
		if (opts.pruneCaches !== false && worstPct() >= reapAtPct) {
			for (const argv of cachePruneCommands(cacheHome, deps.list)) {
				const res = deps.prune(argv)
				const label = argv.join(" ")
				const entry = res.code === 0 ? label : `${label} (exit ${res.code})`
				pruned.push(entry)
				deps.log(`disk: pruned ${entry}`)
			}
		}

		// AND SAY WHERE THE SPACE ACTUALLY IS. `du` on `/` is a few seconds, which is
		// why it only runs when the disk is already a problem.
		if (deps.scan) {
			const biggest = deps
				.scan(systemPath)
				.sort((a, b) => b.bytes - a.bytes)
				.slice(0, 3)
			for (const entry of biggest) {
				deps.log(`disk: ${entry.path} is ${formatBytes(entry.bytes)}`)
			}
		}
	}

	const baseAfter = deps.usage(opts.base)
	const systemAfter = deps.usage(systemPath)
	const usedPctAfter = Math.max(pct(baseAfter), pct(systemAfter))
	const refuse = usedPctAfter >= refuseAtPct
	if (refuse) {
		deps.log(
			`disk: STILL ${usedPctAfter}% used (${formatBytes(Math.min(baseAfter.freeBytes, systemAfter.freeBytes))} free) after cleanup — refusing to start new work`,
		)
	}
	return { usedPctBefore, usedPctAfter, removed, freedBytes, pruned, refuse }
}

/**
 * Parse `du -xh --max-depth=1` output into sizes.
 *
 * Exported because it is the one part of the scan worth testing: `du` writes
 * human sizes (`58G`, `8.5G`, `0`), tab-separates the path, and omits the unit on
 * a bare byte count — three shapes, one of which a naive `parseInt` gets wrong.
 */
export function parseDuOutput(text: string): { path: string; bytes: number }[] {
	const parsed: { path: string; bytes: number }[] = []
	for (const line of text.split("\n")) {
		const [size, dir] = line.split("\t")
		if (!size || !dir) continue
		const match = /^(\d+(?:\.\d+)?)([BKMGTP]?)$/.exec(size)
		if (!match) continue
		const unit = "BKMGTP".indexOf(match[2] || "B")
		parsed.push({ path: dir, bytes: Number(match[1]) * 1024 ** Math.max(unit, 0) })
	}
	return parsed
}

/**
 * Bytes free and total for a path that may not exist yet.
 *
 * `statfsSync` THROWS `ENOENT` for a missing path — it does not answer for the
 * filesystem the path would be created on. That is what took the worker down on
 * 2026-12-02: `/tmp` here is a tmpfs, so the workdir base disappears on reboot,
 * the guard runs on every tick BEFORE any clone creates it, and every tick after
 * a reboot died with `ENOENT: statfs '/tmp/pr-queue-work'`. The unit went to
 * `failed` and no tick ever ran.
 *
 * So walk UP to the nearest ancestor that does exist and measure that. It is the
 * filesystem the base would be created on, which is the question the guard is
 * actually asking. Do not return zeros for a missing path: `totalBytes === 0`
 * makes `pct()` report 0%, which silently disables the guard on exactly the box
 * that is out of space.
 *
 * The walk stops at the first existing ancestor, so a base that IS a mount point
 * is still measured as itself rather than as its parent.
 */
function usageOf(path: string): { freeBytes: number; totalBytes: number } {
	let target = path
	// Bounded by path depth; a relative path with no existing component falls
	// back to "." which always exists.
	for (;;) {
		try {
			const s = statfsSync(target)
			return {
				freeBytes: Number(s.bavail) * Number(s.bsize),
				totalBytes: Number(s.blocks) * Number(s.bsize),
			}
		} catch (err) {
			// Only a MISSING path is a reason to look at the parent. Anything else
			// (EACCES, EIO) is a real problem and must not be silently answered with
			// a different directory's numbers.
			if ((err as NodeJS.ErrnoException).code !== "ENOENT") throw err
			const parent = dirname(target)
			if (parent === target) throw err
			target = parent
		}
	}
}

/** The real dependencies. Kept here so callers cannot drift from the guard. */
export function nodeDiskDeps(
	exec: (argv: string[]) => { code: number },
	log: (line: string) => void,
): DiskGuardDeps {
	return {
		usage: usageOf,
		list: (path) => {
			try {
				return readdirSync(path, { withFileTypes: true }).map((d) => {
					// `statSync`, not `statfsSync`: the guard needs the DIRECTORY's mtime,
					// and `statfs` reports the filesystem's, which never moves.
					let mtimeMs = 0
					try {
						mtimeMs = statSync(`${path}/${d.name}`).mtimeMs
					} catch {
						// A directory removed between the readdir and the stat is not an
						// error worth reporting: it is the reaper's own work.
					}
					return { name: d.name, isDirectory: d.isDirectory(), mtimeMs }
				})
			} catch {
				return []
			}
		},
		remove: (path) => rmSync(path, { recursive: true, force: true }),
		prune: exec,
		now: () => Date.now(),
		log,
		// `du -x` stays on one filesystem, and the timeout keeps a slow disk from
		// turning a housekeeping run into a hang.
		scan: (path) => {
			try {
				// `spawnSync`, not `execFileSync`, and stderr discarded. Two measured
				// reasons: the scan runs as the service user, which cannot read /home/*
				// or /etc/ssl/private, so `du` prints one "Permission denied" line per
				// directory and buries the report — and it exits NON-ZERO for those
				// denials, which `execFileSync` turns into a throw that discarded the
				// stdout it had already produced. A partial scan is still a useful scan.
				const res = spawnSync("du", ["-xh", "--max-depth=1", path], {
					timeout: 120_000,
					encoding: "utf8",
					stdio: ["ignore", "pipe", "ignore"],
				})
				const out = res.stdout ?? ""
				return parseDuOutput(out)
			} catch {
				return []
			}
		},
	}
}
