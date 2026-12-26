import { Head, Link, router, useForm } from '@inertiajs/react';
import { Download, ExternalLink, Plus, Power, Save, Trash2 } from 'lucide-react';
import type { FormEvent, ReactNode } from 'react';

import CvThemePicker from '@/components/admin/CvThemePicker';
import RichText from '@/components/admin/RichText';
import { setupIncomplete, type OnboardingStep } from '@/components/admin/onboarding';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import { Textarea } from '@/components/ui/textarea';
import AdminLayout from '@/layouts/AdminLayout';
import type {
    Certificate,
    Cv,
    CvEditorProps,
    CvForm,
    Education,
    Project,
    SkillGroup,
    WorkExperience,
    WorkType,
} from '@/types';

function toFormData(cv: Cv): CvForm {
    return {
        profile_name: cv.profile_name,
        full_name: cv.full_name,
        role: cv.role,
        location: cv.location,
        linkedin_url: cv.linkedin_url,
        github_url: cv.github_url,
        summary: cv.summary,
        work_history: cv.work_history,
        skills: cv.skills,
        projects: cv.projects,
        education: cv.education,
        certificates: cv.certificates,
    };
}

const emptyForm = (): CvForm => ({
    profile_name: '',
    full_name: '',
    role: '',
    location: '',
    linkedin_url: '',
    github_url: '',
    summary: '',
    work_history: [],
    skills: [],
    projects: [],
    education: [],
    certificates: [],
});

const emptyWork = (): WorkExperience => ({
    company: '',
    company_url: '',
    position: '',
    tagline: '',
    location: '',
    work_type: 'unspecified',
    start_date: '',
    end_date: null,
    bullets: [],
});

const emptyGroup = (): SkillGroup => ({ title: '', items: [] });
const emptyProject = (): Project => ({ name: '', url: '', description: '' });
const emptyEducation = (): Education => ({
    institution: '',
    location: '',
    start_date: '',
    end_date: '',
    description: '',
});
const emptyCertificate = (): Certificate => ({ name: '', url: '' });

const selectClass =
    'h-9 w-full rounded-md border border-input bg-transparent px-3 py-1 text-sm shadow-sm focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring';

function Field({ label, error, children }: { label: string; error?: string; children: ReactNode }) {
    return (
        <label className="block space-y-1.5">
            <span className="block text-sm font-medium">{label}</span>
            {children}
            {error && <span className="block text-xs text-destructive">{error}</span>}
        </label>
    );
}

function RichTextField({
    label,
    value,
    onChange,
    error,
}: {
    label: string;
    value: string;
    onChange: (html: string) => void;
    error?: string;
}) {
    return (
        <div className="space-y-1.5">
            <span className="block text-sm font-medium">{label}</span>
            <RichText label={label} value={value} onChange={onChange} />
            {error && <span className="block text-xs text-destructive">{error}</span>}
        </div>
    );
}

const sections = [
    { id: 'summary', label: 'Summary' },
    { id: 'work-history', label: 'Work History' },
    { id: 'skills', label: 'Skills' },
    { id: 'projects', label: 'Projects' },
    { id: 'education', label: 'Education' },
    { id: 'certificates', label: 'Certificates' },
];

