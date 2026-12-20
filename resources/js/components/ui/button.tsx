import type { ButtonHTMLAttributes } from 'react';
import { cn } from '@/libs/clsx';

type TVariant = 'default' | 'outline' | 'ghost' | 'destructive' | 'subtle';

const VARIANTS: Record<TVariant, string> = {
    default: 'bg-slate-900 text-white shadow-sm hover:bg-slate-800 focus-visible:ring-slate-900/20',
    outline:
        'border border-slate-300 bg-white text-slate-700 shadow-sm hover:bg-slate-50 hover:text-slate-900 focus-visible:ring-slate-400/30',
    ghost: 'text-slate-600 hover:bg-slate-100 hover:text-slate-900 focus-visible:ring-slate-400/30',
    destructive: 'bg-red-600 text-white shadow-sm hover:bg-red-500 focus-visible:ring-red-600/20',
    subtle: 'bg-slate-100 text-slate-700 hover:bg-slate-200 focus-visible:ring-slate-400/30',
};

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
    variant?: TVariant;
    size?: 'sm' | 'md' | 'lg' | 'icon';
}

export function Button({ variant = 'default', size = 'md', className, ...props }: ButtonProps) {
    return (
        <button
            className={cn(
                'inline-flex shrink-0 items-center justify-center gap-2 rounded-lg font-medium whitespace-nowrap transition-colors outline-none focus-visible:ring-4 disabled:pointer-events-none disabled:opacity-50',
                size === 'sm' && 'h-8 px-3 text-sm',
                size === 'md' && 'h-10 px-4 text-sm',
                size === 'lg' && 'h-12 px-6 text-base',
                size === 'icon' && 'size-9',
                VARIANTS[variant],
                className,
            )}
            {...props}
        />
    );
}
