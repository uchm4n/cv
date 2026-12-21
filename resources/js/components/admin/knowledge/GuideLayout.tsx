import { Link, router, usePage } from '@inertiajs/react';
import { Search } from 'lucide-react';
import type { FormEvent } from 'react';
import { useEffect, useState } from 'react';

import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import AdminLayout from '@/layouts/AdminLayout';
import { cn } from '@/lib/utils';
import type { ChapterSummaryView, KnowledgeFilters, Navigation, Pagination, SharedData } from '@/types';

import { knowledgeHref, type GuideLayoutProps } from './types';

export interface SavedPassageData {
    heading: string | null;
    quote: string;
    version: string | null;
    group: string | null;
}

export function SavedPassage({ passage }: { passage: SavedPassageData }) {
    return (
        <figure className="rounded-lg border border-border bg-card/70 p-4">
            <figcaption className="flex flex-wrap items-baseline gap-x-2 gap-y-1 text-sm leading-5">
                <span className="font-semibold text-vault-link">From saved job</span>
                {passage.heading && <span className="text-muted-foreground">Heading: {passage.heading}</span>}
            </figcaption>
            <blockquote className="mt-2 text-base leading-7 break-words whitespace-pre-wrap text-foreground/90">
                {passage.quote}
            </blockquote>
            {(passage.version || passage.group) && (
                <div className="mt-2 flex flex-wrap gap-x-4 gap-y-1 text-sm leading-5 text-muted-foreground">
                    {passage.version && <span>Version {passage.version}</span>}
                    {passage.group && <span>Choice group: {passage.group}</span>}
                </div>
            )}
        </figure>
    );
}

const paginationLinkClass =
    'inline-flex items-center rounded-md border border-border bg-background px-3 py-1.5 text-sm leading-5 font-medium text-foreground transition-colors hover:bg-vault-callout hover:text-vault-callout-foreground';
const paginationDisabledClass =
    'inline-flex items-center rounded-md border border-border/60 px-3 py-1.5 text-sm leading-5 font-medium text-muted-foreground/60';

type PaginationParam = 'page' | 'dispute_page' | 'title_page';

export function KnowledgePagination({
    pagination,
    path,
    filters,
    label,
    includeQ = true,
    pageParam = 'page',
    otherPages,
}: {
    pagination: Pagination;
    path: string;
    filters: KnowledgeFilters;
    label: string;
    includeQ?: boolean;
    pageParam?: PaginationParam;
    otherPages?: Partial<Record<PaginationParam, number>>;
}) {
    if (pagination.last_page <= 1) {
        return null;
    }

    function pageHref(targetPage: number): string {
        return knowledgeHref(path, filters, {
            includeQ,
            page: pageParam === 'page' ? targetPage : otherPages?.page,
            dispute_page: pageParam === 'dispute_page' ? targetPage : otherPages?.dispute_page,
            title_page: pageParam === 'title_page' ? targetPage : otherPages?.title_page,
        });
    }

    const previousHref = pageHref(pagination.page - 1);
    const nextHref = pageHref(pagination.page + 1);

    return (
        <nav
            aria-label={label}
            className="mt-6 flex flex-wrap items-center justify-between gap-3 border-t border-border/70 pt-4"
        >
            {pagination.page > 1 ? (
                <Link href={previousHref} className={paginationLinkClass} preserveScroll>
                    Previous
                </Link>
            ) : (
                <span className={paginationDisabledClass} aria-disabled="true">
                    Previous
                </span>
            )}
            <span className="text-sm leading-5 text-muted-foreground">
                Page {pagination.page} of {pagination.last_page}
            </span>
            {pagination.page < pagination.last_page ? (
                <Link href={nextHref} className={paginationLinkClass} preserveScroll>
                    Next
                </Link>
            ) : (
                <span className={paginationDisabledClass} aria-disabled="true">
                    Next
                </span>
            )}
        </nav>
    );
}

interface SubjectNavigationProps {
    navigation: Navigation;
    filters: KnowledgeFilters;
    pending_count: number;
    idPrefix: string;
    isIndex: boolean;
    isSuggestions: boolean;
    isSettings?: boolean;
    activeTopicId: number | null;
    chapters: ChapterSummaryView[];
    activeChapterId: number | null;
    titlePage?: number;
}

function subjectLinkClass(active: boolean) {
    return cn(
        'flex items-center justify-between gap-2 rounded-r-md border-l-2 py-1 pr-2 pl-3 text-sm leading-5 transition-colors',
        active
            ? 'border-vault-rule bg-vault-callout/70 font-semibold text-vault-link'
            : 'border-transparent text-foreground/80 hover:border-vault-rule/50 hover:text-vault-link',
    );
}

