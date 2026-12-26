import { router } from '@inertiajs/react';
import { useState } from 'react';

import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Checkbox } from '@/components/ui/checkbox';
import { Input } from '@/components/ui/input';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { xsrfToken } from '@/lib/utils';

import {
    clearDraftForProvider,
    credentialStatusLabel,
    probeDetailLine,
    probeReasonHint,
    probeReasonLabel,
    probeStatusLabel,
    type AiDraft,
    type CredentialView,
    type ProbeDetailView,
    type ProbeReportView,
    type ProbeStatusValue,
    type ProviderView,
    type SettingsView,
} from './preferences';

interface AiPanelProps {
    settings: SettingsView;
    providers: ProviderView[];
    credential: CredentialView;
    serverMode?: boolean;
}

export default function AiPanel({ settings, providers, credential, serverMode = false }: AiPanelProps) {
    const saved = settings.ai;
    const [draft, setDraft] = useState<AiDraft>({
        provider: saved?.provider ?? 'openrouter',
        model: saved?.model ?? '',
        key: '',
        endpoint: saved?.endpoint ?? '',
        effort: saved?.effort ?? '',
        session_id: saved?.session_id ?? '',
        evaluation_timeout_minutes: String(
            Math.round((saved?.evaluation_timeout_seconds ?? settings.defaults.evaluation_timeout_seconds) / 60),
        ),
    });
    const [clearKey, setClearKey] = useState(false);
    const [allowSession, setAllowSession] = useState(false);
    const [currentPassword, setCurrentPassword] = useState('');
    const [processing, setProcessing] = useState(false);
    const [error, setError] = useState<string | null>(null);
    const [probe, setProbe] = useState<ProbeReportView | null>(null);
    const [probing, setProbing] = useState(false);
    const [fieldErrors, setFieldErrors] = useState<Record<string, string>>({});

    // Server field names mapped onto draft fields (api_key -> key).
    function fieldErrorsFrom(payload: { errors?: Record<string, string[]> } | null): Record<string, string> {
        const out: Record<string, string> = {};
        for (const [field, messages] of Object.entries(payload?.errors ?? {})) {
            const first = messages?.[0];
            if (first) {
                out[field === 'api_key' ? 'key' : field] = first;
            }
        }

        return out;
    }

    function clearFieldError(field: string) {
        setFieldErrors((current) => {
            if (!current[field]) {
                return current;
            }
            const next = { ...current };
            delete next[field];

            return next;
        });
    }

    const selected = providers.find((provider) => provider.slug === draft.provider);

    async function save() {
        setProcessing(true);
        setError(null);
        setFieldErrors({});
        try {
            // Explicit secret JSON: the key never rides an Inertia form
            // (which would flash it back as old input on errors).
            const response = await fetch('/admin/settings/ai', {
                method: 'PATCH',
                headers: {
                    'Content-Type': 'application/json',
                    Accept: 'application/json',
                    'X-XSRF-TOKEN': xsrfToken(),
                },
                body: JSON.stringify({
                    revision: settings.revision,
                    provider: draft.provider,
                    model: draft.model,
                    endpoint: draft.endpoint,
                    effort: draft.effort,
                    evaluation_timeout_seconds: Math.round(Number(draft.evaluation_timeout_minutes) * 60),
                    ...(serverMode ? {} : { session_id: draft.session_id }),
                    api_key: draft.key,
                    clear_key: clearKey,
                    allow_session: serverMode ? false : allowSession,
                    ...(serverMode && currentPassword ? { current_password: currentPassword } : {}),
                }),
            });
            if (!response.ok) {
                const payload = (await response.json().catch(() => null)) as {
                    message?: string;
                    errors?: Record<string, string[]>;
                } | null;
                const fields = fieldErrorsFrom(payload);
                if (Object.keys(fields).length > 0) {
                    setFieldErrors(fields);

                    return;
                }
                throw new Error(payload?.message ?? `Saving AI settings failed (${response.status}).`);
            }
            setDraft((current) => ({ ...current, key: '' }));
            setCurrentPassword('');
            router.reload();
        } catch (reason) {
            setError(reason instanceof Error ? reason.message : 'Saving AI settings failed.');
        } finally {
            setProcessing(false);
        }
    }

    async function testConnection() {
        setProbing(true);
        setError(null);
        setFieldErrors({});
        try {
            const response = await fetch('/admin/settings/ai-tests', {
                method: 'POST',
                headers: {
                    'Content-Type': 'application/json',
                    Accept: 'application/json',
                    'X-XSRF-TOKEN': xsrfToken(),
                },
                body: JSON.stringify({
                    provider: draft.provider,
                    model: draft.model,
                    endpoint: draft.endpoint || undefined,
                    effort: draft.effort || undefined,
                    ...(serverMode ? {} : { session_id: draft.session_id || undefined }),
                    api_key: draft.key || undefined,
                }),
            });
            if (!response.ok) {
                const payload = (await response.json().catch(() => null)) as {
                    message?: string;
                    errors?: Record<string, string[]>;
                } | null;
                const fields = fieldErrorsFrom(payload);
                if (Object.keys(fields).length > 0) {
                    setFieldErrors(fields);

                    return;
                }
                throw new Error(payload?.message ?? `Connection test failed (${response.status}).`);
            }
            setProbe((await response.json()) as ProbeReportView);
        } catch (reason) {
            setError(reason instanceof Error ? reason.message : 'Connection test failed.');
        } finally {
            setProbing(false);
        }
    }

    return (
        <Card>
            <CardHeader>
                <CardTitle>AI provider</CardTitle>
                <CardDescription>
                    One active model. The provider receives the prompts and documents you choose to send to it (for
                    example job postings during a scan, or CV text only after you consent to extraction).{' '}
                    {credential.storage === 'file'
                        ? 'Your key is saved on this server with owner-only file permissions and is never shown again.'
                        : serverMode
                          ? 'Your key is stored by the selected server credential backend and is never shown again.'
                          : 'Your key is stored by the supervisor in the OS credential store and is never shown again.'}
                </CardDescription>
            </CardHeader>
            <CardContent className="space-y-4">
                <p role="status" className="text-sm text-muted-foreground">
                    {credentialStatusLabel(credential)}
                </p>

                <div className="space-y-2">
                    <label className="text-sm font-medium" htmlFor="ai-provider">
                        Provider
                    </label>
                    <Select
                        value={draft.provider}
                        onValueChange={(provider) => {
                            clearFieldError('provider');
                            setDraft((current) => clearDraftForProvider(current, provider));
                        }}
                    >
                        <SelectTrigger
                            id="ai-provider"
                            className="w-full sm:w-80"
                            aria-invalid={Boolean(fieldErrors.provider)}
                            aria-describedby={fieldErrors.provider ? 'ai-provider-error' : undefined}
                        >
                            <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                            {providers.map((provider) => (
                                <SelectItem key={provider.slug} value={provider.slug}>
                                    {provider.label}
                                </SelectItem>
                            ))}
                        </SelectContent>
                    </Select>
                    {selected?.preset_url ? (
                        <p className="text-xs text-muted-foreground">Preset endpoint: {selected.preset_url}</p>
                    ) : (
                        <p className="text-xs text-muted-foreground">Custom providers use the endpoint you enter.</p>
                    )}
                    {fieldErrors.provider && (
                        <p id="ai-provider-error" className="text-xs text-destructive">
                            {fieldErrors.provider}
                        </p>
                    )}
                </div>

                <div className="grid gap-4 sm:grid-cols-2">
                    <div className="space-y-2">
                        <label className="text-sm font-medium" htmlFor="ai-model">
                            Model
                        </label>
                        <Input
                            id="ai-model"
                            value={draft.model}
                            onChange={(event) => {
                                clearFieldError('model');
                                setDraft({ ...draft, model: event.target.value });
                            }}
                            autoComplete="off"
                            aria-invalid={Boolean(fieldErrors.model)}
                            aria-describedby={fieldErrors.model ? 'ai-model-error' : undefined}
                        />
                        {fieldErrors.model && (
                            <p id="ai-model-error" className="text-xs text-destructive">
                                {fieldErrors.model}
                            </p>
                        )}
                    </div>
                    <div className="space-y-2">
                        <label className="text-sm font-medium" htmlFor="ai-endpoint">
                            Endpoint
                        </label>
                        <Input
                            id="ai-endpoint"
                            value={draft.endpoint}
                            onChange={(event) => {
                                clearFieldError('endpoint');
                                setDraft({ ...draft, endpoint: event.target.value });
                            }}
                            placeholder={selected?.preset_url ?? 'https://your-provider.example/v1'}
                            autoComplete="off"
                            aria-invalid={Boolean(fieldErrors.endpoint)}
                            aria-describedby={fieldErrors.endpoint ? 'ai-endpoint-error' : undefined}
                        />
                        {fieldErrors.endpoint && (
                            <p id="ai-endpoint-error" className="text-xs text-destructive">
                                {fieldErrors.endpoint}
                            </p>
                        )}
                    </div>
                    <div className="space-y-2">
                        <label className="text-sm font-medium" htmlFor="ai-effort">
                            Reasoning effort (optional)
                        </label>
                        <Input
                            id="ai-effort"
                            value={draft.effort}
                            onChange={(event) => {
                                clearFieldError('effort');
                                setDraft({ ...draft, effort: event.target.value });
                            }}
                            autoComplete="off"
                            aria-invalid={Boolean(fieldErrors.effort)}
                            aria-describedby={fieldErrors.effort ? 'ai-effort-error' : undefined}
                        />
                        {fieldErrors.effort && (
                            <p id="ai-effort-error" className="text-xs text-destructive">
                                {fieldErrors.effort}
                            </p>
                        )}
                    </div>
                    <div className="space-y-2">
                        <label className="text-sm font-medium" htmlFor="ai-evaluation-timeout">
                            Evaluation time limit (minutes)
                        </label>
                        <Input
                            id="ai-evaluation-timeout"
                            type="number"
                            min={1}
                            max={15}
                            step={1}
                            value={draft.evaluation_timeout_minutes}
                            onChange={(event) => {
                                clearFieldError('evaluation_timeout_seconds');
                                setDraft({ ...draft, evaluation_timeout_minutes: event.target.value });
                            }}
                            aria-invalid={Boolean(fieldErrors.evaluation_timeout_seconds)}
                            aria-describedby={
                                fieldErrors.evaluation_timeout_seconds
                                    ? 'ai-evaluation-timeout-error'
                                    : 'ai-evaluation-timeout-help'
                            }
                        />
                        <p id="ai-evaluation-timeout-help" className="text-xs text-muted-foreground">
                            How long one evaluation may run before failing. 1–15 minutes.
                        </p>
                        {fieldErrors.evaluation_timeout_seconds && (
                            <p id="ai-evaluation-timeout-error" className="text-xs text-destructive">
                                {fieldErrors.evaluation_timeout_seconds}
                            </p>
                        )}
                    </div>
                    {!serverMode ? (
                        <div className="space-y-2">
                            <label className="text-sm font-medium" htmlFor="ai-session">
                                Session ID (optional)
                            </label>
                            <Input
                                id="ai-session"
                                value={draft.session_id}
                                onChange={(event) => {
                                    clearFieldError('session_id');
                                    setDraft({ ...draft, session_id: event.target.value });
                                }}
                                autoComplete="off"
                                aria-invalid={Boolean(fieldErrors.session_id)}
                                aria-describedby={fieldErrors.session_id ? 'ai-session-error' : undefined}
                            />
                            {fieldErrors.session_id && (
                                <p id="ai-session-error" className="text-xs text-destructive">
                                    {fieldErrors.session_id}
                                </p>
                            )}
                        </div>
                    ) : (
                        <p className="text-xs text-muted-foreground self-end">
                            Session overrides are disabled on this server.
                        </p>
                    )}
                </div>

                <div className="space-y-2">
                    <label className="text-sm font-medium" htmlFor="ai-key">
                        API key
                    </label>
                    <Input
                        id="ai-key"
                        type="password"
                        value={draft.key}
                        onChange={(event) => {
                            clearFieldError('key');
                            setDraft({ ...draft, key: event.target.value });
                        }}
                        placeholder={credential.has_key ? 'Leave blank to keep the saved key' : 'Paste a new key'}
                        autoComplete="new-password"
                        aria-invalid={Boolean(fieldErrors.key)}
                        aria-describedby={fieldErrors.key ? 'ai-key-error' : undefined}
                    />
                    <p className="text-xs text-muted-foreground">
                        Leaving this blank keeps the saved key for the same provider and endpoint. Changing provider or
                        endpoint always requires a new key for that destination.
                    </p>
                    {fieldErrors.key && (
                        <p id="ai-key-error" className="text-xs text-destructive">
                            {fieldErrors.key}
                        </p>
                    )}
                </div>

                <label className="flex items-start gap-2 text-sm" htmlFor="ai-clear-key">
                    <Checkbox
                        id="ai-clear-key"
                        checked={clearKey}
                        onCheckedChange={(checked) => setClearKey(checked === true)}
                    />
                    <span>Remove the saved key</span>
                </label>

                {!serverMode && (
                    <label className="flex items-start gap-2 text-sm" htmlFor="ai-allow-session">
                        <Checkbox
                            id="ai-allow-session"
                            checked={allowSession}
                            onCheckedChange={(checked) => setAllowSession(checked === true)}
                        />
                        <span>
                            If the OS credential store is unavailable, keep the key in supervisor memory for this
                            session only (it is forgotten when the app quits).
                        </span>
                    </label>
                )}

                {serverMode && (
                    <div className="space-y-2">
                        <label className="text-sm font-medium" htmlFor="ai-current-password">
                            Current password
                        </label>
                        <Input
                            id="ai-current-password"
                            type="password"
                            value={currentPassword}
                            onChange={(event) => {
                                clearFieldError('current_password');
                                setCurrentPassword(event.target.value);
                            }}
                            autoComplete="current-password"
                            aria-invalid={Boolean(fieldErrors.current_password)}
                            aria-describedby={fieldErrors.current_password ? 'ai-current-password-error' : undefined}
                        />
                        <p className="text-xs text-muted-foreground">
                            Required when changing the AI provider, endpoint, or key.
                        </p>
                        {fieldErrors.current_password && (
                            <p id="ai-current-password-error" className="text-xs text-destructive">
                                {fieldErrors.current_password}
                            </p>
                        )}
                    </div>
                )}

                {error && (
                    <p role="alert" className="text-sm text-destructive">
                        {error}
                    </p>
                )}

                {probe && (
                    <div className="space-y-3 rounded-md border p-3 text-sm" role="status">
                        <ProbeCapability
                            name="Structured generation"
                            status={probe.structured}
                            reason={probe.structured_reason}
                            detail={probe.structured_detail}
                        />
                        <ProbeCapability
                            name="Tool calling"
                            status={probe.tools}
                            reason={probe.tools_reason}
                            detail={probe.tools_detail}
                        />
                        <p className="text-xs text-muted-foreground">
                            Testing sends a few small real requests and may count toward provider usage.
                        </p>
                    </div>
                )}

                <div className="flex flex-wrap gap-2">
                    <Button type="button" onClick={testConnection} disabled={probing || processing} variant="outline">
                        {probing ? 'Testing…' : 'Test connection'}
                    </Button>
                    <Button type="button" onClick={save} disabled={processing || probing}>
                        {processing ? 'Saving…' : 'Save AI settings'}
                    </Button>
                </div>
            </CardContent>
        </Card>
    );
}

function ProbeCapability({
    name,
    status,
    reason,
    detail,
}: {
    name: string;
    status: ProbeStatusValue;
    reason?: string;
    detail?: ProbeDetailView;
}) {
    const title = reason ? probeReasonLabel(reason) : null;
    const hint = reason ? probeReasonHint(reason) : null;
    const technical = probeDetailLine(detail);

    return (
        <div>
            <p>
                {name}: <strong>{probeStatusLabel(status)}</strong>
                {title ? ` — ${title}` : ''}
            </p>
            {detail?.message && <p className="mt-0.5 text-muted-foreground">{detail.message}</p>}
            {technical && <p className="mt-0.5 text-xs text-muted-foreground">{technical}</p>}
            {hint && status !== 'skipped' && <p className="mt-0.5 text-xs text-muted-foreground">{hint}</p>}
        </div>
    );
}
