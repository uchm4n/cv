import { Link, router, useForm, usePage } from '@inertiajs/react';
import { useState } from 'react';
import type { FormEvent } from 'react';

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
import { xsrfToken } from '@/lib/utils';
import type { SharedData } from '@/types';

interface CvImportDialogProps {
    kind: 'json' | 'pdf';
    onClose: () => void;
    fromWizard: boolean;
}

interface PdfDestination {
    provider: string;
    model: string;
    host: string;
}

interface PdfSummary {
    handle: string;
    pages: number;
    characters: number;
    destination: PdfDestination;
    ai_revision: number | null;
    configured: boolean;
}

async function jsonError(response: Response, fallback: string): Promise<string> {
    try {
        const body = (await response.json()) as {
            message?: unknown;
            errors?: Record<string, unknown>;
        };
        const field = body.errors?.file ?? body.errors?.consent;
        if (Array.isArray(field) && typeof field[0] === 'string') {
            return field[0];
        }
        if (typeof body.message === 'string' && body.message) {
            return body.message;
        }
    } catch {
        // Non-JSON error body: fall through to the generic message.
    }
    return fallback;
}

export default function CvImportDialog({ kind, onClose, fromWizard }: CvImportDialogProps) {
    const { local_standalone } = usePage<SharedData>().props;
    const jsonForm = useForm<{ file: File | null }>({ file: null });
    const [file, setFile] = useState<File | null>(null);
    const [summary, setSummary] = useState<PdfSummary | null>(null);
    const [consentChecked, setConsentChecked] = useState(false);
    const [destinationChanged, setDestinationChanged] = useState(false);
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState<string | null>(null);

    function requestHeaders(): Record<string, string> {
        return {
            Accept: 'application/json',
            'X-XSRF-TOKEN': xsrfToken(),
        };
    }

    async function cancelStagedText() {
        if (!summary) {
            return;
        }
        try {
            await fetch(`/admin/cv-imports/${summary.handle}`, {
                method: 'DELETE',
                headers: requestHeaders(),
            });
        } catch {
            // The staged text expires on its own; closing must not fail.
        }
    }

    async function close() {
        await cancelStagedText();
        onClose();
    }

    function submitJson(event: FormEvent<HTMLFormElement>) {
        event.preventDefault();
        jsonForm.post('/admin/cv-imports/json', { forceFormData: true, preserveScroll: true });
    }

    async function uploadPdf() {
        if (!file) {
            return;
        }
        setBusy(true);
        setError(null);

        try {
            const form = new FormData();
            form.append('file', file);
            const response = await fetch('/admin/cv-imports/pdf', {
                method: 'POST',
                headers: requestHeaders(),
                body: form,
            });

            if (!response.ok) {
                throw new Error(await jsonError(response, 'This PDF could not be read locally.'));
            }

            setSummary((await response.json()) as PdfSummary);
            setConsentChecked(false);
            setDestinationChanged(false);
        } catch (reason) {
            setError(reason instanceof Error ? reason.message : 'This PDF could not be read locally.');
        } finally {
            setBusy(false);
        }
    }

    async function confirmSend() {
        if (!summary || !consentChecked) {
            return;
        }
        setBusy(true);
        setError(null);

        try {
            const response = await fetch(`/admin/cv-imports/${summary.handle}/draft`, {
                method: 'POST',
                headers: {
                    ...requestHeaders(),
                    'Content-Type': 'application/json',
                },
                body: JSON.stringify({ consent: true, ai_revision: summary.ai_revision }),
            });
            const body = (await response.json().catch(() => null)) as {
                redirect?: unknown;
                error?: unknown;
                message?: unknown;
                destination?: PdfDestination;
                ai_revision?: number | null;
            } | null;

            if (response.ok && typeof body?.redirect === 'string') {
                router.visit(body.redirect);
                return;
            }

            if (response.status === 409 && body?.destination) {
                setSummary({
                    ...summary,
                    destination: body.destination,
                    ai_revision: body.ai_revision ?? null,
                });
                setConsentChecked(false);
                setDestinationChanged(true);
                return;
            }

            if (response.status === 404) {
                setSummary(null);
                setConsentChecked(false);
                setError('This PDF text has expired. Upload the file again.');
                return;
            }

            if (body?.error === 'generation_failed' && typeof body.message === 'string') {
                setError(body.message);
                return;
            }

            setError('The profile could not be generated. Please try again.');
        } catch {
            setError('The request could not be completed. Please try again.');
        } finally {
            setBusy(false);
        }
    }

    const host = summary && summary.destination.host ? summary.destination.host : 'an unknown host';

    return (
        <Dialog
            open
            onOpenChange={(open) => {
                if (!open) {
                    void close();
                }
            }}
        >
            <DialogContent className="sm:max-w-md">
                <DialogHeader>
                    <DialogTitle>{kind === 'json' ? 'Import CV from JSON' : 'Import CV from PDF'}</DialogTitle>
                    <DialogDescription>
                        {kind === 'json'
                            ? 'Choose a cv.profile JSON file. Nothing is saved until you review it.'
                            : 'Your PDF is read on this device first. Nothing is sent anywhere until you confirm the destination below.'}
                    </DialogDescription>
                </DialogHeader>

                {kind === 'json' ? (
                    <form onSubmit={submitJson} className="space-y-4">
                        <Input
                            type="file"
                            accept=".json,application/json"
                            aria-label="CV profile JSON file"
                            onChange={(e) => jsonForm.setData('file', e.target.files?.[0] ?? null)}
                        />
                        {jsonForm.errors.file && (
                            <p role="alert" className="text-sm text-destructive">
                                {jsonForm.errors.file}
                            </p>
                        )}
                        <DialogFooter className="sm:justify-between">
                            <Button type="button" variant="ghost" onClick={() => void close()}>
                                Cancel
                            </Button>
                            <Button type="submit" disabled={!jsonForm.data.file || jsonForm.processing}>
                                Review import
                            </Button>
                        </DialogFooter>
                    </form>
                ) : summary === null ? (
                    <div className="space-y-4">
                        <Input
                            type="file"
                            accept=".pdf,application/pdf"
                            aria-label="CV PDF file"
                            onChange={(e) => setFile(e.target.files?.[0] ?? null)}
                        />
                        {error && (
                            <p role="alert" className="text-sm text-destructive">
                                {error}
                            </p>
                        )}
                        <DialogFooter className="sm:justify-between">
                            <Button type="button" variant="ghost" disabled={busy} onClick={() => void close()}>
                                Cancel
                            </Button>
                            <Button type="button" disabled={!file || busy} onClick={() => void uploadPdf()}>
                                {busy ? 'Reading PDF…' : 'Read PDF locally'}
                            </Button>
                        </DialogFooter>
                    </div>
                ) : !summary.configured ? (
                    <div className="space-y-4">
                        <p className="text-sm">
                            AI is not configured yet, so the extracted text cannot be turned into a profile. Configure
                            an AI provider first, then upload the PDF again.
                        </p>
                        <DialogFooter className="sm:justify-between">
                            <Button type="button" variant="ghost" onClick={() => void close()}>
                                Cancel
                            </Button>
                            {fromWizard ? (
                                <Button asChild>
                                    <Link href="/admin/onboarding">Configure AI</Link>
                                </Button>
                            ) : local_standalone ? (
                                <Button asChild>
                                    <Link href="/admin/settings">Configure AI in Settings</Link>
                                </Button>
                            ) : (
                                <p className="text-sm text-muted-foreground">
                                    Ask your administrator to configure an AI provider.
                                </p>
                            )}
                        </DialogFooter>
                    </div>
                ) : (
                    <div className="space-y-4">
                        <p className="text-sm text-muted-foreground">
                            {summary.pages} {summary.pages === 1 ? 'page' : 'pages'} · {summary.characters} characters
                            of text extracted locally.
                        </p>
                        {destinationChanged && (
                            <p role="alert" className="text-sm text-destructive">
                                The AI destination changed since this PDF was uploaded. Nothing was sent. Review the new
                                destination and confirm again.
                            </p>
                        )}
                        <p className="font-medium">
                            Send extracted text to {summary.destination.provider} ({summary.destination.model}) at{' '}
                            {host}?
                        </p>
                        <p className="text-sm text-muted-foreground">
                            Only the extracted text is sent — never the PDF file itself. Your provider may charge for
                            this request. The result is only a draft: check it over in the editor before saving.
                        </p>
                        <label className="flex items-start gap-2 text-sm">
                            <Checkbox
                                checked={consentChecked}
                                onCheckedChange={(checked) => setConsentChecked(checked === true)}
                                aria-label="Confirm sending the extracted text"
                                className="mt-0.5"
                            />
                            <span>I understand and want to send the extracted text to this destination.</span>
                        </label>
                        {error && (
                            <p role="alert" className="text-sm text-destructive">
                                {error}
                            </p>
                        )}
                        <DialogFooter className="sm:justify-between">
                            <Button type="button" variant="ghost" disabled={busy} onClick={() => void close()}>
                                Cancel
                            </Button>
                            <Button
                                type="button"
                                disabled={!consentChecked || busy}
                                aria-busy={busy}
                                onClick={() => void confirmSend()}
                            >
                                {busy ? 'Generating…' : error ? 'Try again' : 'Send and generate draft'}
                            </Button>
                        </DialogFooter>
                    </div>
                )}
            </DialogContent>
        </Dialog>
    );
}
