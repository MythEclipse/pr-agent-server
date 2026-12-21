import { cn } from '@/libs/clsx';

type BrandMarkSize = 'sm' | 'md' | 'lg' | 'xl';

const SIZE_CLASS: Record<BrandMarkSize, string> = {
    sm: 'size-8',
    md: 'size-9',
    lg: 'size-12',
    xl: 'size-16',
};

interface BrandMarkProps {
    size?: BrandMarkSize;
    className?: string;
    alt?: string;
}

export function BrandMark({ size = 'sm', className, alt = 'PR-Agent' }: BrandMarkProps) {
    return (
        <img
            src="/images/logo-pixel.png"
            alt={alt}
            width={128}
            height={128}
            draggable={false}
            className={cn(
                'pixelated shrink-0 select-none drop-shadow-[0_2px_0_rgba(15,23,42,0.18)]',
                SIZE_CLASS[size],
                className,
            )}
        />
    );
}
