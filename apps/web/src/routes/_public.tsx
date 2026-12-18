// Public layout: the login page renders inside this. The `.tsx` file is the
// layout component and `_public/` holds its children — both must exist for the
// guard to work (skill §3.1).

import { createFileRoute, Outlet } from "@tanstack/react-router"

export const Route = createFileRoute("/_public")({
	component: PublicLayout,
})

function PublicLayout() {
	return (
		<div className="relative flex min-h-screen items-center justify-center overflow-hidden p-6">
			{/* Soft grid + glow behind the sign-in card; pure decoration. */}
			<div
				aria-hidden="true"
				className="pointer-events-none absolute inset-0 bg-[linear-gradient(to_right,#e2e8f0_1px,transparent_1px),linear-gradient(to_bottom,#e2e8f0_1px,transparent_1px)] bg-[size:56px_56px] opacity-40 [mask-image:radial-gradient(ellipse_at_center,black,transparent_70%)]"
			/>
			<div
				aria-hidden="true"
				className="pointer-events-none absolute top-[-12rem] left-1/2 h-96 w-[40rem] -translate-x-1/2 rounded-full bg-sky-200/40 blur-3xl"
			/>
			<div className="relative w-full max-w-sm">
				<Outlet />
			</div>
		</div>
	)
}
