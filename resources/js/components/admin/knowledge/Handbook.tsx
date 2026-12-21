import { Link, router } from '@inertiajs/react';
import { Loader2 } from 'lucide-react';
import type { FormEvent } from 'react';
import { useEffect, useRef, useState } from 'react';

import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { cn, xsrfToken } from '@/lib/utils';
import type {
    ChapterAuthorship,
    ChapterDisplayState,
    ChapterKind,
    ChapterSummaryView,
    KnowledgeFilters,
    ResourceView,
} from '@/types';

import { chapterEditorHref, errorText, formatKnowledgeDate, knowledgeHref, type HandbookProps } from './types';

const inlineLinkClass =
    'rounded-sm font-medium text-vault-link underline decoration-vault-rule/70 underline-offset-4 transition-colors hover:text-vault-link-hover';

const MAX_OBJECTIVE_CHARS = 160;

const DISPLAY_STATES: ChapterDisplayState[] = ['ready', 'pending', 'failed', 'retryable'];

export function validateFollowUpObjective(value: string): string | null {
    const objective = value.trim();
    if (!objective) {
        return 'Enter a learning objective.';
    }
    if (Array.from(objective).length > MAX_OBJECTIVE_CHARS) {
        return `Keep the learning objective to ${MAX_OBJECTIVE_CHARS} characters or fewer.`;
    }
    return null;
}

export function busyReloadOptions(clear: () => void): { onFinish: () => void } {
    return { onFinish: clear };
}

export function archivedGenerationConflict(
    status: number,
    payload: unknown,
): { message: string; restoreUrl: string } | null {
    if (status !== 409 || !isRecord(payload)) {
        return null;
    }
    const restoreUrl = payload.restore_url;
    if (typeof restoreUrl !== 'string' || !restoreUrl.startsWith('/admin/knowledge-vault/settings?section=archive')) {
        return null;
    }
    const message =
        typeof payload.message === 'string' && payload.message
            ? payload.message
            : 'This objective is archived. Restore it from Archive before generating it again.';
    return { message, restoreUrl };
}

interface SafeObjective {
    objective: string;
    chapter_id: number | null;
}

type ParsedOutline =
    | { kind: 'none' }
    | { kind: 'malformed' }
    | {
          kind: 'ok';
          state: ChapterDisplayState;
          objectives: SafeObjective[];
          model: string | null;
          generated_at: string | null;
      };

interface SafeExample {
    explanation: string;
    code: string | null;
}

interface SafeChapter {
    id: number;
    objective: string;
    title: string;
    revision: number;
    authorship: ChapterAuthorship;
    model: string | null;
    generated_at: string | null;
    edited_at: string | null;
    explanation: string;
    examples: SafeExample[];
    exercise: string;
    solution: string;
}

type ParsedChapter = { kind: 'none' } | { kind: 'malformed' } | { kind: 'ok'; chapter: SafeChapter };

type GenerationResult =
    | { type: 'ok'; id: number }
    | { type: 'archived'; message: string; restoreUrl: string }
    | { type: 'busy' | 'unavailable' | 'failed' | 'validation' | 'error'; message: string };

