import { X } from 'lucide-react';
import { useEffect, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { xsrfToken } from '@/lib/utils';
import type { ScanSourceCard, SourceGroupSettings } from '@/types';

interface GroupTagsDialogProps {
    source: ScanSourceCard;
    open: boolean;
    onOpenChange: (open: boolean) => void;
    onSaved: (settings: SourceGroupSettings) => void;
}

export default function GroupTagsDialog({ source, open, onOpenChange, onSaved }: GroupTagsDialogProps) {
    const [draft, setDraft] = useState<string[]>(source.settings.tags);
    const [input, setInput] = useState('');
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState<string | null>(null);

    useEffect(() => {
        if (open) {
            setDraft(source.settings.tags);
            setInput('');
            setError(null);
        }
    }, [open, source.settings.tags]);

    function addTag() {
        const tag = input.trim();

        if (!tag || draft.some((existing) => existing.toLowerCase() === tag.toLowerCase())) {
            return;
        }

        setDraft((prev) => [...prev, tag]);
        setInput('');
    }

    function removeTag(tag: string) {
        setDraft((prev) => prev.filter((existing) => existing !== tag));
    }

    async function save() {
        setBusy(true);
        setError(null);

        try {
            const response = await fetch(`/admin/scheduled-scans/${source.id}/settings`, {
                method: 'PATCH',
                headers: {
                    Accept: 'application/json',
                    'Content-Type': 'application/json',
                    'X-XSRF-TOKEN': xsrfToken(),
                },
                body: JSON.stringify({
                    settings: {
                        start_folded: source.settings.start_folded,
                        tags: draft,
                        pinned_at: source.settings.pinned_at,
                        scan_interval_seconds: source.settings.scan_interval_seconds,
                    },
                }),
            });

            if (!response.ok) {
                const text = await response.text().catch(() => '');
                throw new Error(text.slice(0, 240) || `Request failed (${response.status})`);
            }

            onSaved((await response.json()) as SourceGroupSettings);
            onOpenChange(false);
        } catch (reason) {
            setError(reason instanceof Error ? reason.message : 'Could not save tags.');
        } finally {
            setBusy(false);
        }
    }

    return (
        <Dialog open={open} onOpenChange={onOpenChange}>
            <DialogContent className="sm:max-w-sm">
                <DialogHeader>
                    <DialogTitle>Group tags</DialogTitle>
                    <DialogDescription>Rows matching a tag in their title or description get a dot.</DialogDescription>
                </DialogHeader>

                <form
                    className="flex gap-2"
                    onSubmit={(event) => {
                        event.preventDefault();
                        addTag();
                    }}
                >
                    <Input
                        value={input}
                        onChange={(event) => setInput(event.target.value)}
                        placeholder="Add a tag…"
                        aria-label="New tag"
                    />
                    <Button type="submit" variant="outline" disabled={busy || !input.trim()}>
                        Add
                    </Button>
                </form>

                {draft.length === 0 ? (
                    <p className="text-sm text-muted-foreground">No tags yet.</p>
                ) : (
                    <div className="flex flex-wrap gap-1.5">
                        {draft.map((tag) => (
                            <Badge key={tag} variant="secondary" className="gap-1 pr-1">
                                <span className="size-1.5 shrink-0 rounded-full bg-sky-500" />
                                {tag}
                                <button
                                    type="button"
                                    onClick={() => removeTag(tag)}
                                    aria-label={`Remove ${tag}`}
                                    className="rounded-full p-0.5 hover:bg-muted"
                                >
                                    <X className="size-3" />
                                </button>
                            </Badge>
                        ))}
                    </div>
                )}

                {error && (
                    <p role="alert" className="text-sm text-destructive">
                        {error}
                    </p>
                )}

                <DialogFooter className="sm:justify-between">
                    <Button type="button" variant="ghost" disabled={busy} onClick={() => onOpenChange(false)}>
                        Cancel
                    </Button>
                    <Button type="button" disabled={busy} onClick={() => void save()}>
                        Save
                    </Button>
                </DialogFooter>
            </DialogContent>
        </Dialog>
    );
}
