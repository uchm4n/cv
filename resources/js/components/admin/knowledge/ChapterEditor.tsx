import { Link, useForm } from '@inertiajs/react';
import { Loader2 } from 'lucide-react';
import type { FormEvent } from 'react';
import { useEffect } from 'react';

import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Textarea } from '@/components/ui/textarea';
import { cn } from '@/lib/utils';
import type { ChapterView, SettingsSubjectTarget } from '@/types';

import { withServerRevision } from './formSync';
import { chapterSourceLabel } from './types';

const selectClass =
    'flex h-9 w-full rounded-md border border-input bg-background px-3 py-1 text-sm shadow-sm transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50';

export interface ChapterFormExample {
    explanation: string;
    code: string;
}

export interface ChapterFormData {
    topic_id: string;
    title: string;
    objective: string;
    revision: number;
    vault_lesson: {
        explanation: string;
        examples: ChapterFormExample[];
        exercise: string;
        solution: string;
    };
}

export interface LessonPayload {
    topic_id: number;
    title: string;
    objective?: string;
    revision?: number;
    vault_lesson: {
        explanation: string;
        examples: { explanation: string; code?: string }[];
        exercise: string;
        solution: string;
    };
}

export function buildLessonPayload(data: ChapterFormData, chapterId?: number): LessonPayload {
    const objective = data.objective.trim();
    const payload: LessonPayload = {
        topic_id: Number(data.topic_id),
        title: data.title,
        vault_lesson: {
            explanation: data.vault_lesson.explanation,
            examples: data.vault_lesson.examples.map((example) => {
                const item: { explanation: string; code?: string } = { explanation: example.explanation };
                if (example.code.trim() !== '') {
                    item.code = example.code;
                }
                return item;
            }),
            exercise: data.vault_lesson.exercise,
            solution: data.vault_lesson.solution,
        },
    };
    if (chapterId !== undefined) {
        payload.objective = objective;
        payload.revision = data.revision;
    } else if (objective !== '') {
        payload.objective = objective;
    }
    return payload;
}

function messageFor(errors: Record<string, unknown> | undefined, ...fields: string[]): string | null {
    if (!errors) {
        return null;
    }
    for (const field of fields) {
        const value = errors[field];
        if (typeof value === 'string' && value) {
            return value;
        }
        if (Array.isArray(value) && value.length > 0) {
            return value.map(String).join(' ');
        }
    }
    return null;
}

function FieldError({ message, id }: { message: string | null; id: string }) {
    if (!message) {
        return null;
    }
    return (
        <p id={id} role="alert" className="text-sm leading-5 text-destructive">
            {message}
        </p>
    );
}

interface ChapterEditorProps {
    selectedSubject: SettingsSubjectTarget | null;
    subjects: SettingsSubjectTarget[];
    initialObjective?: string | null;
    chapter?: ChapterView | null;
    errors?: Record<string, unknown>;
    processing?: boolean;
}

