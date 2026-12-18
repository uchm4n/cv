import { useForm } from '@inertiajs/react';
import { Loader2 } from 'lucide-react';
import { useEffect } from 'react';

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
import type { ScanSourceCard } from '@/types';

interface AddSourceDialogProps {
    open: boolean;
    onOpenChange: (open: boolean) => void;
    source?: ScanSourceCard;
    onSaved?: () => void;
}

export default function AddSourceDialog({ open, onOpenChange, source, onSaved }: AddSourceDialogProps) {
    const form = useForm<{ url: string }>({ url: source?.url ?? '' });
    const editing = source !== undefined;

    useEffect(() => {
        if (open) {
            form.setData('url', source?.url ?? '');
        }
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [open, source?.id]);

    function submit() {
        const options = {
            preserveScroll: true,
            onSuccess: () => {
                if (!editing) {
                    form.reset('url');
                }
                onSaved?.();
                onOpenChange(false);
            },
        };

        if (editing) {
            form.patch(`/admin/scheduled-scans/${source.id}`, options);
        } else {
            form.post('/admin/scheduled-scans', options);
        }
    }

    return (
        <Dialog open={open} onOpenChange={onOpenChange}>
            <DialogContent className="sm:max-w-lg">
                <DialogHeader>
                    <DialogTitle>{editing ? 'Edit scheduled scan' : 'Add scheduled scan'}</DialogTitle>
                    <DialogDescription>
                        {editing
                            ? 'Tweaking the query on the same page keeps your picked fields and staged postings. Pointing at a different page re-learns from scratch and clears staged postings; evaluated history is kept.'
                            : 'Paste a feed, JSON endpoint, or job-listing page URL. New postings are gathered every five minutes by default and wait here for you to evaluate.'}
                    </DialogDescription>
                </DialogHeader>

                <label className="block space-y-1.5">
                    <span className="text-sm font-medium">URL</span>
                    <Input
                        value={form.data.url}
                        onChange={(event) => form.setData('url', event.target.value)}
                        onKeyDown={(event) => {
                            if (event.key === 'Enter') {
                                event.preventDefault();
                                submit();
                            }
                        }}
                        placeholder="https://example.com/jobs/rss"
                        autoFocus
                    />
                    {form.errors.url && <p className="text-xs text-destructive">{form.errors.url}</p>}
                </label>

                <DialogFooter>
                    <Button variant="outline" onClick={() => onOpenChange(false)} disabled={form.processing}>
                        Cancel
                    </Button>
                    <Button onClick={submit} disabled={form.processing || form.data.url.trim() === ''}>
                        {form.processing && <Loader2 className="animate-spin" />}
                        {editing ? 'Save' : 'Add source'}
                    </Button>
                </DialogFooter>
            </DialogContent>
        </Dialog>
    );
}
