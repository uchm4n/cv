import { useEffect, useRef, useState } from 'react';

import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
    DialogTrigger,
} from '@/components/ui/dialog';

import { confirmRestore, formatBytes, restorePreview, serviceAction, type RestorePreviewView } from './preferences';

function formatArchiveDate(value: string): string {
    const date = new Date(value);
    return Number.isNaN(date.getTime()) ? value : date.toLocaleString();
}

export default function BackupPanel({
    passwordEnabled = false,
    serverMode = false,
}: {
    passwordEnabled?: boolean;
    serverMode?: boolean;
}) {
    const [pending, setPending] = useState(false);
    const [error, setError] = useState<string | null>(null);
    const [notice, setNotice] = useState('');
    const [open, setOpen] = useState(false);

    const [preview, setPreview] = useState<RestorePreviewView | null>(null);
    const [previewing, setPreviewing] = useState(false);
    const [confirming, setConfirming] = useState(false);
    const [confirmOpen, setConfirmOpen] = useState(false);
    const [currentPassword, setCurrentPassword] = useState('');
    const [restoreError, setRestoreError] = useState<string | null>(null);
    const [restoreNotice, setRestoreNotice] = useState('');
    const stopWaiting = useRef(false);

    // A preview left over from an earlier visit to this page is still
    // bound server-side; show it instead of making the user re-pick.
    useEffect(() => {
        if (serverMode) {
            return;
        }
        let cancelled = false;
        restorePreview()
            .then((found) => {
                if (!cancelled && found) {
                    setPreview(found);
                }
            })
            .catch((reason: unknown) => {
                if (!cancelled) {
                    setRestoreError(
                        reason instanceof Error ? reason.message : 'The restore preview could not be loaded.',
                    );
                }
            });
        return () => {
            cancelled = true;
        };
    }, [serverMode]);

    async function run() {
        setPending(true);
        setError(null);
        setNotice('');
        try {
            await serviceAction('export-workspace');
            setNotice(
                'Choose where to save the archive in the CV desktop app. Nothing is written until you confirm the destination; cancelling leaves nothing behind.',
            );
            setOpen(false);
        } catch (reason) {
            setError(reason instanceof Error ? reason.message : 'The export could not be started.');
        } finally {
            setPending(false);
        }
    }

    async function startRestore() {
        setPreviewing(true);
        setRestoreError(null);
        setRestoreNotice('');
        setPreview(null);
        stopWaiting.current = false;
        try {
            await serviceAction('inspect-workspace');
            // The desktop app owns the native file dialog; poll the
            // authenticated preview until it appears (or the user
            // stops waiting / cancels the dialog there).
            for (let attempt = 0; attempt < 120 && !stopWaiting.current; attempt += 1) {
                const found = await restorePreview();
                if (found) {
                    setPreview(found);
                    return;
                }
                await new Promise((resolve) => setTimeout(resolve, 1500));
            }
            if (!stopWaiting.current) {
                setRestoreError(
                    'No archive preview appeared. If the desktop dialog is still open, choose an archive there; otherwise try again.',
                );
            }
        } catch (reason) {
            setRestoreError(reason instanceof Error ? reason.message : 'The restore preview could not be started.');
        } finally {
            setPreviewing(false);
        }
    }

    async function replaceWorkspace() {
        if (!preview) {
            return;
        }
        setConfirming(true);
        setRestoreError(null);
        try {
            await confirmRestore(preview, passwordEnabled ? currentPassword : undefined);
            setCurrentPassword('');
            setRestoreNotice(
                'Replacement confirmed for this exact archive. CV will now stop, restore the archive into a staged workspace, and restart — this page will disconnect and you will sign in again with the same password. Scheduled sources stay off and you will set up your AI key again.',
            );
            setConfirmOpen(false);
        } catch (reason) {
            setRestoreError(reason instanceof Error ? reason.message : 'The replacement could not be confirmed.');
        } finally {
            setConfirming(false);
        }
    }

    if (serverMode) {
        return (
            <Card>
                <CardHeader>
                    <CardTitle>Workspace backup</CardTitle>
                    <CardDescription>
                        Native desktop backup dialogs are disabled in server mode. Browser workspace backup and restore
                        are not available yet.
                    </CardDescription>
                </CardHeader>
            </Card>
        );
    }

    return (
        <div className="space-y-6">
            <Card>
                <CardHeader>
                    <CardTitle>Workspace backup</CardTitle>
                    <CardDescription>
                        Exports your profiles, pipelines and scan history, the complete Knowledge Vault catalog with
                        categories, subject matching options, aliases, archived subjects and lessons, employer evidence
                        and saved handbook chapters, cover letters, assistant conversation, application timeline,
                        persistent documents, and intro media as one portable archive (cv-workspace-YYYY-MM-DD.zip) that
                        a future restore can validate before changing anything. Installation secrets, AI key references,
                        sessions, and queued or running work are never included — after restoring you will be asked to
                        set up your AI key again.
                    </CardDescription>
                </CardHeader>
                <CardContent className="space-y-3">
                    <p role="alert" className="text-sm font-medium text-destructive">
                        The archive is private and unencrypted, including free text such as your summaries and messages.
                        Anyone who can read the file can read everything in it — store it somewhere safe.
                    </p>
                    <Dialog open={open} onOpenChange={setOpen}>
                        <DialogTrigger asChild>
                            <Button type="button" disabled={pending}>
                                Export workspace…
                            </Button>
                        </DialogTrigger>
                        <DialogContent>
                            <DialogHeader>
                                <DialogTitle>Export workspace?</DialogTitle>
                                <DialogDescription>
                                    The CV desktop app will ask where to save the archive as workspace format v3. The
                                    export reads a consistent snapshot and includes the full Knowledge Vault catalog,
                                    matching settings, archived subjects and lessons, and saved chapters — while work in
                                    progress is recorded as interrupted history, never as runnable work, and no secrets
                                    or sign-in data are included.
                                </DialogDescription>
                            </DialogHeader>
                            <DialogFooter>
                                <Button
                                    type="button"
                                    variant="outline"
                                    onClick={() => setOpen(false)}
                                    disabled={pending}
                                >
                                    Cancel
                                </Button>
                                <Button type="button" onClick={() => run()} disabled={pending}>
                                    {pending ? 'Sending…' : 'Export workspace'}
                                </Button>
                            </DialogFooter>
                        </DialogContent>
                    </Dialog>
                    {notice && (
                        <p role="status" className="text-sm text-muted-foreground">
                            {notice}
                        </p>
                    )}
                    {error && (
                        <p role="alert" className="text-sm text-destructive">
                            {error}
                        </p>
                    )}
                </CardContent>
            </Card>

            <Card>
                <CardHeader>
                    <CardTitle>Restore workspace</CardTitle>
                    <CardDescription>
                        Choose a workspace archive in the desktop app. CV validates it read-only first — member names,
                        checksums, sizes, and the whole profile/pipeline/Vault graph — and shows you exactly what it
                        contains. Nothing in your current workspace changes until you confirm the replacement below. v3
                        archives include the complete Knowledge Vault catalog, matching options, archived subjects and
                        lessons, saved chapters and employer evidence. v2 archives restore saved Vault chapters and
                        employer evidence while merging the existing catalog. Older v1 archives restore your history
                        without any Vault data; you can index saved jobs locally after restoring to rebuild employer
                        evidence without starting AI generation.
                    </CardDescription>
                </CardHeader>
                <CardContent className="space-y-3">
                    <div className="flex flex-wrap gap-2">
                        <Button type="button" disabled={previewing} onClick={() => startRestore()}>
                            {previewing ? 'Waiting for archive selection…' : 'Choose archive to preview…'}
                        </Button>
                        {previewing && (
                            <Button
                                type="button"
                                variant="outline"
                                onClick={() => {
                                    stopWaiting.current = true;
                                }}
                            >
                                Stop waiting
                            </Button>
                        )}
                    </div>
                    {previewing && (
                        <p role="status" className="text-sm text-muted-foreground">
                            Choose the archive in the CV desktop app window. The file is only read and validated —
                            nothing is restored yet.
                        </p>
                    )}
                    {preview && (
                        <div className="space-y-3 rounded-md border p-3">
                            {preview.version < 2 ? (
                                <p role="status" className="text-sm text-muted-foreground">
                                    This v1 archive does not include any Knowledge Vault history. After restoring, index
                                    saved jobs locally to rebuild employer evidence; no AI generation is started
                                    automatically.
                                </p>
                            ) : preview.version < 3 ? (
                                <p role="status" className="text-sm text-muted-foreground">
                                    This v2 archive includes saved Knowledge Vault chapters and employer evidence, with
                                    its manual category choices merged into the current catalog.
                                </p>
                            ) : (
                                <p role="status" className="text-sm text-muted-foreground">
                                    This v3 archive includes the complete Knowledge Vault catalog, matching options,
                                    archived subjects and lessons, saved chapters and employer evidence.
                                </p>
                            )}
                            <dl className="grid gap-2 text-sm sm:grid-cols-2">
                                <div>
                                    <dt className="text-muted-foreground">Profiles</dt>
                                    <dd className="font-medium">{preview.summary.profiles}</dd>
                                </div>
                                <div>
                                    <dt className="text-muted-foreground">Pipelines</dt>
                                    <dd className="font-medium">{preview.summary.pipelines}</dd>
                                </div>
                                <div>
                                    <dt className="text-muted-foreground">Documents</dt>
                                    <dd className="font-medium">{preview.summary.documents}</dd>
                                </div>
                                <div>
                                    <dt className="text-muted-foreground">Archive date</dt>
                                    <dd className="font-medium">{formatArchiveDate(preview.created_at)}</dd>
                                </div>
                                <div>
                                    <dt className="text-muted-foreground">Archive size</dt>
                                    <dd className="font-medium">{formatBytes(preview.summary.bytes)}</dd>
                                </div>
                                <div>
                                    <dt className="text-muted-foreground">Contents size</dt>
                                    <dd className="font-medium">{formatBytes(preview.uncompressed_size)}</dd>
                                </div>
                            </dl>
                            {preview.warnings.length > 0 && (
                                <ul className="list-disc space-y-1 pl-5 text-sm text-muted-foreground">
                                    {preview.warnings.map((warning) => (
                                        <li key={warning}>{warning}</li>
                                    ))}
                                </ul>
                            )}
                            <Dialog open={confirmOpen} onOpenChange={setConfirmOpen}>
                                <DialogTrigger asChild>
                                    <Button type="button" variant="destructive">
                                        Replace this workspace…
                                    </Button>
                                </DialogTrigger>
                                <DialogContent>
                                    <DialogHeader>
                                        <DialogTitle>Replace this workspace?</DialogTitle>
                                        <DialogDescription>
                                            This replaces the current workspace with the previewed archive (
                                            {preview.summary.profiles} profiles, {preview.summary.pipelines} pipelines,{' '}
                                            {preview.summary.documents} documents, archived{' '}
                                            {formatArchiveDate(preview.created_at)}). Content that exists only in the
                                            current workspace and is not in this archive will be gone — export a backup
                                            of the current workspace first if you need it.
                                        </DialogDescription>
                                    </DialogHeader>
                                    <ul className="list-disc space-y-1 pl-5 text-sm text-muted-foreground">
                                        <li>
                                            Secrets, sign-in data, sessions, and the AI key reference are never in the
                                            archive — after restoring you will set up your AI key again. This
                                            workspace&apos;s password and sign-in stay as they are.
                                        </li>
                                        <li>
                                            Work that was running in the archive is included only as interrupted history
                                            and will never run automatically.
                                        </li>
                                        <li>
                                            Scheduled sources stay disabled after the restore until you enable them.
                                        </li>
                                        <li>
                                            v3 archives restore the complete Knowledge Vault catalog — categories,
                                            matching options, archived subjects and lessons, saved chapters — and
                                            employer evidence. v2 archives merge saved Vault chapters and employer
                                            evidence into the current catalog. A v1 archive restores history without any
                                            Vault data; you can index saved jobs locally afterwards without starting AI
                                            generation.
                                        </li>
                                        <li>
                                            The confirmation is bound to this exact archive and the current settings —
                                            if either changes, you will preview again before anything proceeds.
                                        </li>
                                        <li>
                                            CV restarts during the restore. If it is interrupted partway, it reopens on
                                            one complete workspace — your previous one or the restored one, never a
                                            mixture — and your password is still required to sign in.
                                        </li>
                                    </ul>
                                    {passwordEnabled && (
                                        <div className="space-y-2">
                                            <label htmlFor="restore-current-password" className="text-sm font-medium">
                                                Current password
                                            </label>
                                            <Input
                                                id="restore-current-password"
                                                type="password"
                                                value={currentPassword}
                                                onChange={(event) => setCurrentPassword(event.target.value)}
                                                autoComplete="current-password"
                                                disabled={confirming}
                                            />
                                        </div>
                                    )}
                                    <DialogFooter>
                                        <Button
                                            type="button"
                                            variant="outline"
                                            onClick={() => setConfirmOpen(false)}
                                            disabled={confirming}
                                        >
                                            Cancel
                                        </Button>
                                        <Button
                                            type="button"
                                            variant="destructive"
                                            onClick={() => replaceWorkspace()}
                                            disabled={confirming}
                                        >
                                            {confirming ? 'Confirming…' : 'Replace this workspace'}
                                        </Button>
                                    </DialogFooter>
                                </DialogContent>
                            </Dialog>
                        </div>
                    )}
                    {restoreNotice && (
                        <p role="status" className="text-sm text-muted-foreground">
                            {restoreNotice}
                        </p>
                    )}
                    {restoreError && (
                        <p role="alert" className="text-sm text-destructive">
                            {restoreError}
                        </p>
                    )}
                </CardContent>
            </Card>
        </div>
    );
}
