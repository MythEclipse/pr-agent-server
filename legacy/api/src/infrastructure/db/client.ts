// Drizzle client factory. One place that knows a pg Pool exists; nothing else
// in the app imports `pg` directly.

import { drizzle, type NodePgDatabase } from "drizzle-orm/node-postgres"
import { Pool } from "pg"
import * as schema from "./schema.ts"

export type TDb = NodePgDatabase<typeof schema>

export interface IDbHandle {
	db: TDb
	pool: Pool
	close(): Promise<void>
}

export function createDb(databaseUrl: string): IDbHandle {
	const pool = new Pool({ connectionString: databaseUrl })
	// An IDLE pooled client that loses its connection emits 'error' on the POOL,
	// and an EventEmitter with no 'error' listener THROWS — killing the process.
	// So a Postgres restart (deploy, failover, `systemctl restart pg-internal`)
	// took the whole webhook server down with exit 1, and systemd reported it as
	// a crash rather than what it was: a dependency blip the pool recovers from
	// on its own the next time it hands out a client.
	//
	// `57P01` is "terminating connection due to administrator command" — the
	// normal shape of a server-side restart, and exactly what was logged. Every
	// other code is logged as an error so a genuinely unreachable database is
	// still visible, rather than silenced along with the recoverable case.
	pool.on("error", (err) => {
		const code = (err as { code?: string }).code
		if (code === "57P01") {
			console.warn("[db] pooled connection terminated by the server; the pool will reconnect")
			return
		}
		// Not fatal to the pool, but not something to hide either: a persistent
		// error here means the database is unreachable and every request fails.
		console.error(`[db] idle client error${code ? ` (${code})` : ""}:`, err.message)
	})
	return {
		db: drizzle(pool, { schema }),
		pool,
		close: async () => {
			await pool.end()
		},
	}
}
