// The root route. Carries the query client on the router context so every
// child can reach it, and renders the document shell (skill §3.1).

import type { QueryClient } from "@tanstack/react-query"
import { createRootRouteWithContext, Link, Outlet } from "@tanstack/react-router"

export interface IRouterContext {
	queryClient: QueryClient
}

export const Route = createRootRouteWithContext<IRouterContext>()({
	component: RootComponent,
	notFoundComponent: () => (
		<div className="flex min-h-screen flex-col items-center justify-center gap-3 text-slate-600">
			<p className="text-sm font-medium tracking-wide text-slate-400 uppercase">404</p>
			<h1 className="text-xl font-semibold text-slate-900">Page not found</h1>
			<p className="text-sm">The page you were looking for does not exist.</p>
			<Link to="/reviews" className="mt-2 text-sm font-medium text-sky-700 hover:underline">
				Back to reviews
			</Link>
		</div>
	),
})

function RootComponent() {
	return (
		<div className="min-h-screen text-slate-900 antialiased">
			<Outlet />
		</div>
	)
}
