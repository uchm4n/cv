import { Link } from '@inertiajs/react';
import { ChevronRight } from 'lucide-react';
import { useEffect, useState } from 'react';

import { cn } from '@/lib/utils';
import type { ChapterSummaryView, KnowledgeFilters, OutlineView } from '@/types';

import { knowledgeHref } from './types';

const SECTIONS = [
    { id: 'handbook-explanation-heading', label: 'Explanation' },
    { id: 'handbook-examples-heading', label: 'Worked example' },
    { id: 'handbook-exercise-heading', label: 'Exercise' },
    { id: 'handbook-solution', label: 'Solution' },
] as const;

const SECTION_IDS = SECTIONS.map((section) => section.id);

function isReadyLesson(chapter: ChapterSummaryView): boolean {
    return (
        chapter.kind === 'lesson' &&
        chapter.state === 'ready' &&
        Number.isSafeInteger(chapter.id) &&
        chapter.id > 0 &&
        typeof chapter.objective === 'string' &&
        chapter.objective.trim() !== ''
    );
}

export function orderedLessons(chapters: ChapterSummaryView[], outline: OutlineView | null): ChapterSummaryView[] {
    const source = Array.isArray(chapters) ? chapters : [];
    const valid: ChapterSummaryView[] = [];
    const byId = new Map<number, ChapterSummaryView>();
    for (const chapter of source) {
        if (!chapter || typeof chapter !== 'object' || !isReadyLesson(chapter) || byId.has(chapter.id)) {
            continue;
        }
        valid.push(chapter);
        byId.set(chapter.id, chapter);
    }

    const ordered: ChapterSummaryView[] = [];
    const included = new Set<number>();
    if (outline && outline.state === 'ready' && Array.isArray(outline.objectives)) {
        for (const objective of outline.objectives) {
            const id = objective?.chapter_id;
            if (typeof id === 'number' && Number.isSafeInteger(id) && byId.has(id) && !included.has(id)) {
                included.add(id);
                ordered.push(byId.get(id)!);
            }
        }
    }

    const rest = valid.filter((chapter) => !included.has(chapter.id)).sort((left, right) => left.id - right.id);
    return [...ordered, ...rest];
}

export interface ChapterNavigationProps {
    topicId: number;
    filters: Partial<KnowledgeFilters>;
    lessons: ChapterSummaryView[];
    activeChapterId: number | null;
    idPrefix: string;
}

function chapterTitle(chapter: ChapterSummaryView): string {
    return chapter.title?.trim() || chapter.objective?.trim() || 'Untitled chapter';
}

export function pickActiveSection(visible: ReadonlySet<string>, hash: string): string | null {
    const targeted = hash.startsWith('#') ? hash.slice(1) : hash;
    if ((SECTION_IDS as readonly string[]).includes(targeted) && visible.has(targeted)) {
        return targeted;
    }
    return SECTION_IDS.find((id) => visible.has(id)) ?? null;
}

