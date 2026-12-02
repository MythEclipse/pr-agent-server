// A pooled connection that dies while idle must not kill the server.
//
// node-postgres emits 'error' on the POOL when an idle client loses its
// connection, and an EventEmitter with no 'error' listener THROWS. That is how
// a Postgres restart (deploy, failover, `systemctl restart pg-internal`) took
// pr-agent-server down with `code=exited, status=1/FAILURE` instead of riding
// out a dependency blip the pool recovers from by itself.
//
// The unit is never started here: createDb only builds a pool, and the
// assertions below drive the listener directly. That keeps the test offline and
// deterministic, which matters because the failure it guards against is exactly
// the one that makes the suite's database disappear.

import { describe, expect, it } from "vitest"
import { createDb } from "../src/infrastructure/db/client.ts"

/** A never-connected URL: `new Pool` is lazy, so nothing is dialled. */
const UNREACHABLE_URL = "postgres://user:pass@127.0.0.1:1/none"

/** Postgres sends this code when an admin shuts the server down. */
function adminShutdownError(): Error & { code: string } {
	return Object.assign(new Error("terminating connection due to administrator command"), {
		code: "57P01",
		severity: "FATAL",
	})
}

describe("createDb pool error handling", () => {
	it("has an error listener, so an idle client error cannot crash the process", async () => {
		const handle = createDb(UNREACHABLE_URL)
		try {
			// Without the fix this is 0 and emitting below throws out of the test.
			expect(handle.pool.listenerCount("error")).toBeGreaterThan(0)
		} finally {
			await handle.close()
		}
	})

	it("survives a server-side restart (57P01) without throwing", async () => {
		const handle = createDb(UNREACHABLE_URL)
		try {
			expect(() => handle.pool.emit("error", adminShutdownError())).not.toThrow()
		} finally {
			await handle.close()
		}
	})

	it("survives a generic connection loss without throwing", async () => {
		const handle = createDb(UNREACHABLE_URL)
		try {
			const err = Object.assign(new Error("Connection terminated unexpectedly"), {
				code: "ECONNRESET",
			})
			expect(() => handle.pool.emit("error", err)).not.toThrow()
		} finally {
			await handle.close()
		}
	})
})