export function ChapterEditor({
    selectedSubject,
    subjects,
    initialObjective,
    chapter = null,
    errors: errorsOverride,
    processing: processingOverride,
}: ChapterEditorProps) {
    const defaultSubjectId = String(selectedSubject?.id ?? subjects[0]?.id ?? '');
    const examples =
        chapter && chapter.content.examples.length > 0
            ? chapter.content.examples.map((example) => ({
                  explanation: example.explanation,
                  code: example.code ?? '',
              }))
            : [{ explanation: '', code: '' }];
    const form = useForm<ChapterFormData>({
        topic_id: defaultSubjectId,
        title: chapter?.title ?? initialObjective ?? '',
        objective: chapter?.objective ?? initialObjective ?? '',
        revision: chapter?.revision ?? 0,
        vault_lesson: {
            explanation: chapter?.content.explanation ?? '',
            examples,
            exercise: chapter?.content.exercise ?? '',
            solution: chapter?.content.solution ?? '',
        },
    });
    const chapterRevision = chapter?.revision;
    useEffect(() => {
        if (chapterRevision === undefined) {
            return;
        }
        const next = withServerRevision(form.data, chapterRevision);
        if (next !== form.data) {
            form.setData(next);
        }
    }, [form, chapterRevision]);
    const errors = errorsOverride ?? (form.errors as Record<string, unknown>);
    const busy = processingOverride ?? form.processing;
    const editing = chapter !== null;
    const titleError = messageFor(errors, 'title');
    const objectiveError = messageFor(errors, 'objective');
    const topicError = messageFor(errors, 'topic_id');
    const revisionError = messageFor(errors, 'revision');
    const explanationError = messageFor(errors, 'vault_lesson.explanation');
    const examplesError = messageFor(errors, 'vault_lesson.examples');
    const exerciseError = messageFor(errors, 'vault_lesson.exercise');
    const solutionError = messageFor(errors, 'vault_lesson.solution');
    const lessonError = messageFor(errors, 'vault_lesson');
    const topicId = form.data.topic_id;
    const topicHref = topicId ? `/admin/knowledge-vault/topics/${topicId}#handbook` : null;

    function updateLesson(update: Partial<ChapterFormData['vault_lesson']>) {
        form.setData('vault_lesson', { ...form.data.vault_lesson, ...update });
    }

    function updateExample(index: number, field: keyof ChapterFormExample, value: string) {
        updateLesson({
            examples: form.data.vault_lesson.examples.map((example, position) =>
                position === index ? { ...example, [field]: value } : example,
            ),
        });
    }

    function addExample() {
        if (busy || form.data.vault_lesson.examples.length >= 3) {
            return;
        }
        updateLesson({
            examples: [...form.data.vault_lesson.examples, { explanation: '', code: '' }],
        });
    }

    function removeExample(index: number) {
        if (busy || form.data.vault_lesson.examples.length <= 1) {
            return;
        }
        updateLesson({
            examples: form.data.vault_lesson.examples.filter((_, position) => position !== index),
        });
    }

    function submit(event: FormEvent<HTMLFormElement>) {
        event.preventDefault();
        if (busy) {
            return;
        }
        const payload = buildLessonPayload(form.data, chapter?.id);
        form.transform(() => payload);
        if (chapter) {
            form.patch(`/admin/knowledge-vault/lessons/${chapter.id}`, { preserveScroll: true });
        } else {
            form.post('/admin/knowledge-vault/lessons', { preserveScroll: true });
        }
    }

    return (
        <form
            id="chapter-editor"
            onSubmit={submit}
            className="scroll-mt-6 rounded-lg border border-border bg-card/50 p-4"
        >
            <h2 id="chapter-editor-heading" className="scroll-mt-6 text-lg leading-7 font-semibold">
                {editing ? 'Edit chapter' : 'Write chapter'}
            </h2>
            <p className="mt-1 text-sm leading-5 text-muted-foreground">
                Writing and editing save without calling the AI provider.
                {topicHref && (
                    <>
                        {' '}
                        Request or retry generation from the subject&rsquo;s{' '}
                        <Link
                            href={topicHref}
                            className="font-medium text-vault-link underline decoration-vault-rule/70 underline-offset-4"
                        >
                            generation controls
                        </Link>
                        .
                    </>
                )}
            </p>
            {chapter && (
                <p className="mt-1 text-sm leading-5 text-muted-foreground">
                    Source:{' '}
                    <span className="font-medium text-foreground">{chapterSourceLabel(chapter.authorship)}</span>
                </p>
            )}
            <div className="mt-3 grid gap-3 sm:grid-cols-2">
                <div className="space-y-1.5">
                    <label htmlFor="chapter-subject" className="text-sm leading-5 font-medium">
                        Subject
                    </label>
                    <select
                        id="chapter-subject"
                        value={form.data.topic_id}
                        onChange={(event) => form.setData('topic_id', event.target.value)}
                        disabled={busy}
                        required
                        aria-invalid={topicError ? true : undefined}
                        aria-describedby={topicError ? 'chapter-subject-error' : 'chapter-subject-hint'}
                        className={cn(selectClass)}
                    >
                        {!selectedSubject && !subjects.some((subject) => String(subject.id) === form.data.topic_id) && (
                            <option value="">Choose a subject…</option>
                        )}
                        {subjects.map((subject) => (
                            <option key={subject.id} value={subject.id}>
                                {subject.name}
                            </option>
                        ))}
                    </select>
                    <p id="chapter-subject-hint" className="text-xs leading-5 text-muted-foreground">
                        Choose another active subject to move the lesson.
                    </p>
                    <FieldError message={topicError} id="chapter-subject-error" />
                </div>
                <div className="space-y-1.5">
                    <label htmlFor="chapter-title" className="text-sm leading-5 font-medium">
                        Title
                    </label>
                    <Input
                        id="chapter-title"
                        value={form.data.title}
                        onChange={(event) => form.setData('title', event.target.value)}
                        required
                        disabled={busy}
                        aria-invalid={titleError ? true : undefined}
                        aria-describedby={titleError ? 'chapter-title-error' : undefined}
                    />
                    <FieldError message={titleError} id="chapter-title-error" />
                </div>
            </div>
            <div className="mt-3 space-y-1.5">
                <label htmlFor="chapter-objective" className="text-sm leading-5 font-medium">
                    Learning objective
                </label>
                <Input
                    id="chapter-objective"
                    value={form.data.objective}
                    onChange={(event) => form.setData('objective', event.target.value)}
                    readOnly={editing}
                    disabled={busy}
                    aria-readonly={editing ? true : undefined}
                    placeholder={editing ? undefined : 'Optional. Defaults to the title.'}
                    aria-invalid={objectiveError ? true : undefined}
                    aria-describedby={
                        objectiveError ? 'chapter-objective-hint chapter-objective-error' : 'chapter-objective-hint'
                    }
                />
                <p id="chapter-objective-hint" className="text-xs leading-5 text-muted-foreground">
                    {editing
                        ? 'The learning objective cannot change. Rename the title or move the lesson instead.'
                        : 'A new standalone lesson defaults its objective to the title. Keep up to 160 characters.'}
                </p>
                <FieldError message={objectiveError} id="chapter-objective-error" />
            </div>
            <div className="mt-3 space-y-1.5">
                <label htmlFor="chapter-explanation" className="text-sm leading-5 font-medium">
                    Explanation
                </label>
                <Textarea
                    id="chapter-explanation"
                    rows={6}
                    value={form.data.vault_lesson.explanation}
                    onChange={(event) => updateLesson({ explanation: event.target.value })}
                    required
                    disabled={busy}
                    aria-invalid={explanationError ? true : undefined}
                    aria-describedby={explanationError ? 'chapter-explanation-error' : undefined}
                />
                <FieldError message={explanationError} id="chapter-explanation-error" />
            </div>
            <fieldset className="mt-4 space-y-3 rounded-md border border-border/70 p-3">
                <legend className="px-1 text-sm leading-5 font-semibold">Worked examples</legend>
                <p className="text-xs leading-5 text-muted-foreground">
                    Provide 1–3 examples. Code is optional and keeps indentation and line breaks.
                </p>
                <FieldError message={examplesError} id="chapter-examples-error" />
                {form.data.vault_lesson.examples.map((example, index) => {
                    const number = index + 1;
                    const explanationField = `vault_lesson.examples.${index}.explanation`;
                    const codeField = `vault_lesson.examples.${index}.code`;
                    const explanationError = messageFor(errors, explanationField);
                    const codeError = messageFor(errors, codeField);
                    const explanationId = `chapter-example-${number}-explanation`;
                    const codeId = `chapter-example-${number}-code`;
                    return (
                        <div key={number} className="space-y-2 rounded-md border border-border/60 p-3">
                            <div className="flex items-center justify-between gap-2">
                                <p className="text-sm leading-5 font-semibold">Example {number}</p>
                                {form.data.vault_lesson.examples.length > 1 && (
                                    <Button
                                        type="button"
                                        variant="outline"
                                        size="sm"
                                        onClick={() => removeExample(index)}
                                        disabled={busy}
                                        aria-label={`Remove example ${number}`}
                                    >
                                        Remove example
                                    </Button>
                                )}
                            </div>
                            <div className="space-y-1.5">
                                <label htmlFor={explanationId} className="text-sm leading-5 font-medium">
                                    Example {number} explanation
                                </label>
                                <Textarea
                                    id={explanationId}
                                    rows={3}
                                    value={example.explanation}
                                    onChange={(event) => updateExample(index, 'explanation', event.target.value)}
                                    required
                                    disabled={busy}
                                    aria-invalid={explanationError ? true : undefined}
                                    aria-describedby={explanationError ? `${explanationId}-error` : undefined}
                                />
                                <FieldError message={explanationError} id={`${explanationId}-error`} />
                            </div>
                            <div className="space-y-1.5">
                                <label htmlFor={codeId} className="text-sm leading-5 font-medium">
                                    Example {number} code (optional)
                                </label>
                                <Textarea
                                    id={codeId}
                                    rows={4}
                                    value={example.code}
                                    onChange={(event) => updateExample(index, 'code', event.target.value)}
                                    disabled={busy}
                                    className="font-mono"
                                    aria-invalid={codeError ? true : undefined}
                                    aria-describedby={codeError ? `${codeId}-error` : undefined}
                                />
                                <FieldError message={codeError} id={`${codeId}-error`} />
                            </div>
                        </div>
                    );
                })}
                <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    onClick={addExample}
                    disabled={busy || form.data.vault_lesson.examples.length >= 3}
                >
                    Add example
                </Button>
            </fieldset>
            <div className="mt-3 space-y-1.5">
                <label htmlFor="chapter-exercise" className="text-sm leading-5 font-medium">
                    Practice exercise
                </label>
                <Textarea
                    id="chapter-exercise"
                    rows={4}
                    value={form.data.vault_lesson.exercise}
                    onChange={(event) => updateLesson({ exercise: event.target.value })}
                    required
                    disabled={busy}
                    aria-invalid={exerciseError ? true : undefined}
                    aria-describedby={exerciseError ? 'chapter-exercise-error' : undefined}
                />
                <FieldError message={exerciseError} id="chapter-exercise-error" />
            </div>
            <div className="mt-3 space-y-1.5">
                <label htmlFor="chapter-solution" className="text-sm leading-5 font-medium">
                    Solution
                </label>
                <Textarea
                    id="chapter-solution"
                    rows={4}
                    value={form.data.vault_lesson.solution}
                    onChange={(event) => updateLesson({ solution: event.target.value })}
                    required
                    disabled={busy}
                    aria-invalid={solutionError ? true : undefined}
                    aria-describedby={solutionError ? 'chapter-solution-error' : undefined}
                />
                <FieldError message={solutionError} id="chapter-solution-error" />
            </div>
            <FieldError message={lessonError} id="chapter-lesson-error" />
            {editing && (
                <>
                    <input type="hidden" name="revision" value={form.data.revision} readOnly />
                    {revisionError && (
                        <div
                            id="chapter-revision-error"
                            role="alert"
                            className="mt-3 space-y-1 text-sm leading-5 text-destructive"
                        >
                            <p>{revisionError}</p>
                            <p>
                                Your unsaved draft is kept in this form and the latest revision is loaded; review your
                                changes against the saved version before saving again.
                            </p>
                        </div>
                    )}
                </>
            )}
            <div className="mt-4 flex flex-wrap items-center gap-3">
                <Button
                    type="submit"
                    disabled={busy}
                    aria-describedby={revisionError ? 'chapter-revision-error' : undefined}
                >
                    {busy && <Loader2 className="animate-spin" aria-hidden="true" />}
                    {busy ? 'Saving…' : 'Save chapter'}
                </Button>
                {form.recentlySuccessful && !busy && <span role="status">Chapter saved.</span>}
            </div>
        </form>
    );
}

export default ChapterEditor;