export default function ChapterNavigation({
    topicId,
    filters,
    lessons,
    activeChapterId,
    idPrefix,
}: ChapterNavigationProps) {
    const visibleLessons = Array.isArray(lessons) ? lessons : [];
    const [openChapters, setOpenChapters] = useState<Record<number, boolean>>(() =>
        activeChapterId !== null ? { [activeChapterId]: true } : {},
    );
    const [activeSection, setActiveSection] = useState<string | null>(null);
    const lessonIds = visibleLessons.map((chapter) => chapter.id).join(',');

    useEffect(() => {
        if (activeChapterId === null) {
            return;
        }
        setOpenChapters((current) =>
            current[activeChapterId] === true ? current : { ...current, [activeChapterId]: true },
        );
    }, [activeChapterId]);

    useEffect(() => {
        if (activeChapterId === null || typeof window === 'undefined' || typeof document === 'undefined') {
            setActiveSection(null);
            return;
        }

        const chapterHeading = document.getElementById('handbook-chapter-heading');
        const scope: ParentNode = chapterHeading?.closest('article') ?? document;
        const initialHash = window.location.hash.slice(1);
        if (SECTION_IDS.includes(initialHash as (typeof SECTION_IDS)[number])) {
            setActiveSection(initialHash);
        }

        const sid = SECTION_IDS as readonly string[];
        const handleHashChange = () => {
            const hash = window.location.hash.slice(1);
            if (sid.includes(hash)) {
                setActiveSection(hash);
            }
        };
        window.addEventListener('hashchange', handleHashChange);

        const targets = SECTION_IDS.map((id) => scope.querySelector<HTMLElement>(`#${id}`)).filter(
            (element): element is HTMLElement => element !== null,
        );
        if (targets.length === 0 || typeof IntersectionObserver === 'undefined') {
            return () => window.removeEventListener('hashchange', handleHashChange);
        }

        const visible = new Set<string>();
        const observer = new IntersectionObserver(
            (entries) => {
                for (const entry of entries) {
                    if (entry.isIntersecting) {
                        visible.add(entry.target.id);
                    } else {
                        visible.delete(entry.target.id);
                    }
                }
                const next = pickActiveSection(visible, window.location.hash);
                if (next) {
                    setActiveSection(next);
                }
            },
            { rootMargin: '-12% 0px -70% 0px', threshold: 0 },
        );
        targets.forEach((target) => observer.observe(target));

        return () => {
            observer.disconnect();
            window.removeEventListener('hashchange', handleHashChange);
        };
    }, [activeChapterId, topicId, lessonIds]);

    if (visibleLessons.length === 0) {
        return null;
    }

    const topicPath = `/admin/knowledge-vault/topics/${topicId}`;
    const overviewHref = knowledgeHref(topicPath, filters);

    function toggleChapter(id: number) {
        setOpenChapters((current) => ({ ...current, [id]: current[id] !== true }));
    }

    function sectionHref(chapterId: number, sectionId: string): string {
        return `${knowledgeHref(topicPath, filters, { chapter: chapterId })}#${sectionId}`;
    }

    return (
        <nav aria-label="Chapters" className="vault-chapter-nav">
            <p className="vault-chapter-nav-title">Chapters</p>
            <Link
                href={overviewHref}
                aria-current={activeChapterId === null ? 'page' : undefined}
                className={cn('vault-chapter-link vault-chapter-overview', activeChapterId === null && 'is-active')}
            >
                <span className="vault-chapter-title">Subject overview</span>
            </Link>
            <ul className="vault-chapter-list">
                {visibleLessons.map((chapter) => {
                    const title = chapterTitle(chapter);
                    const active = chapter.id === activeChapterId;
                    const open = openChapters[chapter.id] === true;
                    const panelId = `${idPrefix}-chapter-${chapter.id}-sections`;
                    const buttonId = `${idPrefix}-chapter-${chapter.id}-disclosure`;
                    const chapterHref = `${knowledgeHref(topicPath, filters, { chapter: chapter.id })}#handbook-chapter-heading`;

                    return (
                        <li key={chapter.id} className="vault-chapter-item">
                            <div className="vault-chapter-row">
                                {active ? (
                                    <a
                                        href="#handbook-chapter-heading"
                                        aria-current="page"
                                        title={title}
                                        className="vault-chapter-link is-active"
                                    >
                                        <span className="vault-chapter-title">{title}</span>
                                    </a>
                                ) : (
                                    <Link href={chapterHref} title={title} className="vault-chapter-link">
                                        <span className="vault-chapter-title">{title}</span>
                                    </Link>
                                )}
                                <button
                                    type="button"
                                    id={buttonId}
                                    aria-expanded={open}
                                    aria-controls={panelId}
                                    aria-label={`${open ? 'Hide' : 'Show'} sections for ${title}`}
                                    className={cn('vault-chapter-disclosure', open && 'is-open')}
                                    onClick={() => toggleChapter(chapter.id)}
                                >
                                    <ChevronRight className="size-4" aria-hidden="true" />
                                </button>
                            </div>
                            <ul id={panelId} hidden={!open} className="vault-chapter-sections">
                                {SECTIONS.map((section) => {
                                    const sectionActive = active && activeSection === section.id;
                                    const className = cn('vault-chapter-section-link', sectionActive && 'is-active');
                                    return (
                                        <li key={section.id}>
                                            {active ? (
                                                <a
                                                    href={`#${section.id}`}
                                                    aria-current={sectionActive ? 'location' : undefined}
                                                    className={className}
                                                >
                                                    {section.label}
                                                </a>
                                            ) : (
                                                <Link
                                                    href={sectionHref(chapter.id, section.id)}
                                                    aria-current={sectionActive ? 'location' : undefined}
                                                    className={className}
                                                >
                                                    {section.label}
                                                </Link>
                                            )}
                                        </li>
                                    );
                                })}
                            </ul>
                        </li>
                    );
                })}
            </ul>
        </nav>
    );
}
