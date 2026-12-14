// Router + query client wiring.
//
// `getQueryClient` returns a fresh client per request on the server and a
// singleton in the browser, so a client is never shared across concurrent
// requests during SSR (skill §3.4).

import { QueryClient } from "@tanstack/react-query"
import { createRouter as createTanstackRouter } from "@tanstack/react-router"
import { authClient } from "#/libs/auth/client.ts"
import { routeTree } from "./routeTree.gen.ts"

let browserQueryClient: QueryClient | undefined

function isNonRetryableClientError(error: unknown): boolean {
	if (!error || typeof error !== "object") return false
	const status = (error as { status?: unknown; code?: unknown }).status
	if (status === 401 || status === 403 || status === 404) return true
	const code = (error as { code?: unknown }).code
	return code === "UNAUTHORIZED" || code === "FORBIDDEN" || code === "NOT_FOUND"
}

export function getQueryClient(): QueryClient {
	if (typeof window === "undefined") return new QueryClient()
	browserQueryClient ??= new QueryClient({
		defaultOptions: {
			queries: {
				retry: (failureCount, error) => failureCount < 2 && !isNonRetryableClientError(error),
			},
		},
	})
	return browserQueryClient
}

export async function getCachedSession(queryClient: QueryClient) {
	return queryClient.fetchQuery({
		queryKey: ["auth", "session"],
		staleTime: 10_000,
		queryFn: async () => authClient.getSession(),
	})
}

export function createRouter() {
	return createTanstackRouter({
		routeTree,
		context: { queryClient: getQueryClient() },
		defaultPreload: "intent",
	})
}

declare module "@tanstack/react-router" {
	interface Register {
		router: ReturnType<typeof createRouter>
	}
}
