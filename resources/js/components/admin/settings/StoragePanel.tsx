import { useState } from 'react';

import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
    DialogTrigger,
} from '@/components/ui/dialog';

import { formatBytes, serviceAction, type PathView } from './preferences';

interface StoragePanelProps {
    paths: PathView[];
    serverMode?: boolean;
}

const movable = new Set(['data', 'database', 'cache', 'browser_profile', 'documents']);

export default function StoragePanel({ paths, serverMode = false }: StoragePanelProps) {
    const [pending, setPending] = useState<string | null>(null);
    const [error, setError] = useState<string | null>(null);
    const [notice, setNotice] = useState('');
    const [openDialog, setOpenDialog] = useState<string | null>(null);

    if (serverMode) {
        return (
            <Card>
                <CardHeader>
                    <CardTitle>Storage</CardTitle>
                    <CardDescription>
                        Storage locations are managed by the server account. Filesystem open, move and cache-clear
                        actions are not available in server mode.
                    </CardDescription>
                </CardHeader>
                <CardContent>
                    <p className="text-sm text-muted-foreground">
                        Data, cache, documents and logs stay under the service account&apos;s private directories.
                    </p>
                </CardContent>
            </Card>
        );
    }

    async function run(action: string) {
        setPending(action);
        setError(null);
        setNotice('');
        try {
            await serviceAction(action);
            if (action.startsWith('move-') || action === 'clear-cache') {
                setNotice('Request sent. Follow the prompts in the CV desktop app. Reload this page after restart.');
            }
            setOpenDialog(null);
        } catch (reason) {
            setError(reason instanceof Error ? reason.message : 'The action could not be sent.');
        } finally {
            setPending(null);
        }
    }

    return (
        <div className="space-y-6">
            <Card>
                <CardHeader>
                    <CardTitle>Storage</CardTitle>
                    <CardDescription>
                        Choose a parent folder in the desktop app. CV copies and verifies the files, then restarts.
                        Originals stay in place. Moving data keeps custom locations pinned. Close the dedicated Chrome
                        window before moving the browser profile or data.
                    </CardDescription>
                </CardHeader>
                <CardContent>
                    <dl className="divide-y">
                        {paths.map((entry) => (
                            <div key={entry.kind} className="flex flex-wrap items-baseline justify-between gap-2 py-2">
                                <dt className="text-sm font-medium">{entry.label}</dt>
                                <dd className="min-w-0 flex-1 basis-60 text-sm text-muted-foreground">
                                    <span className="break-all">{entry.path}</span>{' '}
                                    <span>({entry.exists ? formatBytes(entry.byte_size) : 'not created yet'})</span>
                                </dd>
                                {(movable.has(entry.kind) || entry.kind === 'logs') && (
                                    <dd className="flex gap-2">
                                        <Button
                                            type="button"
                                            variant="outline"
                                            size="sm"
                                            disabled={!entry.exists || pending !== null}
                                            aria-label={`Open folder for ${entry.label}`}
                                            onClick={() => run(`open-${entry.kind}`)}
                                        >
                                            Open folder
                                        </Button>
                                        {movable.has(entry.kind) && (
                                            <Button
                                                type="button"
                                                variant="outline"
                                                size="sm"
                                                disabled={!entry.exists || pending !== null}
                                                aria-label={`Move ${entry.label}`}
                                                onClick={() => run(`move-${entry.kind}`)}
                                            >
                                                Move…
                                            </Button>
                                        )}
                                    </dd>
                                )}
                            </div>
                        ))}
                    </dl>
                    <div className="mt-4 space-y-2">
                        <Button
                            type="button"
                            variant="outline"
                            disabled={pending !== null}
                            onClick={() => run('clear-cache')}
                        >
                            Clear cache…
                        </Button>
                        <p className="text-sm text-muted-foreground">
                            Removes verified generated PDFs, favicons and expired picker files after running work
                            drains.
                        </p>
                        <p role="status" className="text-sm">
                            {notice}
                        </p>
                    </div>
                </CardContent>
            </Card>
            {error && (
                <p role="alert" className="text-sm text-destructive">
                    {error}
                </p>
            )}

            <Card>
                <CardHeader>
                    <CardTitle>Services</CardTitle>
                    <CardDescription>
                        Restart applies saved network, browser, and worker changes. Quit stops the app gracefully;
                        relaunch it from your applications menu when you want it back.
                    </CardDescription>
                </CardHeader>
                <CardContent className="space-y-3">
                    <div className="flex flex-wrap gap-2">
                        <Dialog
                            open={openDialog === 'restart'}
                            onOpenChange={(open) => setOpenDialog(open ? 'restart' : null)}
                        >
                            <DialogTrigger asChild>
                                <Button type="button" variant="outline" disabled={pending !== null}>
                                    Restart services
                                </Button>
                            </DialogTrigger>
                            <DialogContent>
                                <DialogHeader>
                                    <DialogTitle>Restart services?</DialogTitle>
                                    <DialogDescription>
                                        Running work drains gracefully first, then the new settings take effect.
                                    </DialogDescription>
                                </DialogHeader>
                                <DialogFooter>
                                    <Button
                                        type="button"
                                        variant="outline"
                                        onClick={() => setOpenDialog(null)}
                                        disabled={pending !== null}
                                    >
                                        Cancel
                                    </Button>
                                    <Button type="button" onClick={() => run('restart')} disabled={pending !== null}>
                                        {pending === 'restart' ? 'Sending…' : 'Restart'}
                                    </Button>
                                </DialogFooter>
                            </DialogContent>
                        </Dialog>

                        <Dialog
                            open={openDialog === 'quit'}
                            onOpenChange={(open) => setOpenDialog(open ? 'quit' : null)}
                        >
                            <DialogTrigger asChild>
                                <Button type="button" variant="destructive" disabled={pending !== null}>
                                    Quit app
                                </Button>
                            </DialogTrigger>
                            <DialogContent>
                                <DialogHeader>
                                    <DialogTitle>Quit the app?</DialogTitle>
                                    <DialogDescription>
                                        Services stop after running work drains. This browser session ends with the app.
                                    </DialogDescription>
                                </DialogHeader>
                                <DialogFooter>
                                    <Button
                                        type="button"
                                        variant="outline"
                                        onClick={() => setOpenDialog(null)}
                                        disabled={pending !== null}
                                    >
                                        Cancel
                                    </Button>
                                    <Button
                                        type="button"
                                        variant="destructive"
                                        onClick={() => run('quit')}
                                        disabled={pending !== null}
                                    >
                                        {pending === 'quit' ? 'Sending…' : 'Quit'}
                                    </Button>
                                </DialogFooter>
                            </DialogContent>
                        </Dialog>
                    </div>
                </CardContent>
            </Card>
        </div>
    );
}
