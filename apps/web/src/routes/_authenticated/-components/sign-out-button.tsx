import { useQueryClient } from "@tanstack/react-query"
import { useState } from "react"
import { Button } from "#/components/ui/button.tsx"
import { authClient } from "#/libs/auth/client.ts"

export function SignOutButton({ className }: { className?: string }) {
	const queryClient = useQueryClient()
	const [pending, setPending] = useState(false)
	return (
		<Button
			variant="outline"
			size="sm"
			className={className}
			disabled={pending}
			onClick={async () => {
				setPending(true)
				try {
					await authClient.signOut()
					queryClient.clear()
					window.location.href = "/login"
				} finally {
					setPending(false)
				}
			}}
		>
			{pending ? "Signing out…" : "Sign out"}
		</Button>
	)
}
