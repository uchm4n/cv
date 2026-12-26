import { router } from '@inertiajs/react';
import { Check, ChevronDown, Palette } from 'lucide-react';
import { useState, type CSSProperties } from 'react';

import { Button } from '@/components/ui/button';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { cn } from '@/lib/utils';
import type { CvThemeOption } from '@/types';

interface CvThemePickerProps {
    theme: string;
    themes: CvThemeOption[];
}

function ThemeMiniPreview({ tokens }: { tokens: Record<string, string> }) {
    const style = {
        '--preview-paper': tokens.paper ?? '#ffffff',
        '--preview-accent': tokens.accent ?? '#b85045',
        '--preview-ink': tokens.ink ?? '#1f1f22',
        '--preview-muted': tokens.muted ?? '#6b6b70',
        '--preview-soft': tokens['accent-soft'] ?? '#f7f7f7',
        '--preview-line': tokens['accent-line'] ?? '#e5e5e5',
    } as CSSProperties;

    return (
        <span
            aria-hidden="true"
            style={style}
            className="flex h-14 w-11 shrink-0 flex-col overflow-hidden rounded-sm border border-[var(--preview-line)] bg-[var(--preview-paper)] shadow-sm"
        >
            <span className="block h-3 w-full border-t-2 border-[var(--preview-accent)] bg-[var(--preview-soft)]" />
            <span className="block space-y-1 p-1.5">
                <span className="block h-1 w-6 rounded-full bg-[var(--preview-ink)]" />
                <span className="block h-1 w-4 rounded-full bg-[var(--preview-accent)]" />
                <span className="block h-1 w-7 rounded-full bg-[var(--preview-muted)] opacity-50" />
                <span className="block h-1 w-5 rounded-full bg-[var(--preview-muted)] opacity-50" />
            </span>
        </span>
    );
}

export default function CvThemePicker({ theme, themes }: CvThemePickerProps) {
    const [open, setOpen] = useState(false);
    const [pending, setPending] = useState<string | null>(null);
    const activeName = themes.find((option) => option.key === theme)?.name ?? theme;

    function select(key: string) {
        if (key === theme || pending !== null) {
            return;
        }

        setPending(key);
        router.patch(
            '/admin/cv-theme',
            { key },
            {
                preserveScroll: true,
                preserveState: true,
                onSuccess: () => setOpen(false),
                onFinish: () => setPending(null),
            },
        );
    }

    return (
        <Popover open={open} onOpenChange={setOpen}>
            <PopoverTrigger asChild>
                <Button type="button" variant="outline" size="sm" aria-label={`CV theme: ${activeName}`}>
                    <Palette />
                    <span>{activeName}</span>
                    <ChevronDown className="text-muted-foreground" />
                </Button>
            </PopoverTrigger>
            <PopoverContent align="start" className="w-80 p-2">
                <div className="px-2 pt-1 pb-2">
                    <p className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">CV theme</p>
                    <p className="mt-0.5 text-xs text-muted-foreground">Applies to the active CV, preview and PDFs.</p>
                </div>
                <div className="space-y-1">
                    {themes.map((option) => {
                        const active = option.key === theme;
                        const thisPending = pending === option.key;

                        return (
                            <button
                                key={option.key}
                                type="button"
                                aria-pressed={active}
                                disabled={pending !== null && !thisPending}
                                onClick={() => select(option.key)}
                                className={cn(
                                    'flex w-full items-start gap-3 rounded-md border p-2 text-left transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-60',
                                    active ? 'border-ring bg-accent/50' : 'border-transparent hover:bg-muted',
                                )}
                            >
                                <ThemeMiniPreview tokens={option.tokens} />
                                <span className="min-w-0 flex-1">
                                    <span className="flex items-center justify-between gap-2">
                                        <span className="text-sm font-medium">{option.name}</span>
                                        {active && <Check className="size-4 shrink-0 text-primary" />}
                                    </span>
                                    <span className="mt-0.5 block text-xs leading-snug text-muted-foreground">
                                        {option.description}
                                    </span>
                                </span>
                            </button>
                        );
                    })}
                </div>
            </PopoverContent>
        </Popover>
    );
}
