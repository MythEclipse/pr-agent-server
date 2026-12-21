import '../css/app.css';
import { createInertiaApp, router } from '@inertiajs/react';

void createInertiaApp({
    title: (title) => (title ? `${title} · PR-Agent` : 'PR-Agent — Review Console'),
    serverHead: true,
    progress: {
        color: '#38bdf8',
    },
});

if (import.meta.env.DEV && typeof document !== 'undefined') {
    document.addEventListener('laravel:restarted', (event) => {
        event.preventDefault();
        router.reload();
    });
}