export function SubjectNavigation({
    navigation,
    filters,
    pending_count,
    idPrefix,
    isIndex,
    isSuggestions,
    isSettings = false,
    activeTopicId,
    chapters,
    activeChapterId,
    titlePage,
}: SubjectNavigationProps) {
    const [search, setSearch] = useState(filters.q);
    const [openCategories, setOpenCategories] = useState<Record<string, boolean>>({});
    const activeCategory =
        navigation.categories.find((category) => category.topics.some((topic) => topic.id === activeTopicId))?.name ??
        null;
    const readyChapters = (Array.isArray(chapters) ? chapters : []).filter(
        (chapter) =>
            chapter.kind === 'lesson' &&
            chapter.state === 'ready' &&
            typeof chapter.objective === 'string' &&
            chapter.objective.trim() !== '',
    );

    useEffect(() => {
        setSearch(filters.q);
    }, [filters.q]);

    useEffect(() => {
        if (!activeCategory) {
            return;
        }
        setOpenCategories((current) =>
            current[activeCategory] === true ? current : { ...current, [activeCategory]: true },
        );
    }, [activeCategory]);

    function submitSearch(event: FormEvent<HTMLFormElement>) {
        event.preventDefault();
        const nextFilters = { ...filters, q: search.trim() };
        router.get(knowledgeHref('/admin/knowledge-vault', nextFilters), {}, { preserveState: true });
    }

    const allSubjectsHref = knowledgeHref('/admin/knowledge-vault', { ...filters, scope: 'all' });
    const suggestionsHref = knowledgeHref('/admin/knowledge-vault/suggestions', { q: filters.q });
    const settingsHref = '/admin/knowledge-vault/settings';

    return (
        <div className="space-y-4 text-sm leading-5">
            <form role="search" onSubmit={submitSearch} className="space-y-1.5">
                <label htmlFor={`${idPrefix}-search`} className="sr-only">
                    Search subjects
                </label>
                <div className="flex items-center gap-1.5">
                    <Input
                        id={`${idPrefix}-search`}
                        type="search"
                        value={search}
                        onChange={(event) => setSearch(event.target.value)}
                        placeholder="Search subjects…"
                        className="h-8 min-w-0 flex-1 bg-background/60 text-sm leading-5"
                    />
                    <Button
                        type="submit"
                        variant="outline"
                        size="icon"
                        className="size-8 shrink-0"
                        aria-label="Search subjects"
                    >
                        <Search className="size-4" aria-hidden="true" />
                    </Button>
                </div>
            </form>

            <nav aria-label="Subject navigation" className="space-y-2">
                <ul className="space-y-0.5 border-b border-border/60 pb-2">
                    <li>
                        <Link
                            href={allSubjectsHref}
                            aria-current={isIndex && filters.scope === 'all' ? 'page' : undefined}
                            className={subjectLinkClass(isIndex && filters.scope === 'all')}
                        >
                            All subjects
                        </Link>
                    </li>
                    <li>
                        <Link
                            href={suggestionsHref}
                            aria-current={isSuggestions ? 'page' : undefined}
                            className={subjectLinkClass(isSuggestions)}
                        >
                            Suggestions{pending_count > 0 ? ` (${pending_count})` : ''}
                        </Link>
                    </li>
                </ul>

                {navigation.categories.map((category) => (
                    <details
                        key={category.name}
                        open={openCategories[category.name] ?? category.name === activeCategory}
                        onToggle={(event) => {
                            const open = event.currentTarget.open;
                            setOpenCategories((current) =>
                                current[category.name] === open ? current : { ...current, [category.name]: open },
                            );
                        }}
                        className="border-b border-border/40 pb-1 last:border-b-0"
                    >
                        <summary className="cursor-pointer rounded-sm py-1 text-sm leading-5 font-medium text-foreground/85 transition-colors hover:text-vault-link">
                            {category.name}{' '}
                            <span className="text-xs text-muted-foreground">({category.topics.length})</span>
                        </summary>
                        <ul className="mt-1 space-y-0.5">
                            {category.topics.map((topic) => {
                                const active = topic.id === activeTopicId;
                                return (
                                    <li key={topic.id}>
                                        <Link
                                            href={knowledgeHref(`/admin/knowledge-vault/topics/${topic.id}`, filters, {
                                                includeQ: false,
                                                title_page: titlePage,
                                            })}
                                            aria-current={active ? 'page' : undefined}
                                            aria-label={`${topic.name} (${topic.postings} ${topic.postings === 1 ? 'posting' : 'postings'})`}
                                            className={subjectLinkClass(active)}
                                        >
                                            <span>{topic.name}</span>
                                            <span
                                                aria-hidden="true"
                                                title={`${topic.postings} ${topic.postings === 1 ? 'posting' : 'postings'}`}
                                                className={cn(
                                                    'shrink-0 text-xs tabular-nums text-muted-foreground',
                                                    topic.postings === 0 && 'opacity-60',
                                                )}
                                            >
                                                ({topic.postings})
                                            </span>
                                        </Link>
                                    </li>
                                );
                            })}
                        </ul>
                    </details>
                ))}

                <div className="border-t border-border/60 pt-2">
                    <Link
                        href={settingsHref}
                        aria-current={isSettings ? 'page' : undefined}
                        className={subjectLinkClass(isSettings)}
                    >
                        Vault Settings
                    </Link>
                </div>
            </nav>

            {activeTopicId !== null && readyChapters.length > 0 && (
                <nav aria-label="Topic chapters" className="space-y-1 border-t border-border/60 pt-2">
                    <p className="px-3 text-xs leading-5 font-semibold tracking-wide text-muted-foreground uppercase">
                        Chapters
                    </p>
                    <ul className="space-y-0.5">
                        {readyChapters.map((chapter) => {
                            const active = chapter.id === activeChapterId;
                            return (
                                <li key={chapter.id}>
                                    <Link
                                        href={`${knowledgeHref(
                                            `/admin/knowledge-vault/topics/${activeTopicId}`,
                                            filters,
                                            { chapter: chapter.id, title_page: titlePage },
                                        )}#handbook`}
                                        aria-current={active ? 'page' : undefined}
                                        className={subjectLinkClass(active)}
                                    >
                                        {chapter.objective}
                                    </Link>
                                </li>
                            );
                        })}
                    </ul>
                </nav>
            )}
        </div>
    );
}