function isRecord(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isChapterId(value: unknown): value is number {
    return typeof value === 'number' && Number.isSafeInteger(value) && value > 0;
}

function parseOutline(outline: HandbookProps['outline']): ParsedOutline {
    if (outline === null || outline === undefined) {
        return { kind: 'none' };
    }
    if (!isRecord(outline)) {
        return { kind: 'malformed' };
    }

    const state = outline.state;
    if (typeof state !== 'string' || !DISPLAY_STATES.includes(state as ChapterDisplayState)) {
        return { kind: 'malformed' };
    }

    const model = typeof outline.model === 'string' ? outline.model : null;
    const generated_at = typeof outline.generated_at === 'string' ? outline.generated_at : null;

    if (state !== 'ready') {
        return {
            kind: 'ok',
            state: state as ChapterDisplayState,
            objectives: [],
            model,
            generated_at,
        };
    }

    if (!Array.isArray(outline.objectives)) {
        return { kind: 'malformed' };
    }

    const objectives: SafeObjective[] = [];
    for (const entry of outline.objectives) {
        if (!isRecord(entry) || typeof entry.objective !== 'string') {
            return { kind: 'malformed' };
        }
        const chapterId = entry.chapter_id;
        if (chapterId !== null && chapterId !== undefined && !isChapterId(chapterId)) {
            return { kind: 'malformed' };
        }
        objectives.push({
            objective: entry.objective,
            chapter_id: typeof chapterId === 'number' ? chapterId : null,
        });
    }

    return {
        kind: 'ok',
        state: 'ready',
        objectives,
        model,
        generated_at,
    };
}

function parseChapter(chapter: HandbookProps['chapter']): ParsedChapter {
    if (chapter === null || chapter === undefined) {
        return { kind: 'none' };
    }
    if (!isRecord(chapter)) {
        return { kind: 'malformed' };
    }
    if (
        !isChapterId(chapter.id) ||
        chapter.kind !== 'lesson' ||
        typeof chapter.objective !== 'string' ||
        typeof chapter.title !== 'string' ||
        chapter.title.trim() === '' ||
        !isChapterId(chapter.revision) ||
        (chapter.authorship !== 'manual' &&
            chapter.authorship !== 'generated' &&
            chapter.authorship !== 'edited_generated') ||
        (chapter.model !== null && typeof chapter.model !== 'string') ||
        (chapter.generated_at !== null && typeof chapter.generated_at !== 'string') ||
        (chapter.edited_at !== null && typeof chapter.edited_at !== 'string') ||
        !isRecord(chapter.content)
    ) {
        return { kind: 'malformed' };
    }
    const authorship = chapter.authorship as ChapterAuthorship;
    const model = chapter.model as string | null;
    const generated_at = chapter.generated_at as string | null;
    const edited_at = chapter.edited_at as string | null;
    if (authorship === 'manual') {
        if (model !== null || generated_at !== null || edited_at !== null) {
            return { kind: 'malformed' };
        }
    } else if (authorship === 'generated') {
        if (
            typeof model !== 'string' ||
            model.trim() === '' ||
            typeof generated_at !== 'string' ||
            edited_at !== null
        ) {
            return { kind: 'malformed' };
        }
    } else if (
        typeof model !== 'string' ||
        model.trim() === '' ||
        typeof generated_at !== 'string' ||
        typeof edited_at !== 'string'
    ) {
        return { kind: 'malformed' };
    }

    const content = chapter.content;
    if (
        content.kind !== 'lesson' ||
        typeof content.explanation !== 'string' ||
        typeof content.exercise !== 'string' ||
        typeof content.solution !== 'string' ||
        !Array.isArray(content.examples)
    ) {
        return { kind: 'malformed' };
    }

    const examples: SafeExample[] = [];
    for (const entry of content.examples) {
        if (!isRecord(entry) || typeof entry.explanation !== 'string') {
            return { kind: 'malformed' };
        }
        if (entry.code !== undefined && entry.code !== null && typeof entry.code !== 'string') {
            return { kind: 'malformed' };
        }
        examples.push({
            explanation: entry.explanation,
            code: typeof entry.code === 'string' && entry.code.trim() !== '' ? entry.code : null,
        });
    }

    return {
        kind: 'ok',
        chapter: {
            id: chapter.id,
            objective: chapter.objective,
            title: chapter.title,
            revision: chapter.revision,
            authorship,
            model,
            generated_at,
            edited_at,
            explanation: content.explanation,
            examples,
            exercise: content.exercise,
            solution: content.solution,
        },
    };
}

function safeChapters(chapters: HandbookProps['chapters']): ChapterSummaryView[] {
    if (!Array.isArray(chapters)) {
        return [];
    }

    return chapters.filter((chapter): chapter is ChapterSummaryView => {
        if (!isRecord(chapter) || !isChapterId(chapter.id)) {
            return false;
        }
        const kind = chapter.kind;
        const state = chapter.state;
        if (kind !== 'outline' && kind !== 'lesson') {
            return false;
        }
        if (typeof state !== 'string' || !DISPLAY_STATES.includes(state as ChapterDisplayState)) {
            return false;
        }
        if (chapter.objective !== null && chapter.objective !== undefined && typeof chapter.objective !== 'string') {
            return false;
        }
        if (chapter.title !== null && chapter.title !== undefined && typeof chapter.title !== 'string') {
            return false;
        }
        if (!isChapterId(chapter.revision)) {
            return false;
        }
        return true;
    });
}

function chapterDisplayTitle(chapter: ChapterSummaryView): string {
    return chapter.title?.trim() || chapter.objective || 'Untitled chapter';
}

function safeResources(resources: HandbookProps['resources']): ResourceView[] {
    if (!Array.isArray(resources)) {
        return [];
    }

    return resources.filter((resource): resource is ResourceView => {
        if (!isRecord(resource)) {
            return false;
        }
        return (
            typeof resource.id === 'number' &&
            typeof resource.kind === 'string' &&
            typeof resource.title === 'string' &&
            typeof resource.url === 'string'
        );
    });
}

function isHttps(url: string): boolean {
    return url.startsWith('https://');
}

function objectiveAnchorId(index: number): string {
    return `handbook-objective-${index + 1}`;
}

function normalizeObjective(value: string): string {
    return value.normalize('NFC').trim().replace(/\s+/g, ' ').toLowerCase();
}

function Paragraphs({ text, idPrefix }: { text: string; idPrefix: string }) {
    const paragraphs = text.split(/\r?\n\s*\r?\n/);

    return (
        <>
            {paragraphs.map((paragraph, index) => (
                <p
                    key={`${idPrefix}-${index + 1}`}
                    id={`${idPrefix}-${index + 1}`}
                    className="mt-3 text-base leading-7 break-words whitespace-pre-wrap first:mt-0"
                >
                    {paragraph}
                </p>
            ))}
        </>
    );
}

export function ActionError({
    id,
    message,
    restoreUrl,
    className,
}: {
    id: string;
    message: string | null;
    restoreUrl?: string | null;
    className?: string;
}) {
    if (!message) {
        return null;
    }

    return (
        <div id={id} role="alert" className={cn('space-y-1 text-sm leading-5 text-destructive', className)}>
            <p>{message}</p>
            {restoreUrl && (
                <Link href={restoreUrl} className={cn(inlineLinkClass, 'text-sm leading-5')}>
                    Restore in Archive
                </Link>
            )}
        </div>
    );
}

export interface FollowUpFormProps {
    context: string;
    value: string;
    error: string | null;
    restoreUrl?: string | null;
    disabled: boolean;
    loading: boolean;
    onChange: (value: string) => void;
    onSubmit: (event: FormEvent<HTMLFormElement>) => void;
    onInvalid?: () => void;
}

export function FollowUpForm({
    context,
    value,
    error,
    restoreUrl,
    disabled,
    loading,
    onChange,
    onSubmit,
    onInvalid,
}: FollowUpFormProps) {
    const inputRef = useRef<HTMLInputElement>(null);

    return (
        <>
            <p id="handbook-follow-up-context" className="mt-2 text-base leading-7 text-muted-foreground">
                {context}
            </p>
            <p id="handbook-follow-up-hint" className="mt-1 text-sm leading-5 text-muted-foreground">
                Reusing the exact wording of a saved objective opens its existing chapter. Up to {MAX_OBJECTIVE_CHARS}{' '}
                characters.
            </p>
            <form onSubmit={onSubmit} className="mt-3 space-y-3">
                <div className="space-y-1.5">
                    <label htmlFor="handbook-follow-up-objective" className="text-sm leading-5 font-medium">
                        Follow-up objective
                    </label>
                    <Input
                        ref={inputRef}
                        id="handbook-follow-up-objective"
                        value={value}
                        onChange={(event) => onChange(event.target.value)}
                        required
                        onInvalid={(event) => {
                            event.preventDefault();
                            inputRef.current?.focus();
                            onInvalid?.();
                        }}
                        aria-invalid={error ? true : undefined}
                        aria-describedby={
                            error
                                ? 'handbook-follow-up-context handbook-follow-up-hint handbook-follow-up-error'
                                : 'handbook-follow-up-context handbook-follow-up-hint'
                        }
                        placeholder="e.g. Practice pattern matching"
                        disabled={disabled}
                    />
                    {error && (
                        <div className="space-y-1">
                            <p
                                id="handbook-follow-up-error"
                                role="alert"
                                className="text-sm leading-5 text-destructive"
                            >
                                {error}
                            </p>
                            {restoreUrl && (
                                <Link href={restoreUrl} className={cn(inlineLinkClass, 'text-sm leading-5')}>
                                    Restore in Archive
                                </Link>
                            )}
                        </div>
                    )}
                </div>
                <Button
                    type="submit"
                    variant="outline"
                    disabled={disabled}
                    aria-label="Generate chapter for follow-up objective"
                    aria-describedby={error ? 'handbook-follow-up-error' : undefined}
                >
                    {loading ? <Loader2 className="animate-spin" aria-hidden="true" /> : null}
                    Generate chapter
                </Button>
            </form>
        </>
    );
}

export default function Handbook({
    topicId,
    outline,
    chapters,
    chapter,
    aiConfigured,
    filters,
    resources,
    topicPath,
    topicName,
}: HandbookProps) {
    const [followUp, setFollowUp] = useState('');
    const [pending, setPending] = useState<{ kind: ChapterKind; targetKey: string; objective?: string } | null>(null);
    const [status, setStatus] = useState('');
    const [actionError, setActionError] = useState<{ targetKey: string; message: string; restoreUrl?: string } | null>(
        null,
    );
    const solutionRef = useRef<HTMLDetailsElement>(null);
    const inFlight = useRef(false);

    const parsedOutline = parseOutline(outline);
    const parsedChapter = parseChapter(chapter);
    const lessonChapters = safeChapters(chapters).filter((item) => item.kind === 'lesson');
    const curatedResources = safeResources(resources);
    const activeFilters: Partial<KnowledgeFilters> = filters ?? {};
    const basePath = topicPath ?? `/admin/knowledge-vault/topics/${topicId}`;
    const chapterHref = (id: number) => `${knowledgeHref(basePath, activeFilters, { chapter: id })}#handbook`;
    const outlineHref = `${knowledgeHref(basePath, activeFilters)}#handbook`;

    const outlineReadyObjectives =
        parsedOutline.kind === 'ok' && parsedOutline.state === 'ready' ? parsedOutline.objectives : [];
    const referencedChapterIds = new Set(
        outlineReadyObjectives
            .map((objective) => objective.chapter_id)
            .filter((id): id is number => typeof id === 'number'),
    );
    const standaloneChapters = lessonChapters
        .filter((item) => item.state !== 'ready' || !referencedChapterIds.has(item.id))
        .sort((left, right) => Number(right.state === 'ready') - Number(left.state === 'ready'));
    const chapterIsOk = parsedChapter.kind === 'ok';
    const currentChapter = chapterIsOk ? parsedChapter.chapter : null;
    const currentChapterId = currentChapter?.id ?? null;
    const busy = pending !== null;
    const controlsDisabled = busy || !aiConfigured;

    useEffect(() => {
        if (typeof window === 'undefined') {
            return;
        }
        const details = solutionRef.current;
        if (!details) {
            return;
        }
        if (currentChapterId !== null && window.location.hash === '#handbook-solution') {
            details.open = true;
            const frame = window.requestAnimationFrame(() => {
                details.scrollIntoView({ block: 'start' });
                details.focus({ preventScroll: true });
            });
            return () => window.cancelAnimationFrame(frame);
        }
        details.open = false;
    }, [currentChapterId]);

    useEffect(() => {
        if (typeof window === 'undefined') {
            return;
        }
        let frame: number | null = null;
        function handleHashChange() {
            const details = solutionRef.current;
            if (!details || currentChapterId === null || window.location.hash !== '#handbook-solution') {
                return;
            }
            details.open = true;
            if (frame !== null) {
                window.cancelAnimationFrame(frame);
            }
            frame = window.requestAnimationFrame(() => {
                frame = null;
                details.scrollIntoView({ block: 'start' });
                details.focus({ preventScroll: true });
            });
        }
        window.addEventListener('hashchange', handleHashChange);
        return () => {
            window.removeEventListener('hashchange', handleHashChange);
            if (frame !== null) {
                window.cancelAnimationFrame(frame);
            }
        };
    }, [currentChapterId]);

    const chapterPosition =
        chapterIsOk && outlineReadyObjectives.length > 0
            ? outlineReadyObjectives.findIndex(
                  (objective) =>
                      objective.chapter_id === currentChapter?.id ||
                      (currentChapter !== null &&
                          normalizeObjective(objective.objective) === normalizeObjective(currentChapter.objective)),
              )
            : -1;

    async function postChapter(kind: ChapterKind, objective?: string): Promise<GenerationResult> {
        try {
            const response = await fetch(`/admin/knowledge-vault/topics/${topicId}/chapters`, {
                method: 'POST',
                headers: {
                    Accept: 'application/json',
                    'Content-Type': 'application/json',
                    'X-XSRF-TOKEN': xsrfToken(),
                },
                body: JSON.stringify(kind === 'outline' ? { kind } : { kind, objective }),
            });
            const payload = (await response.json().catch(() => null)) as Record<string, unknown> | null;

            if (response.ok) {
                if (payload && isChapterId(payload.id)) {
                    return { type: 'ok', id: payload.id };
                }
                return { type: 'failed', message: 'The chapter could not be generated. Try again.' };
            }
            if (response.status === 409) {
                const archived = archivedGenerationConflict(response.status, payload);
                if (archived) {
                    return { type: 'archived', ...archived };
                }
                return {
                    type: 'busy',
                    message:
                        payload && typeof payload.message === 'string'
                            ? payload.message
                            : 'This chapter is already being generated. Refresh and try again.',
                };
            }
            if (response.status === 503) {
                return {
                    type: 'unavailable',
                    message:
                        payload && typeof payload.message === 'string'
                            ? payload.message
                            : 'AI generation is unavailable. Configure an AI provider and try again.',
                };
            }
            if (response.status === 502) {
                return {
                    type: 'failed',
                    message:
                        payload && typeof payload.message === 'string'
                            ? payload.message
                            : 'The chapter could not be generated. Try again.',
                };
            }
            if (response.status === 422) {
                const errors = payload && isRecord(payload.errors) ? payload.errors : {};
                return {
                    type: 'validation',
                    message: errorText(
                        errors,
                        ['objective', 'kind'],
                        'Enter a learning objective of up to 160 characters and try again.',
                    ),
                };
            }
            return {
                type: 'error',
                message: `The chapter could not be generated (${response.status}). Try again.`,
            };
        } catch {
            return {
                type: 'error',
                message: 'Could not reach the server. Check your connection and try again.',
            };
        }
    }

    async function generate(kind: ChapterKind, targetKey: string, objective?: string) {
        if (!aiConfigured || inFlight.current) {
            return;
        }

        inFlight.current = true;
        setPending({ kind, targetKey, objective });
        setActionError(null);
        if (kind === 'outline') {
            setStatus('Generating outline…');
        } else {
            setStatus(`Generating chapter for “${objective ?? ''}”…`);
        }

        const result = await postChapter(kind, objective);

        if (result.type === 'ok') {
            inFlight.current = false;
            if (kind === 'outline') {
                setStatus('Outline ready. Opening the handbook…');
                setPending(null);
                router.visit(outlineHref);
            } else {
                setStatus('Chapter ready. Opening the chapter…');
                setPending(null);
                router.visit(chapterHref(result.id));
            }
            return;
        }

        if (result.type === 'archived') {
            inFlight.current = false;
            setPending(null);
            setStatus('');
            setActionError({ targetKey, message: result.message, restoreUrl: result.restoreUrl });
            return;
        }

        if (result.type === 'busy') {
            setActionError({ targetKey, message: result.message });
            setStatus('Refreshing this topic…');
            router.reload(
                busyReloadOptions(() => {
                    inFlight.current = false;
                    setPending(null);
                    setActionError(null);
                    setStatus('');
                }),
            );
            return;
        }

        inFlight.current = false;
        setPending(null);
        setStatus('');
        setActionError({ targetKey, message: result.message });
    }

    function submitFollowUp(event: FormEvent<HTMLFormElement>) {
        event.preventDefault();
        const validationError = validateFollowUpObjective(followUp);
        if (validationError) {
            setStatus('');
            setActionError({ targetKey: 'follow-up', message: validationError });
            return;
        }
        void generate('lesson', 'follow-up', followUp.trim());
    }

    function changeFollowUp(value: string) {
        setFollowUp(value);
        if (actionError?.targetKey === 'follow-up') {
            setActionError(null);
        }
    }

    const loading = (active: boolean) => (active ? <Loader2 className="animate-spin" aria-hidden="true" /> : null);
    const loadingTarget = (targetKey: string) => loading(pending?.targetKey === targetKey);
    const errorFor = (targetKey: string) => (actionError?.targetKey === targetKey ? actionError : null);
    const outlineFailure = errorFor('outline');
    const followUpFailure = errorFor('follow-up');
    const outlineError = outlineFailure?.message ?? null;
    const followUpError = followUpFailure?.message ?? null;

    const currentChapterInOutline = chapterIsOk && chapterPosition >= 0;
    const previousObjective = currentChapterInOutline ? outlineReadyObjectives[chapterPosition - 1] : undefined;
    const previousIndex = chapterPosition - 1;
    const nextObjective = currentChapterInOutline ? outlineReadyObjectives[chapterPosition + 1] : undefined;
    const nextIndex = chapterPosition + 1;

    const relatedObjectives =
        chapterIsOk && parsedOutline.kind === 'ok' && parsedOutline.state === 'ready'
            ? parsedOutline.objectives
                  .map((objective, index) => ({ ...objective, index }))
                  .filter(
                      (objective) =>
                          objective.chapter_id !== currentChapter?.id &&
                          normalizeObjective(objective.objective) !==
                              normalizeObjective(currentChapter?.objective ?? ''),
                  )
            : [];

    return (
        <div className="handbook mt-4 min-w-0">
            {!aiConfigured && (
                <p role="status" className="handbook-callout rounded-lg border px-4 py-3 text-sm leading-5">
                    AI generation is unavailable. Configure an AI provider to generate an outline or chapter. Saved
                    outlines and chapters remain readable.
                </p>
            )}

            <p
                role="status"
                aria-live="polite"
                aria-atomic="true"
                className={cn(
                    status ? 'handbook-callout mt-3 rounded-md border px-3 py-2 text-sm leading-5' : 'sr-only',
                )}
            >
                {status}
            </p>
            <p className="mt-3 text-sm leading-5 text-muted-foreground">
                <Link href={chapterEditorHref({ topicId })} className={cn(inlineLinkClass, 'text-sm leading-5')}>
                    Write chapter
                </Link>{' '}
                without an AI provider, or use the explicit generation controls below.
            </p>

            {standaloneChapters.length > 0 && (
                <section aria-labelledby="handbook-saved-chapters-heading" className="mt-6">
                    <h3 id="handbook-saved-chapters-heading" className="text-xl leading-7 font-semibold tracking-tight">
                        Saved chapters and follow-ups
                    </h3>
                    <ul className="mt-3 space-y-2">
                        {standaloneChapters.map((item) => {
                            const targetKey = `chapter-retry:${item.id}`;
                            const errorId = `handbook-chapter-${item.id}-error`;
                            const itemFailure = errorFor(targetKey);
                            const itemError = itemFailure?.message ?? null;
                            return (
                                <li
                                    key={item.id}
                                    className="flex min-w-0 flex-wrap items-baseline justify-between gap-x-3 gap-y-1 border-b border-border/50 pb-2 text-base leading-7"
                                >
                                    <span className="min-w-0 font-medium break-words">{chapterDisplayTitle(item)}</span>
                                    {item.state === 'ready' ? (
                                        <Link
                                            href={chapterHref(item.id)}
                                            aria-current={
                                                chapterIsOk && currentChapter?.id === item.id ? 'page' : undefined
                                            }
                                            className={cn(inlineLinkClass, 'text-sm leading-5')}
                                        >
                                            Open chapter
                                        </Link>
                                    ) : item.state === 'pending' ? (
                                        <span className="text-sm leading-5 text-muted-foreground">
                                            Generating chapter…
                                        </span>
                                    ) : item.state === 'retryable' || item.state === 'failed' ? (
                                        <span className="flex flex-wrap items-center gap-2 text-sm leading-5">
                                            <span className="text-muted-foreground">
                                                {item.state === 'retryable'
                                                    ? 'The previous attempt expired.'
                                                    : 'Generation failed.'}
                                            </span>
                                            <Button
                                                type="button"
                                                variant="outline"
                                                size="sm"
                                                disabled={controlsDisabled || !item.objective}
                                                aria-label={`Retry chapter: ${item.objective ?? 'Untitled'}`}
                                                aria-describedby={itemError ? errorId : undefined}
                                                onClick={() => void generate('lesson', targetKey, item.objective ?? '')}
                                            >
                                                {loadingTarget(targetKey)}
                                                Retry
                                            </Button>
                                        </span>
                                    ) : null}
                                    <ActionError
                                        id={errorId}
                                        message={itemError}
                                        restoreUrl={itemFailure?.restoreUrl}
                                        className="w-full"
                                    />
                                </li>
                            );
                        })}
                    </ul>
                </section>
            )}

            <section
                aria-labelledby="handbook-outline-heading"
                className="mt-6 border-t border-border/70 pt-6 first:mt-4"
            >
                <h3 id="handbook-outline-heading" className="text-xl leading-7 font-semibold tracking-tight">
                    Learning outline
                </h3>

                {parsedOutline.kind === 'malformed' ? (
                    <p role="status" className="mt-3 text-base leading-7 text-muted-foreground">
                        This saved outline is unavailable.
                    </p>
                ) : parsedOutline.kind === 'none' ? (
                    <>
                        <p className="mt-2 text-base leading-7 text-muted-foreground">
                            No outline is saved for this topic yet. An outline lists ordered learning objectives to work
                            through.
                        </p>
                        <div className="mt-4">
                            <Button
                                type="button"
                                variant="outline"
                                disabled={controlsDisabled}
                                aria-describedby={outlineError ? 'handbook-outline-error' : undefined}
                                onClick={() => void generate('outline', 'outline')}
                            >
                                {loadingTarget('outline')}
                                Generate outline
                            </Button>
                        </div>
                        <ActionError
                            id="handbook-outline-error"
                            message={outlineError}
                            restoreUrl={outlineFailure?.restoreUrl}
                            className="mt-2"
                        />
                    </>
                ) : parsedOutline.state === 'pending' ? (
                    <p role="status" className="mt-3 flex items-center gap-2 text-base leading-7 text-muted-foreground">
                        <Loader2 className="size-4 animate-spin" aria-hidden="true" />
                        An outline is being generated. Refresh to check for completion.
                    </p>
                ) : parsedOutline.state === 'failed' || parsedOutline.state === 'retryable' ? (
                    <>
                        <p role="status" className="mt-3 text-base leading-7 text-muted-foreground">
                            {parsedOutline.state === 'retryable'
                                ? 'The previous outline attempt expired. Retry to try again.'
                                : 'The outline could not be generated. Retry to try again.'}
                        </p>
                        <div className="mt-4">
                            <Button
                                type="button"
                                variant="outline"
                                disabled={controlsDisabled}
                                aria-label="Retry outline"
                                aria-describedby={outlineError ? 'handbook-outline-error' : undefined}
                                onClick={() => void generate('outline', 'outline')}
                            >
                                {loadingTarget('outline')}
                                Retry
                            </Button>
                        </div>
                        <ActionError
                            id="handbook-outline-error"
                            message={outlineError}
                            restoreUrl={outlineFailure?.restoreUrl}
                            className="mt-2"
                        />
                    </>
                ) : (
                    <>
                        <p className="mt-2 text-sm leading-5 text-muted-foreground">
                            AI-generated outline
                            {parsedOutline.model && (
                                <>
                                    {' '}
                                    · Model <span className="font-medium">{parsedOutline.model}</span>
                                </>
                            )}
                            {parsedOutline.generated_at && (
                                <>
                                    {' '}
                                    ·{' '}
                                    <time dateTime={parsedOutline.generated_at} title={parsedOutline.generated_at}>
                                        {formatKnowledgeDate(parsedOutline.generated_at)}
                                    </time>
                                </>
                            )}
                        </p>
                        {parsedOutline.objectives.length > 0 ? (
                            <ol className="mt-4 space-y-3">
                                {parsedOutline.objectives.map((objective, index) => {
                                    const targetKey = `outline-lesson:${index}`;
                                    const errorId = `${objectiveAnchorId(index)}-error`;
                                    const rowFailure = errorFor(targetKey);
                                    const rowError = rowFailure?.message ?? null;
                                    return (
                                        <li
                                            key={`${index}-${objective.objective}`}
                                            id={objectiveAnchorId(index)}
                                            className="flex min-w-0 scroll-mt-6 flex-wrap items-center justify-between gap-x-4 gap-y-2 border-b border-border/50 pb-3"
                                        >
                                            <span className="min-w-0 text-base leading-7 font-medium break-words">
                                                {objective.objective}
                                            </span>
                                            {objective.chapter_id !== null ? (
                                                <Link
                                                    href={chapterHref(objective.chapter_id)}
                                                    aria-label={`Open chapter: ${objective.objective}`}
                                                    aria-current={
                                                        chapterIsOk && currentChapter?.id === objective.chapter_id
                                                            ? 'page'
                                                            : undefined
                                                    }
                                                    className={cn(inlineLinkClass, 'text-sm leading-5')}
                                                >
                                                    Open chapter
                                                </Link>
                                            ) : (
                                                <>
                                                    <span className="flex flex-wrap items-center gap-2">
                                                        <Link
                                                            href={chapterEditorHref({
                                                                topicId,
                                                                objective: objective.objective,
                                                            })}
                                                            aria-label={`Write chapter: ${objective.objective}`}
                                                            className={cn(inlineLinkClass, 'text-sm leading-5')}
                                                        >
                                                            Write chapter
                                                        </Link>
                                                        <Button
                                                            type="button"
                                                            variant="outline"
                                                            size="sm"
                                                            disabled={controlsDisabled}
                                                            aria-label={`Generate chapter: ${objective.objective}`}
                                                            aria-describedby={rowError ? errorId : undefined}
                                                            onClick={() =>
                                                                void generate('lesson', targetKey, objective.objective)
                                                            }
                                                        >
                                                            {loadingTarget(targetKey)}
                                                            Generate chapter
                                                        </Button>
                                                    </span>
                                                    <ActionError
                                                        id={errorId}
                                                        message={rowError}
                                                        restoreUrl={rowFailure?.restoreUrl}
                                                        className="w-full"
                                                    />
                                                </>
                                            )}
                                        </li>
                                    );
                                })}
                            </ol>
                        ) : (
                            <p className="mt-3 text-base leading-7 text-muted-foreground">
                                This saved outline has no objectives.
                            </p>
                        )}
                        <div className="mt-4 flex flex-wrap items-center gap-3">
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                disabled={controlsDisabled}
                                aria-describedby={outlineError ? 'handbook-outline-error' : undefined}
                                onClick={() => void generate('outline', 'outline')}
                            >
                                {loadingTarget('outline')}
                                Generate outline
                            </Button>
                            <span className="text-sm leading-5 text-muted-foreground">
                                An existing saved outline is reused.
                            </span>
                        </div>
                        <ActionError
                            id="handbook-outline-error"
                            message={outlineError}
                            restoreUrl={outlineFailure?.restoreUrl}
                            className="mt-2"
                        />
                    </>
                )}
            </section>

            {parsedChapter.kind === 'malformed' && (
                <p role="status" className="handbook-callout mt-6 rounded-lg border px-4 py-3 text-base leading-7">
                    This saved chapter is unavailable. Refresh the topic or generate it again.
                </p>
            )}

            {chapterIsOk && currentChapter && (
                <article
                    aria-labelledby="handbook-chapter-heading"
                    className="handbook-prose mt-8 min-w-0 border-t border-border/70 pt-6"
                >
                    <header>
                        <p className="text-sm leading-5 font-medium text-vault-link">Chapter</p>
                        <h3
                            id="handbook-chapter-heading"
                            className="mt-1 scroll-mt-6 text-2xl leading-8 font-semibold tracking-tight break-words"
                        >
                            {currentChapter.title}
                        </h3>
                        <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-sm leading-5 text-muted-foreground">
                            <p>
                                {currentChapter.authorship === 'manual' ? (
                                    'Manually authored'
                                ) : (
                                    <>
                                        {currentChapter.authorship === 'edited_generated'
                                            ? 'AI-generated with manual edits'
                                            : 'AI-generated lesson'}
                                        {currentChapter.model && (
                                            <>
                                                {' '}
                                                · Model <span className="font-medium">{currentChapter.model}</span>
                                            </>
                                        )}
                                        {currentChapter.generated_at && (
                                            <>
                                                {' '}
                                                ·{' '}
                                                <time
                                                    dateTime={currentChapter.generated_at}
                                                    title={currentChapter.generated_at}
                                                >
                                                    {formatKnowledgeDate(currentChapter.generated_at)}
                                                </time>
                                            </>
                                        )}
                                        {currentChapter.edited_at && (
                                            <>
                                                {' '}
                                                · Edited{' '}
                                                <time
                                                    dateTime={currentChapter.edited_at}
                                                    title={currentChapter.edited_at}
                                                >
                                                    {formatKnowledgeDate(currentChapter.edited_at)}
                                                </time>
                                            </>
                                        )}
                                    </>
                                )}
                            </p>
                            <Link
                                href={chapterEditorHref({ chapterId: currentChapter.id })}
                                className={cn(inlineLinkClass, 'text-sm leading-5')}
                            >
                                Edit chapter
                            </Link>
                        </div>
                    </header>

                    <nav aria-label="In this chapter" className="mt-4 border-y border-border/70 py-3 text-sm leading-5">
                        <p className="font-semibold text-foreground">In this chapter</p>
                        <ul className="mt-2 flex flex-wrap gap-x-4 gap-y-1">
                            <li>
                                <a href="#handbook-explanation-heading" className={inlineLinkClass}>
                                    Explanation
                                </a>
                            </li>
                            <li>
                                <a href="#handbook-examples-heading" className={inlineLinkClass}>
                                    Worked examples
                                </a>
                            </li>
                            <li>
                                <a href="#handbook-exercise-heading" className={inlineLinkClass}>
                                    Practice exercise
                                </a>
                            </li>
                            <li>
                                <a href="#handbook-solution" className={inlineLinkClass}>
                                    Solution
                                </a>
                            </li>
                        </ul>
                    </nav>

                    <section aria-labelledby="handbook-explanation-heading" className="mt-6">
                        <h4
                            id="handbook-explanation-heading"
                            className="scroll-mt-6 text-xl leading-7 font-semibold tracking-tight"
                        >
                            Explanation
                        </h4>
                        <div className="mt-3">
                            <Paragraphs text={currentChapter.explanation} idPrefix="handbook-explanation" />
                        </div>
                    </section>

                    <section aria-labelledby="handbook-examples-heading" className="mt-8">
                        <h4
                            id="handbook-examples-heading"
                            className="scroll-mt-6 text-xl leading-7 font-semibold tracking-tight"
                        >
                            Worked examples
                        </h4>
                        {currentChapter.examples.length > 0 ? (
                            <ol className="mt-4 space-y-6">
                                {currentChapter.examples.map((example, index) => (
                                    <li key={`handbook-example-${index + 1}`}>
                                        <figure className="rounded-lg border border-border bg-card/60 p-4">
                                            <figcaption className="text-sm leading-5 font-semibold">
                                                Example {index + 1}
                                            </figcaption>
                                            <div className="mt-2">
                                                <Paragraphs
                                                    text={example.explanation}
                                                    idPrefix={`handbook-example-${index + 1}`}
                                                />
                                            </div>
                                            {example.code !== null && (
                                                <div className="handbook-code mt-3 min-w-0">
                                                    <pre
                                                        aria-label={`Example ${index + 1} code`}
                                                        tabIndex={0}
                                                        className="mt-1"
                                                    >
                                                        <code>{example.code}</code>
                                                    </pre>
                                                </div>
                                            )}
                                        </figure>
                                    </li>
                                ))}
                            </ol>
                        ) : (
                            <p className="mt-3 text-base leading-7 text-muted-foreground">
                                No worked examples are saved for this chapter.
                            </p>
                        )}
                    </section>

                    <section aria-labelledby="handbook-exercise-heading" className="mt-8">
                        <h4
                            id="handbook-exercise-heading"
                            className="scroll-mt-6 text-xl leading-7 font-semibold tracking-tight"
                        >
                            Practice exercise
                        </h4>
                        <div className="mt-3">
                            <Paragraphs text={currentChapter.exercise} idPrefix="handbook-exercise" />
                        </div>
                        <details
                            ref={solutionRef}
                            id="handbook-solution"
                            tabIndex={-1}
                            className="handbook-solution mt-4 scroll-mt-6"
                        >
                            <summary>Show solution</summary>
                            <div className="mt-3">
                                <Paragraphs text={currentChapter.solution} idPrefix="handbook-solution" />
                            </div>
                        </details>
                    </section>

                    {currentChapterInOutline && (previousObjective || nextObjective) && (
                        <nav
                            aria-label="Chapter navigation"
                            className="mt-8 flex flex-col gap-2 border-t border-border/70 pt-4 text-sm leading-5 sm:flex-row sm:justify-between"
                        >
                            {previousObjective ? (
                                previousObjective.chapter_id !== null ? (
                                    <Link href={chapterHref(previousObjective.chapter_id)} className={inlineLinkClass}>
                                        Previous: {previousObjective.objective}
                                    </Link>
                                ) : (
                                    <a href={`#${objectiveAnchorId(previousIndex)}`} className={inlineLinkClass}>
                                        Previous: {previousObjective.objective} (not written yet)
                                    </a>
                                )
                            ) : (
                                <span />
                            )}
                            {nextObjective ? (
                                nextObjective.chapter_id !== null ? (
                                    <Link href={chapterHref(nextObjective.chapter_id)} className={inlineLinkClass}>
                                        Next: {nextObjective.objective}
                                    </Link>
                                ) : (
                                    <a href={`#${objectiveAnchorId(nextIndex)}`} className={inlineLinkClass}>
                                        Next: {nextObjective.objective} (not written yet)
                                    </a>
                                )
                            ) : (
                                <span />
                            )}
                        </nav>
                    )}

                    <section aria-labelledby="handbook-related-heading" className="mt-8 border-t border-border/70 pt-6">
                        <h4
                            id="handbook-related-heading"
                            className="scroll-mt-6 text-xl leading-7 font-semibold tracking-tight"
                        >
                            Related links
                        </h4>
                        {relatedObjectives.length > 0 && (
                            <>
                                <h5 className="mt-3 text-sm leading-5 font-semibold">Related objectives</h5>
                                <ul className="mt-2 space-y-1 text-sm leading-5">
                                    {relatedObjectives.map((objective) => (
                                        <li key={`${objective.index}-${objective.objective}`} className="break-words">
                                            {objective.chapter_id !== null ? (
                                                <Link
                                                    href={chapterHref(objective.chapter_id)}
                                                    className={inlineLinkClass}
                                                >
                                                    {objective.objective}
                                                </Link>
                                            ) : (
                                                <a
                                                    href={`#${objectiveAnchorId(objective.index)}`}
                                                    className={inlineLinkClass}
                                                >
                                                    {objective.objective}
                                                </a>
                                            )}
                                        </li>
                                    ))}
                                </ul>
                            </>
                        )}
                        <h5 className="mt-4 text-sm leading-5 font-semibold">Curated resources</h5>
                        {curatedResources.length > 0 ? (
                            <ul className="mt-2 space-y-2 text-sm leading-5">
                                {curatedResources.map((resource) => (
                                    <li key={`${resource.id}-${resource.url}`} className="break-words">
                                        {isHttps(resource.url) ? (
                                            <a
                                                href={resource.url}
                                                target="_blank"
                                                rel="noreferrer"
                                                className={inlineLinkClass}
                                            >
                                                {resource.title}
                                                <span className="sr-only"> (opens in a new tab)</span>
                                            </a>
                                        ) : (
                                            <span className="font-medium">{resource.title}</span>
                                        )}
                                        <span className="ml-2 text-muted-foreground">{resource.kind}</span>
                                    </li>
                                ))}
                            </ul>
                        ) : (
                            <p className="mt-2 text-sm leading-5 text-muted-foreground">
                                No curated resources for this subject yet.
                            </p>
                        )}
                    </section>
                </article>
            )}

            <section aria-labelledby="handbook-follow-up-heading" className="mt-8 border-t border-border/70 pt-6">
                <h3 id="handbook-follow-up-heading" className="text-xl leading-7 font-semibold tracking-tight">
                    Follow-up chapter
                </h3>
                <FollowUpForm
                    context={
                        chapterIsOk && currentChapter
                            ? `Go deeper after “${currentChapter.objective}”. This follow-up is related to that objective.`
                            : `Start a focused chapter with a specific objective for ${topicName ?? 'this topic'}.`
                    }
                    value={followUp}
                    error={followUpError}
                    restoreUrl={followUpFailure?.restoreUrl}
                    disabled={controlsDisabled}
                    loading={pending?.targetKey === 'follow-up'}
                    onChange={changeFollowUp}
                    onSubmit={submitFollowUp}
                    onInvalid={() => {
                        setStatus('');
                        setActionError({ targetKey: 'follow-up', message: 'Enter a learning objective.' });
                    }}
                />
            </section>
        </div>
    );
}

export type { HandbookProps } from './types';
