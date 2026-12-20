import { useForm } from '@inertiajs/react';
import { Button } from '@/components/ui/button';

export function SignOutButton({ className }: { className?: string }) {
    const form = useForm({});
    return (
        <Button
            variant="outline"
            size="sm"
            className={className}
            disabled={form.processing}
            onClick={() => form.post('/logout')}
        >
            {form.processing ? 'Signing out…' : 'Sign out'}
        </Button>
    );
}