export default function GuideLayout({
    navigation,
    filters,
    pending_count,
    chapters = [],
    activeChapterId = null,
    titlePage,
    children,
}: GuideLayoutProps) {
    const { url } = usePage<SharedData>();
    const path = (url ?? '').split('?')[0];
    const topicMatch = path.match(/^\/admin\/knowledge-vault\/topics\/(\d+)\/?$/);
    const activeTopicId = topicMatch ? Number(topicMatch[1]) : null;
    const isIndex = path === '/admin/knowledge-vault' || path === '/admin/knowledge-vault/';
    const isSuggestions =
        path === '/admin/knowledge-vault/suggestions' || path === '/admin/knowledge-vault/suggestions/';
    const isSettings = path === '/admin/knowledge-vault/settings' || path === '/admin/knowledge-vault/settings/';

    return (
        <AdminLayout active="knowledge-vault">
            <div className="knowledge-vault">
                <div className="xl:grid xl:grid-cols-[14rem_minmax(0,1fr)] xl:gap-8">
                    <aside className="hidden xl:block">
                        <div className="sticky top-6 max-h-[calc(100vh-3rem)] overflow-y-auto pr-2">
                            <SubjectNavigation
                                navigation={navigation}
                                filters={filters}
                                pending_count={pending_count}
                                idPrefix="rail"
                                isIndex={isIndex}
                                isSuggestions={isSuggestions}
                                isSettings={isSettings}
                                activeTopicId={activeTopicId}
                                chapters={chapters}
                                activeChapterId={activeChapterId}
                                titlePage={titlePage}
                            />
                        </div>
                    </aside>

                    <div className="min-w-0">
                        <details className="mb-6 rounded-lg border border-border bg-card/70 xl:hidden">
                            <summary className="cursor-pointer rounded-md px-3 py-2 text-sm leading-5 font-medium text-vault-link">
                                Browse subjects
                            </summary>
                            <div className="border-t border-border/70 px-3 py-3">
                                <SubjectNavigation
                                    navigation={navigation}
                                    filters={filters}
                                    pending_count={pending_count}
                                    idPrefix="browse"
                                    isIndex={isIndex}
                                    isSuggestions={isSuggestions}
                                    isSettings={isSettings}
                                    activeTopicId={activeTopicId}
                                    chapters={chapters}
                                    activeChapterId={activeChapterId}
                                    titlePage={titlePage}
                                />
                            </div>
                        </details>

                        <div className="mx-auto min-w-0 max-w-[46rem]">{children}</div>
                    </div>
                </div>
            </div>
        </AdminLayout>
    );
}
