import { useEffect, useState } from 'react';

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
import { Slider } from '@/components/ui/slider';
import { SCAN_INTERVALS, describeScanInterval, formatScanInterval, scanIntervalIndex } from '@/lib/scan-intervals';
import { xsrfToken } from '@/lib/utils';
import type { ScanSourceCard, SourceGroupSettings } from '@/types';

interface GroupSettingsDialogProps {
    source: ScanSourceCard;
    open: boolean;
    onOpenChange: (open: boolean) => void;
    onSaved: (settings: SourceGroupSettings) => void;
}

export default function GroupSettingsDialog({ source, open, onOpenChange, onSaved }: GroupSettingsDialogProps) {
    const [startFolded, setStartFolded] = useState(source.settings.start_folded);
    const [pinned, setPinned] = useState(source.settings.pinned_at !== null);
    const [intervalIndex, setIntervalIndex] = useState(() => scanIntervalIndex(source.settings.scan_interval_seconds));
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState<string | null>(null);
    const intervalSeconds = SCAN_INTERVALS[intervalIndex] ?? SCAN_INTERVALS[0];

    useEffect(() => {
        if (open) {
            setStartFolded(source.settings.start_folded);
            setPinned(source.settings.pinned_at !== null);
            setIntervalIndex(scanIntervalIndex(source.settings.scan_interval_seconds));
            setError(null);
        }
    }, [open, source.settings.start_folded, source.settings.pinned_at, source.settings.scan_interval_seconds]);

    async function request(method: string, body?: unknown): Promise<SourceGroupSettings> {
        const response = await fetch(`/admin/scheduled-scans/${source.id}/settings`, {
            method,
            headers: { Accept: 'application/json', 'Content-Type': 'application/json', 'X-XSRF-TOKEN': xsrfToken() },
            body: body === undefined ? undefined : JSON.stringify(body),
        });

        if (!response.ok) {
            const text = await response.text().catch(() => '');
            throw new Error(text.slice(0, 240) || `Request failed (${response.status})`);
        }

        return (await response.json()) as SourceGroupSettings;
    }

    async function submit(action: () => Promise<SourceGroupSettings>) {
        setBusy(true);
        setError(null);

        try {
            const settings = await action();
            onSaved(settings);
            onOpenChange(false);
        } catch (reason) {
            setError(reason instanceof Error ? reason.message : 'Could not save settings.');
        } finally {
            setBusy(false);
        }
    }

    return (
        <Dialog open={open} onOpenChange={onOpenChange}>
            <DialogContent className="sm:max-w-sm">
                <DialogHeader>
                    <DialogTitle>Group settings</DialogTitle>
                    <DialogDescription>Applies to this source group.</DialogDescription>
                </DialogHeader>

                <div className="space-y-1">
                    <div className="flex items-center gap-2">
                        <Checkbox
                            id="group-start-folded"
                            checked={startFolded}
                            onCheckedChange={(checked) => setStartFolded(checked === true)}
                        />
                        <label htmlFor="group-start-folded" className="text-sm font-medium">
                            Start folded
                        </label>
                    </div>
                    <p className="pl-6 text-xs text-muted-foreground">Collapse this group when the page loads.</p>
                </div>

                <div className="space-y-1">
                    <div className="flex items-center gap-2">
                        <Checkbox
                            id="group-pinned"
                            checked={pinned}
                            onCheckedChange={(checked) => setPinned(checked === true)}
                        />
                        <label htmlFor="group-pinned" className="text-sm font-medium">
                            Pin to top
                        </label>
                    </div>
                    <p className="pl-6 text-xs text-muted-foreground">Keep this group at the top of Scheduled scans.</p>
                </div>

                <div className="space-y-2">
                    <div className="flex items-center justify-between gap-2">
                        <span id="group-scan-interval-label" className="text-sm font-medium">
                            Scan interval
                        </span>
                        <span className="text-xs font-medium text-muted-foreground">
                            {describeScanInterval(intervalSeconds)}
                        </span>
                    </div>
                    <Slider
                        aria-labelledby="group-scan-interval-label"
                        thumbLabel="Scan interval"
                        min={0}
                        max={SCAN_INTERVALS.length - 1}
                        step={1}
                        value={[intervalIndex]}
                        onValueChange={(values) => setIntervalIndex(values[0] ?? intervalIndex)}
                    />
                    <div className="flex justify-between text-[10px] text-muted-foreground" aria-hidden="true">
                        <span>{formatScanInterval(SCAN_INTERVALS[0])}</span>
                        <span>{formatScanInterval(SCAN_INTERVALS[SCAN_INTERVALS.length - 1])}</span>
                    </div>
                    <p className="text-xs text-muted-foreground">
                        How often scheduled scans check this source. Manual refresh is unaffected.
                    </p>
                </div>

                {error && (
                    <p role="alert" className="text-sm text-destructive">
                        {error}
                    </p>
                )}

                <DialogFooter className="sm:justify-between">
                    <Button
                        type="button"
                        variant="destructive"
                        size="sm"
                        disabled={busy}
                        onClick={() => void submit(() => request('DELETE'))}
                    >
                        Reset
                    </Button>
                    <Button
                        type="button"
                        variant="default"
                        size="sm"
                        disabled={busy}
                        className="bg-emerald-600 text-white hover:bg-emerald-700"
                        onClick={() =>
                            void submit(() =>
                                request('PATCH', {
                                    settings: {
                                        start_folded: startFolded,
                                        tags: source.settings.tags,
                                        pinned_at: pinned
                                            ? (source.settings.pinned_at ?? new Date().toISOString())
                                            : null,
                                        scan_interval_seconds: intervalSeconds,
                                    },
                                }),
                            )
                        }
                    >
                        Save
                    </Button>
                </DialogFooter>
            </DialogContent>
        </Dialog>
    );
}