export default function CvEdit(props: CvEditorProps) {
    const { mode } = props;
    const cv = mode === 'edit' ? props.cv : null;
    const label = mode === 'edit' ? props.label : null;
    const preview_url = mode === 'edit' ? props.preview_url : null;
    const pdf_url = mode === 'edit' ? props.pdf_url : null;
    const setupPending = setupIncomplete(props.onboarding_step as OnboardingStep | null);
    const wizardFields =
        mode === 'create' && props.from_wizard
            ? { from_wizard: true, expected_step: props.wizard_step, wizard_attempt: props.wizard_attempt }
            : {};
    const { data, setData, patch, post, processing, errors, isDirty } = useForm<
        CvForm & { from_wizard?: boolean; expected_step?: string | null; wizard_attempt?: string | null }
    >({ ...(mode === 'edit' ? toFormData(props.cv) : (props.draft ?? emptyForm())), ...wizardFields });

    function fieldError(path: string): string | undefined {
        const record = errors as unknown as Record<string, string>;
        return record[path];
    }

    function submit(event: FormEvent<HTMLFormElement>) {
        event.preventDefault();
        if (mode === 'create') {
            post('/admin/cv', { preserveScroll: true });
        } else {
            patch(`/admin/cv/${props.cv.id}`, { preserveScroll: true });
        }
    }

    function activate() {
        if (cv) {
            router.post(`/admin/cv/${cv.id}/activate`, {}, { preserveScroll: true });
        }
    }

    function addWork() {
        setData('work_history', [...data.work_history, emptyWork()]);
    }
    function removeWork(index: number) {
        setData(
            'work_history',
            data.work_history.filter((_, i) => i !== index),
        );
    }
    function updateWork(index: number, patch: Partial<WorkExperience>) {
        setData(
            'work_history',
            data.work_history.map((entry, i) => (i === index ? { ...entry, ...patch } : entry)),
        );
    }
    function addBullet(index: number) {
        setData(
            'work_history',
            data.work_history.map((entry, i) => (i === index ? { ...entry, bullets: [...entry.bullets, ''] } : entry)),
        );
    }
    function removeBullet(index: number, bulletIndex: number) {
        setData(
            'work_history',
            data.work_history.map((entry, i) =>
                i === index ? { ...entry, bullets: entry.bullets.filter((_, j) => j !== bulletIndex) } : entry,
            ),
        );
    }
    function updateBullet(index: number, bulletIndex: number, value: string) {
        setData(
            'work_history',
            data.work_history.map((entry, i) =>
                i === index
                    ? { ...entry, bullets: entry.bullets.map((b, j) => (j === bulletIndex ? value : b)) }
                    : entry,
            ),
        );
    }

    function addGroup() {
        setData('skills', [...data.skills, emptyGroup()]);
    }
    function removeGroup(index: number) {
        setData(
            'skills',
            data.skills.filter((_, i) => i !== index),
        );
    }
    function updateGroupTitle(index: number, value: string) {
        setData(
            'skills',
            data.skills.map((group, i) => (i === index ? { ...group, title: value } : group)),
        );
    }
    function addItem(index: number) {
        setData(
            'skills',
            data.skills.map((group, i) => (i === index ? { ...group, items: [...group.items, ''] } : group)),
        );
    }
    function removeItem(index: number, itemIndex: number) {
        setData(
            'skills',
            data.skills.map((group, i) =>
                i === index ? { ...group, items: group.items.filter((_, j) => j !== itemIndex) } : group,
            ),
        );
    }
    function updateItem(index: number, itemIndex: number, value: string) {
        setData(
            'skills',
            data.skills.map((group, i) =>
                i === index
                    ? { ...group, items: group.items.map((item, j) => (j === itemIndex ? value : item)) }
                    : group,
            ),
        );
    }

    function addProject() {
        setData('projects', [...data.projects, emptyProject()]);
    }
    function removeProject(index: number) {
        setData(
            'projects',
            data.projects.filter((_, i) => i !== index),
        );
    }
    function updateProject(index: number, patch: Partial<Project>) {
        setData(
            'projects',
            data.projects.map((project, i) => (i === index ? { ...project, ...patch } : project)),
        );
    }

    function addEducation() {
        setData('education', [...data.education, emptyEducation()]);
    }
    function removeEducation(index: number) {
        setData(
            'education',
            data.education.filter((_, i) => i !== index),
        );
    }
    function updateEducation(index: number, patch: Partial<Education>) {
        setData(
            'education',
            data.education.map((entry, i) => (i === index ? { ...entry, ...patch } : entry)),
        );
    }

    function addCertificate() {
        setData('certificates', [...data.certificates, emptyCertificate()]);
    }
    function removeCertificate(index: number) {
        setData(
            'certificates',
            data.certificates.filter((_, i) => i !== index),
        );
    }
    function updateCertificate(index: number, patch: Partial<Certificate>) {
        setData(
            'certificates',
            data.certificates.map((certificate, i) => (i === index ? { ...certificate, ...patch } : certificate)),
        );
    }

    return (
        <AdminLayout active="cv">
            <Head title={mode === 'create' ? 'New CV profile' : `Edit ${label}`} />

            <form onSubmit={submit}>
                <div className="sticky top-0 z-10 mb-6 flex flex-wrap items-center justify-between gap-3 rounded-lg border bg-background/95 px-4 py-3 backdrop-blur">
                    <div className="flex min-w-0 flex-wrap items-center gap-2">
                        <h1 className="truncate text-lg font-semibold">
                            {cv ? cv.full_name : data.full_name || 'New CV profile'}
                        </h1>
                        {label && <Badge variant="outline">{label}</Badge>}
                        {cv && (cv.status === 1 ? <Badge>Active</Badge> : <Badge variant="outline">Disabled</Badge>)}
                        <CvThemePicker theme={props.theme} themes={props.themes} />
                    </div>
                    <div className="flex shrink-0 flex-wrap items-center gap-2">
                        {cv && cv.status !== 1 && (
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                onClick={activate}
                                disabled={isDirty}
                                title={isDirty ? 'Save your changes first' : undefined}
                            >
                                <Power />
                                Activate
                            </Button>
                        )}
                        {preview_url &&
                            (setupPending ? (
                                <Button type="button" variant="outline" size="sm" disabled title="Finish setup first">
                                    <ExternalLink />
                                    Preview
                                </Button>
                            ) : (
                                <Button asChild variant="outline" size="sm">
                                    <a href={preview_url} target="_blank" rel="noreferrer">
                                        <ExternalLink />
                                        Preview
                                    </a>
                                </Button>
                            ))}
                        {pdf_url &&
                            (setupPending ? (
                                <Button type="button" variant="outline" size="sm" disabled title="Finish setup first">
                                    <Download />
                                    PDF
                                </Button>
                            ) : (
                                <Button asChild variant="outline" size="sm">
                                    <a href={pdf_url} target="_blank" rel="noreferrer">
                                        <Download />
                                        PDF
                                    </a>
                                </Button>
                            ))}
                        {setupPending && (
                            <Link href="/admin/onboarding" className="text-sm font-medium text-primary hover:underline">
                                Continue setup
                            </Link>
                        )}
                        <Button type="submit" size="sm" disabled={processing}>
                            <Save />
                            {processing ? 'Saving…' : 'Save'}
                        </Button>
                    </div>
                </div>

                {mode === 'create' && props.from_wizard && (
                    <p role="status" className="mb-6 rounded-lg bg-muted px-4 py-3 text-sm text-muted-foreground">
                        You are in setup: saving this profile continues the walkthrough at the next step.
                    </p>
                )}

                {mode === 'create' && props.draft && (
                    <div className="mb-6 flex flex-wrap items-center justify-between gap-3 rounded-lg border p-4">
                        <div>
                            <h2 className="font-semibold tracking-tight">Review imported CV</h2>
                            <p className="mt-1 text-sm text-muted-foreground">
                                This profile came from an imported file and has not been saved yet. Check it over —
                                including any fields left blank — then save it as a new profile.
                            </p>
                        </div>
                        <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            onClick={() => router.post('/admin/cv-imports/discard')}
                        >
                            Discard import
                        </Button>
                    </div>
                )}

                <div className="grid gap-8 lg:grid-cols-[200px_minmax(0,1fr)]">
                    <aside className="hidden lg:block">
                        <nav aria-label="CV sections" className="sticky top-24 space-y-1">
                            <p className="px-3 text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                                Sections
                            </p>
                            {sections.map((section) => (
                                <a
                                    key={section.id}
                                    href={`#${section.id}`}
                                    className="block rounded-md px-3 py-1.5 text-sm text-muted-foreground hover:bg-accent hover:text-accent-foreground"
                                >
                                    {section.label}
                                </a>
                            ))}
                        </nav>
                    </aside>

                    <div className="min-w-0 space-y-8">
                        <section id="profile" className="scroll-mt-24">
                            <h2 className="mb-3 text-lg font-semibold tracking-tight">Profile</h2>
                            <div className="grid gap-4 sm:grid-cols-2">
                                {(!cv || cv.pipeline_id === null) && (
                                    <Field label="Profile name" error={fieldError('profile_name')}>
                                        <Input
                                            required
                                            maxLength={255}
                                            value={data.profile_name}
                                            onChange={(e) => setData('profile_name', e.target.value)}
                                        />
                                    </Field>
                                )}
                                <Field label="Full name" error={fieldError('full_name')}>
                                    <Input
                                        required
                                        value={data.full_name}
                                        onChange={(e) => setData('full_name', e.target.value)}
                                    />
                                </Field>
                                <Field label="Role" error={fieldError('role')}>
                                    <Input
                                        required
                                        value={data.role}
                                        onChange={(e) => setData('role', e.target.value)}
                                    />
                                </Field>
                                <Field label="Location" error={fieldError('location')}>
                                    <Input
                                        value={data.location}
                                        onChange={(e) => setData('location', e.target.value)}
                                    />
                                </Field>
                                <div className="grid gap-4 sm:col-span-2 sm:grid-cols-2">
                                    <Field label="LinkedIn URL (optional, HTTPS)" error={fieldError('linkedin_url')}>
                                        <Input
                                            type="url"
                                            value={data.linkedin_url}
                                            onChange={(e) => setData('linkedin_url', e.target.value)}
                                        />
                                    </Field>
                                    <Field label="GitHub URL (optional, HTTPS)" error={fieldError('github_url')}>
                                        <Input
                                            type="url"
                                            value={data.github_url}
                                            onChange={(e) => setData('github_url', e.target.value)}
                                        />
                                    </Field>
                                </div>
                            </div>
                        </section>

                        <section id="summary" className="scroll-mt-24">
                            <h2 className="mb-3 text-lg font-semibold tracking-tight">Summary</h2>
                            <RichTextField
                                label="Summary"
                                value={data.summary}
                                onChange={(html) => setData('summary', html)}
                                error={fieldError('summary')}
                            />
                        </section>

                        <section id="work-history" className="scroll-mt-24">
                            <div className="mb-3 flex items-center justify-between">
                                <h2 className="text-lg font-semibold tracking-tight">Work History</h2>
                                <Button type="button" variant="outline" size="sm" onClick={addWork}>
                                    <Plus />
                                    Add job
                                </Button>
                            </div>
                            {fieldError('work_history') && (
                                <p className="mb-3 text-xs text-destructive">{fieldError('work_history')}</p>
                            )}
                            <div className="space-y-4">
                                {data.work_history.map((entry, index) => (
                                    <Card key={index}>
                                        <CardContent className="space-y-4 p-4">
                                            <div className="flex items-center justify-between">
                                                <p className="text-sm font-semibold">
                                                    {entry.company || `Job ${index + 1}`}
                                                </p>
                                                <Button
                                                    type="button"
                                                    variant="ghost"
                                                    size="sm"
                                                    onClick={() => removeWork(index)}
                                                >
                                                    <Trash2 />
                                                    Remove
                                                </Button>
                                            </div>
                                            <div className="grid gap-4 sm:grid-cols-2">
                                                <Field
                                                    label="Company"
                                                    error={fieldError(`work_history.${index}.company`)}
                                                >
                                                    <Input
                                                        value={entry.company}
                                                        onChange={(e) => updateWork(index, { company: e.target.value })}
                                                    />
                                                </Field>
                                                <Field
                                                    label="Company URL (optional, HTTPS)"
                                                    error={fieldError(`work_history.${index}.company_url`)}
                                                >
                                                    <Input
                                                        type="url"
                                                        value={entry.company_url}
                                                        onChange={(e) =>
                                                            updateWork(index, { company_url: e.target.value })
                                                        }
                                                    />
                                                </Field>
                                                <Field
                                                    label="Position"
                                                    error={fieldError(`work_history.${index}.position`)}
                                                >
                                                    <Input
                                                        value={entry.position}
                                                        onChange={(e) =>
                                                            updateWork(index, { position: e.target.value })
                                                        }
                                                    />
                                                </Field>
                                                <Field
                                                    label="Tagline"
                                                    error={fieldError(`work_history.${index}.tagline`)}
                                                >
                                                    <Input
                                                        value={entry.tagline}
                                                        onChange={(e) => updateWork(index, { tagline: e.target.value })}
                                                    />
                                                </Field>
                                                <Field
                                                    label="Location"
                                                    error={fieldError(`work_history.${index}.location`)}
                                                >
                                                    <Input
                                                        value={entry.location}
                                                        onChange={(e) =>
                                                            updateWork(index, { location: e.target.value })
                                                        }
                                                    />
                                                </Field>
                                                <Field
                                                    label="Work type"
                                                    error={fieldError(`work_history.${index}.work_type`)}
                                                >
                                                    <select
                                                        className={selectClass}
                                                        value={entry.work_type}
                                                        onChange={(e) =>
                                                            updateWork(index, { work_type: e.target.value as WorkType })
                                                        }
                                                    >
                                                        <option value="unspecified">Unspecified</option>
                                                        <option value="hybrid">Hybrid</option>
                                                        <option value="remote">Remote</option>
                                                        <option value="onsite">Onsite</option>
                                                    </select>
                                                </Field>
                                                <Field
                                                    label="Start date"
                                                    error={fieldError(`work_history.${index}.start_date`)}
                                                >
                                                    <Input
                                                        type="month"
                                                        value={entry.start_date}
                                                        onChange={(e) =>
                                                            updateWork(index, { start_date: e.target.value })
                                                        }
                                                    />
                                                </Field>
                                                <Field
                                                    label="End date"
                                                    error={fieldError(`work_history.${index}.end_date`)}
                                                >
                                                    <Input
                                                        type="month"
                                                        value={entry.end_date ?? ''}
                                                        onChange={(e) =>
                                                            updateWork(index, { end_date: e.target.value || null })
                                                        }
                                                    />
                                                </Field>
                                            </div>
                                            <div className="space-y-2">
                                                <p className="text-sm font-medium">Bullets</p>
                                                {fieldError(`work_history.${index}.bullets`) && (
                                                    <p className="text-xs text-destructive">
                                                        {fieldError(`work_history.${index}.bullets`)}
                                                    </p>
                                                )}
                                                {entry.bullets.map((bullet, bulletIndex) => (
                                                    <div key={bulletIndex} className="space-y-1">
                                                        <RichTextField
                                                            label={`Job ${index + 1} bullet ${bulletIndex + 1}`}
                                                            value={bullet}
                                                            onChange={(html) => updateBullet(index, bulletIndex, html)}
                                                            error={fieldError(
                                                                `work_history.${index}.bullets.${bulletIndex}`,
                                                            )}
                                                        />
                                                        <div className="flex justify-end">
                                                            <Button
                                                                type="button"
                                                                variant="ghost"
                                                                size="sm"
                                                                onClick={() => removeBullet(index, bulletIndex)}
                                                            >
                                                                <Trash2 />
                                                                Remove bullet
                                                            </Button>
                                                        </div>
                                                    </div>
                                                ))}
                                                <Button
                                                    type="button"
                                                    variant="outline"
                                                    size="sm"
                                                    onClick={() => addBullet(index)}
                                                >
                                                    <Plus />
                                                    Add bullet
                                                </Button>
                                            </div>
                                        </CardContent>
                                    </Card>
                                ))}
                            </div>
                        </section>

                        <section id="skills" className="scroll-mt-24">
                            <div className="mb-3 flex items-center justify-between">
                                <h2 className="text-lg font-semibold tracking-tight">Skills</h2>
                                <Button type="button" variant="outline" size="sm" onClick={addGroup}>
                                    <Plus />
                                    Add group
                                </Button>
                            </div>
                            {fieldError('skills') && (
                                <p className="mb-3 text-xs text-destructive">{fieldError('skills')}</p>
                            )}
                            <div className="space-y-4">
                                {data.skills.map((group, index) => (
                                    <Card key={index}>
                                        <CardContent className="space-y-4 p-4">
                                            <div className="flex items-end justify-between gap-2">
                                                <div className="flex-1">
                                                    <Field
                                                        label="Group title"
                                                        error={fieldError(`skills.${index}.title`)}
                                                    >
                                                        <Input
                                                            value={group.title}
                                                            onChange={(e) => updateGroupTitle(index, e.target.value)}
                                                        />
                                                    </Field>
                                                </div>
                                                <Button
                                                    type="button"
                                                    variant="ghost"
                                                    size="sm"
                                                    aria-label={`Remove group ${index + 1}`}
                                                    onClick={() => removeGroup(index)}
                                                >
                                                    <Trash2 />
                                                </Button>
                                            </div>
                                            <div className="space-y-2">
                                                {fieldError(`skills.${index}.items`) && (
                                                    <p className="text-xs text-destructive">
                                                        {fieldError(`skills.${index}.items`)}
                                                    </p>
                                                )}
                                                {group.items.map((item, itemIndex) => (
                                                    <div key={itemIndex} className="flex items-start gap-2">
                                                        <div className="min-w-0 flex-1 space-y-1">
                                                            <Input
                                                                value={item}
                                                                aria-label={`Skill ${itemIndex + 1}`}
                                                                onChange={(e) =>
                                                                    updateItem(index, itemIndex, e.target.value)
                                                                }
                                                            />
                                                            {fieldError(`skills.${index}.items.${itemIndex}`) && (
                                                                <p className="text-xs text-destructive">
                                                                    {fieldError(`skills.${index}.items.${itemIndex}`)}
                                                                </p>
                                                            )}
                                                        </div>
                                                        <Button
                                                            type="button"
                                                            variant="ghost"
                                                            size="sm"
                                                            aria-label={`Remove skill ${itemIndex + 1}`}
                                                            onClick={() => removeItem(index, itemIndex)}
                                                        >
                                                            <Trash2 />
                                                        </Button>
                                                    </div>
                                                ))}
                                                <Button
                                                    type="button"
                                                    variant="outline"
                                                    size="sm"
                                                    onClick={() => addItem(index)}
                                                >
                                                    <Plus />
                                                    Add item
                                                </Button>
                                            </div>
                                        </CardContent>
                                    </Card>
                                ))}
                            </div>
                        </section>

                        <section id="projects" className="scroll-mt-24">
                            <div className="mb-3 flex items-center justify-between">
                                <h2 className="text-lg font-semibold tracking-tight">Projects</h2>
                                <Button type="button" variant="outline" size="sm" onClick={addProject}>
                                    <Plus />
                                    Add project
                                </Button>
                            </div>
                            {fieldError('projects') && (
                                <p className="mb-3 text-xs text-destructive">{fieldError('projects')}</p>
                            )}
                            <div className="space-y-4">
                                {data.projects.map((project, index) => (
                                    <Card key={index}>
                                        <CardContent className="space-y-4 p-4">
                                            <div className="flex items-center justify-between">
                                                <p className="text-sm font-semibold">
                                                    {project.name || `Project ${index + 1}`}
                                                </p>
                                                <Button
                                                    type="button"
                                                    variant="ghost"
                                                    size="sm"
                                                    onClick={() => removeProject(index)}
                                                >
                                                    <Trash2 />
                                                    Remove
                                                </Button>
                                            </div>
                                            <div className="grid gap-4 sm:grid-cols-2">
                                                <Field label="Name" error={fieldError(`projects.${index}.name`)}>
                                                    <Input
                                                        value={project.name}
                                                        onChange={(e) => updateProject(index, { name: e.target.value })}
                                                    />
                                                </Field>
                                                <Field
                                                    label="URL (optional, HTTPS)"
                                                    error={fieldError(`projects.${index}.url`)}
                                                >
                                                    <Input
                                                        type="url"
                                                        value={project.url}
                                                        onChange={(e) => updateProject(index, { url: e.target.value })}
                                                    />
                                                </Field>
                                            </div>
                                            <Field
                                                label="Description"
                                                error={fieldError(`projects.${index}.description`)}
                                            >
                                                <Textarea
                                                    value={project.description}
                                                    onChange={(e) =>
                                                        updateProject(index, { description: e.target.value })
                                                    }
                                                />
                                            </Field>
                                        </CardContent>
                                    </Card>
                                ))}
                            </div>
                        </section>

                        <section id="education" className="scroll-mt-24">
                            <div className="mb-3 flex items-center justify-between">
                                <h2 className="text-lg font-semibold tracking-tight">Education</h2>
                                <Button type="button" variant="outline" size="sm" onClick={addEducation}>
                                    <Plus />
                                    Add education
                                </Button>
                            </div>
                            {fieldError('education') && (
                                <p className="mb-3 text-xs text-destructive">{fieldError('education')}</p>
                            )}
                            <div className="space-y-4">
                                {data.education.map((entry, index) => (
                                    <Card key={index}>
                                        <CardContent className="space-y-4 p-4">
                                            <div className="flex items-center justify-between">
                                                <p className="text-sm font-semibold">
                                                    {entry.institution || `Education ${index + 1}`}
                                                </p>
                                                <Button
                                                    type="button"
                                                    variant="ghost"
                                                    size="sm"
                                                    onClick={() => removeEducation(index)}
                                                >
                                                    <Trash2 />
                                                    Remove
                                                </Button>
                                            </div>
                                            <div className="grid gap-4 sm:grid-cols-2">
                                                <Field
                                                    label="Institution"
                                                    error={fieldError(`education.${index}.institution`)}
                                                >
                                                    <Input
                                                        value={entry.institution}
                                                        onChange={(e) =>
                                                            updateEducation(index, { institution: e.target.value })
                                                        }
                                                    />
                                                </Field>
                                                <Field
                                                    label="Location"
                                                    error={fieldError(`education.${index}.location`)}
                                                >
                                                    <Input
                                                        value={entry.location}
                                                        onChange={(e) =>
                                                            updateEducation(index, { location: e.target.value })
                                                        }
                                                    />
                                                </Field>
                                                <Field
                                                    label="Start date"
                                                    error={fieldError(`education.${index}.start_date`)}
                                                >
                                                    <Input
                                                        value={entry.start_date}
                                                        onChange={(e) =>
                                                            updateEducation(index, { start_date: e.target.value })
                                                        }
                                                    />
                                                </Field>
                                                <Field
                                                    label="End date"
                                                    error={fieldError(`education.${index}.end_date`)}
                                                >
                                                    <Input
                                                        value={entry.end_date}
                                                        onChange={(e) =>
                                                            updateEducation(index, { end_date: e.target.value })
                                                        }
                                                    />
                                                </Field>
                                            </div>
                                            <Field
                                                label="Description"
                                                error={fieldError(`education.${index}.description`)}
                                            >
                                                <Textarea
                                                    value={entry.description}
                                                    onChange={(e) =>
                                                        updateEducation(index, { description: e.target.value })
                                                    }
                                                />
                                            </Field>
                                        </CardContent>
                                    </Card>
                                ))}
                            </div>
                        </section>

                        <section id="certificates" className="scroll-mt-24">
                            <div className="mb-3 flex items-center justify-between">
                                <h2 className="text-lg font-semibold tracking-tight">Certificates</h2>
                                <Button type="button" variant="outline" size="sm" onClick={addCertificate}>
                                    <Plus />
                                    Add certificate
                                </Button>
                            </div>
                            {fieldError('certificates') && (
                                <p className="mb-3 text-xs text-destructive">{fieldError('certificates')}</p>
                            )}
                            <div className="space-y-4">
                                {data.certificates.map((certificate, index) => (
                                    <Card key={index}>
                                        <CardContent className="space-y-4 p-4">
                                            <div className="grid gap-4 sm:grid-cols-2">
                                                <Field label="Name" error={fieldError(`certificates.${index}.name`)}>
                                                    <Input
                                                        value={certificate.name}
                                                        onChange={(e) =>
                                                            updateCertificate(index, { name: e.target.value })
                                                        }
                                                    />
                                                </Field>
                                                <Field
                                                    label="URL (optional, HTTPS)"
                                                    error={fieldError(`certificates.${index}.url`)}
                                                >
                                                    <Input
                                                        type="url"
                                                        value={certificate.url}
                                                        onChange={(e) =>
                                                            updateCertificate(index, { url: e.target.value })
                                                        }
                                                    />
                                                </Field>
                                            </div>
                                            <div className="flex justify-end">
                                                <Button
                                                    type="button"
                                                    variant="ghost"
                                                    size="sm"
                                                    onClick={() => removeCertificate(index)}
                                                >
                                                    <Trash2 />
                                                    Remove
                                                </Button>
                                            </div>
                                        </CardContent>
                                    </Card>
                                ))}
                            </div>
                        </section>
                    </div>
                </div>
            </form>
        </AdminLayout>
    );
}
