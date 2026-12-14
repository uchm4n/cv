import { useForm } from '@inertiajs/react';
import { Loader2 } from 'lucide-react';

import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Textarea } from '@/components/ui/textarea';
import type { CvOption } from '@/types';

interface ScanForm {
    urls: string;
    cv_id: number | null;
    force: boolean;
    max_jobs: number;
}

interface ScanDialogProps {
    open: boolean;
    onOpenChange: (open: boolean) => void;
    cvOptions: CvOption[];
    activeBaseCvId: number | null;
    hasActiveRun: boolean;
}

function FieldError({ message }: { message?: string }) {
    return message ? <p className="text-xs text-destructive">{message}</p> : null;
}

export default function ScanDialog({ open, onOpenChange, cvOptions, activeBaseCvId, hasActiveRun }: ScanDialogProps) {
    const form = useForm<ScanForm>({
        urls: '',
        cv_id: activeBaseCvId,
        force: false,
        max_jobs: 20,
    });

    const selected = form.data.cv_id !== null && cvOptions.some((option) => option.id === form.data.cv_id);

    function submit() {
        form.post('/admin/scans', {
            preserveScroll: true,
            onSuccess: () => {
                form.reset('urls');
                onOpenChange(false);
            },
        });
    }

    return (
        <Dialog open={open} onOpenChange={onOpenChange}>
            <DialogContent className="sm:max-w-lg">
                <DialogHeader>
                    <DialogTitle>New scan</DialogTitle>
                    <DialogDescription>
                        Paste one job or careers URL per line. The scan runs against a base CV profile in the
                        background.
                    </DialogDescription>
                </DialogHeader>

                <div className="space-y-4">
                    <label className="block space-y-1.5">
                        <span className="text-sm font-medium">URLs</span>
                        <Textarea
                            value={form.data.urls}
                            onChange={(event) => form.setData('urls', event.target.value)}
                            rows={5}
                            placeholder={'https://example.com/jobs/1\nhttps://example.com/careers'}
                        />
                        <FieldError message={form.errors.urls} />
                    </label>

                    <div className="grid gap-4 sm:grid-cols-2">
                        <label className="block space-y-1.5">
                            <span className="text-sm font-medium">Base CV profile</span>
                            <Select
                                value={selected ? String(form.data.cv_id) : ''}
                                disabled={!cvOptions.length}
                                onValueChange={(value) => {
                                    const id = Number(value);
                                    if (Number.isInteger(id) && id > 0) {
                                        form.setData('cv_id', id);
                                    }
                                }}
                            >
                                <SelectTrigger>
                                    <SelectValue placeholder={cvOptions.length ? 'Choose a CV' : 'No base profiles'} />
                                </SelectTrigger>
                                <SelectContent>
                                    {cvOptions.map((option) => (
                                        <SelectItem key={option.id} value={String(option.id)}>
                                            {option.label}
                                        </SelectItem>
                                    ))}
                                </SelectContent>
                            </Select>
                            <FieldError message={form.errors.cv_id} />
                        </label>

                        <label className="block space-y-1.5">
                            <span className="text-sm font-medium">Max jobs per listing</span>
                            <Input
                                type="number"
                                min={1}
                                max={100}
                                value={form.data.max_jobs}
                                onChange={(event) => form.setData('max_jobs', Number(event.target.value))}
                            />
                            <FieldError message={form.errors.max_jobs} />
                        </label>
                    </div>

                    <label className="flex items-center gap-2 text-sm">
                        <Checkbox
                            checked={form.data.force}
                            onCheckedChange={(checked) => form.setData('force', checked === true)}
                        />
                        Refetch and re-score URLs that already exist
                    </label>
                    <FieldError message={form.errors.force} />

                    {hasActiveRun && (
                        <p className="rounded-md bg-muted px-3 py-2 text-sm text-muted-foreground">
                            A scan is already running. Wait for it to finish before starting another.
                        </p>
                    )}
                </div>

                <DialogFooter>
                    <Button variant="outline" onClick={() => onOpenChange(false)} disabled={form.processing}>
                        Cancel
                    </Button>
                    <Button onClick={submit} disabled={!selected || form.processing || hasActiveRun}>
                        {form.processing && <Loader2 className="animate-spin" />}
                        Start scan
                    </Button>
                </DialogFooter>
            </DialogContent>
        </Dialog>
    );
}
