import { router } from '@inertiajs/react';
import { flexRender, type RowSelectionState } from '@tanstack/react-table';
import { getCoreRowModel, useLegacyTable } from '@tanstack/react-table/legacy';
import {
    ChevronDown,
    ListChecks,
    Loader2,
    MoreHorizontal,
    MousePointerClick,
    Pause,
    Pencil,
    Pin,
    Play,
    Plus,
    RefreshCw,
    Search,
    Settings2,
    Trash2,
    X,
} from 'lucide-react';
import { useCallback, useEffect, useRef, useState } from 'react';

import { ManualBrowserHelp, hasManualAuthMarker } from '@/components/admin/RemoteBrowserLink';
import AddSourceDialog from '@/components/admin/scheduled-scans/AddSourceDialog';
import GroupSettingsDialog from '@/components/admin/scheduled-scans/GroupSettingsDialog';
import GroupTagsDialog from '@/components/admin/scheduled-scans/GroupTagsDialog';
import GroupTitle from '@/components/admin/scheduled-scans/GroupTitle';
import PickerDialog from '@/components/admin/scheduled-scans/PickerDialog';
import PipelineDetailSheet from '@/components/admin/scan-map/PipelineDetailSheet';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Input } from '@/components/ui/input';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { describeScanInterval, formatScanInterval, scanPollSeconds } from '@/lib/scan-intervals';
import { cn, xsrfToken } from '@/lib/utils';
import type { DispatchCounts, ItemsPage, ScanSourceCard, ScheduledItemCard } from '@/types';

import { evaluationState, formatFetchedAt, formatTimeAgo, sourceColumns } from './columns';
import { groupDisplayName } from './group-name';

const kindLabel: Record<string, string> = { json: 'JSON', xml: 'XML', html: 'HTML' };

function domainOf(url: string): string {
    try {
        return new URL(url).host;
    } catch {
        return url;
    }
}

interface SourceGroupProps {
    source: ScanSourceCard;
    userId: number;
    serverMode?: boolean;
    remoteBrowserUrl?: string | null;
    evaluationsBlocked?: boolean;
    evaluationsBlockedLabel?: string;
    onChanged: () => void;
}

export default function SourceGroup({
    source,
    userId,
    serverMode = false,
    remoteBrowserUrl = null,
    evaluationsBlocked = false,
    evaluationsBlockedLabel,
    onChanged,
}: SourceGroupProps) {
    const [open, setOpen] = useState(() => !source.settings.start_folded);
    const [settingsOpen, setSettingsOpen] = useState(false);
    const [tagsOpen, setTagsOpen] = useState(false);
    const [query, setQuery] = useState('');
    const [debouncedQuery, setDebouncedQuery] = useState('');
    const [tab, setTab] = useState<'new' | 'evaluated'>('new');
    const [items, setItems] = useState<ScheduledItemCard[]>([]);
    const [page, setPage] = useState(0);
    const [lastPage, setLastPage] = useState(1);
    const [total, setTotal] = useState(source.fetched_count);
    const [loading, setLoading] = useState(false);
    const [refreshing, setRefreshing] = useState(false);
    const [sourceRefreshing, setSourceRefreshing] = useState(false);
    const lastFetchedAtRef = useRef(source.last_fetched_at);
    const [loadError, setLoadError] = useState<string | null>(null);
    const [actionError, setActionError] = useState<string | null>(null);
    const [busy, setBusy] = useState(false);
    const [evaluatingId, setEvaluatingId] = useState<number | null>(null);
    const [rowSelection, setRowSelection] = useState<RowSelectionState>({});
    const [detailId, setDetailId] = useState<number | null>(null);
    const [editOpen, setEditOpen] = useState(false);
    const [pickerOpen, setPickerOpen] = useState(false);
    const [faviconError, setFaviconError] = useState(false);
    const [editingName, setEditingName] = useState(false);
    const [evaluationTimeoutSeconds, setEvaluationTimeoutSeconds] = useState(300);
    const loadedForRef = useRef<string | null>(null);
    const loadedPageRef = useRef(0);
    const skipNextToggleRef = useRef(false);
    loadedPageRef.current = page;

    const evaluationTimeoutMs = evaluationTimeoutSeconds * 1000;
    const domain = domainOf(source.url);
    const displayName = groupDisplayName(source.name, domain);
    const totalCount = source.fetched_count + source.evaluated_count;
    const pinned = source.settings.pinned_at !== null;
    const scanIntervalMs = scanPollSeconds(source.settings.scan_interval_seconds) * 1000;
    const letter = domain.match(/[a-zA-Z]/)?.[0].toUpperCase() ?? '?';
    const selectedIds = items
        .filter(
            (item) =>
                rowSelection[String(item.id)] &&
                ['new', 'failed', 'stalled'].includes(evaluationState(item, evaluationTimeoutMs)),
        )
        .map((item) => item.id);
    const anyEvaluating = items.some((item) => evaluationState(item, evaluationTimeoutMs) === 'evaluating');

    const fetchItems = useCallback(
        async (pageNumber: number, q: string, activeTab: 'new' | 'evaluated'): Promise<ItemsPage> => {
            const params = new URLSearchParams({ page: String(pageNumber), q, tab: activeTab });
            const response = await fetch(`/admin/scheduled-scans/${source.id}/items?${params}`, {
                headers: { Accept: 'application/json' },
            });

            if (!response.ok) {
                throw new Error(`Could not load items (${response.status}).`);
            }

            const result = (await response.json()) as ItemsPage;
            setEvaluationTimeoutSeconds(result.evaluation_timeout_seconds);

            return result;
        },
        [source.id],
    );

    const refreshLoaded = useCallback(async () => {
        const pages = Math.max(loadedPageRef.current, 1);

        setRefreshing(true);

        try {
            const results = await Promise.all(
                Array.from({ length: pages }, (_, index) => fetchItems(index + 1, debouncedQuery, tab)),
            );
            const seen = new Set<number>();
            const merged: ScheduledItemCard[] = [];

            for (const result of results) {
                for (const row of result.data) {
                    if (!seen.has(row.id)) {
                        seen.add(row.id);
                        merged.push(row);
                    }
                }
            }

            const last = results[results.length - 1];
            setItems(merged);
            setTotal(last.total);
            setLastPage(last.last_page);
        } catch {
            // Keep the stale rows visible; the next poll retries.
        } finally {
            setRefreshing(false);
        }
    }, [fetchItems, debouncedQuery, tab]);

    const refreshRef = useRef(refreshLoaded);
    refreshRef.current = refreshLoaded;

    useEffect(() => {
        if (lastFetchedAtRef.current !== source.last_fetched_at) {
            lastFetchedAtRef.current = source.last_fetched_at;
            setSourceRefreshing(false);
        }
    }, [source.last_fetched_at]);

    useEffect(() => {
        const timeout = setTimeout(() => setDebouncedQuery(query.trim()), 300);

        return () => clearTimeout(timeout);
    }, [query]);

    useEffect(() => {
        if (!open) {
            return;
        }

        const key = `${source.id}:${debouncedQuery}:${tab}`;

        if (loadedForRef.current === key) {
            return;
        }

        let cancelled = false;
        setLoading(true);
        setLoadError(null);
        fetchItems(1, debouncedQuery, tab)
            .then((result) => {
                if (cancelled) {
                    return;
                }

                loadedForRef.current = key;
                setItems(result.data);
                setPage(1);
                setLastPage(result.last_page);
                setTotal(result.total);
                setRowSelection({});
            })
            .catch((reason: unknown) => {
                if (!cancelled) {
                    setLoadError(reason instanceof Error ? reason.message : 'Could not load items.');
                }
            })
            .finally(() => {
                if (!cancelled) {
                    setLoading(false);
                }
            });

        return () => {
            cancelled = true;
        };
    }, [open, debouncedQuery, source.id, fetchItems, tab]);

    useEffect(() => {
        if (!open || !anyEvaluating) {
            return;
        }

        const interval = setInterval(() => {
            void refreshRef.current();
        }, 5000);

        return () => clearInterval(interval);
    }, [open, anyEvaluating]);

    useEffect(() => {
        if (!open) {
            return;
        }

        const interval = setInterval(() => {
            void refreshRef.current();
        }, scanIntervalMs);

        return () => clearInterval(interval);
    }, [open, scanIntervalMs]);

    async function loadMore() {
        if (loading || page >= lastPage) {
            return;
        }

        setLoading(true);
        setLoadError(null);

        try {
            const result = await fetchItems(page + 1, debouncedQuery, tab);
            setItems((current) => {
                const seen = new Set(current.map((item) => item.id));

                return [...current, ...result.data.filter((item) => !seen.has(item.id))];
            });
            setPage(result.page);
            setLastPage(result.last_page);
            setTotal(result.total);
        } catch (reason) {
            setLoadError(reason instanceof Error ? reason.message : 'Could not load more items.');
        } finally {
            setLoading(false);
        }
    }

    async function evaluateIds(ids: number[]): Promise<DispatchCounts> {
        const response = await fetch('/admin/scheduled-scans/evaluate', {
            method: 'POST',
            headers: {
                Accept: 'application/json',
                'Content-Type': 'application/json',
                'X-XSRF-TOKEN': xsrfToken(),
            },
            body: JSON.stringify({ pipeline_ids: ids }),
        });

        if (!response.ok) {
            throw new Error(`Could not start evaluation (${response.status}).`);
        }

        return (await response.json()) as DispatchCounts;
    }

    function reportCounts(counts: DispatchCounts) {
        if (counts.failed > 0) {
            setActionError(
                `${counts.failed} posting${counts.failed === 1 ? '' : 's'} could not be queued for evaluation.`,
            );
        }
    }

    async function evaluateOne(id: number) {
        if (evaluatingId !== null) {
            return;
        }

        setEvaluatingId(id);
        setActionError(null);

        try {
            reportCounts(await evaluateIds([id]));
            await refreshLoaded();
            onChanged();
        } catch (reason) {
            setActionError(reason instanceof Error ? reason.message : 'Could not start evaluation.');
        } finally {
            setEvaluatingId(null);
        }
    }

    async function evaluateSelected() {
        if (busy || selectedIds.length === 0) {
            return;
        }

        const ids = selectedIds;
        setBusy(true);
        setActionError(null);

        try {
            reportCounts(await evaluateIds(ids));
            setRowSelection({});
            await refreshLoaded();
            onChanged();
        } catch (reason) {
            setActionError(reason instanceof Error ? reason.message : 'Could not start evaluation.');
        } finally {
            setBusy(false);
        }
    }

    async function evaluateAll() {
        if (busy) {
            return;
        }

        setBusy(true);
        setActionError(null);

        try {
            const response = await fetch(`/admin/scheduled-scans/${source.id}/evaluate-all`, {
                method: 'POST',
                headers: { Accept: 'application/json', 'X-XSRF-TOKEN': xsrfToken() },
            });

            if (!response.ok) {
                throw new Error(`Could not start evaluations (${response.status}).`);
            }

            reportCounts((await response.json()) as DispatchCounts);
            await refreshLoaded();
            onChanged();
        } catch (reason) {
            setActionError(reason instanceof Error ? reason.message : 'Could not start evaluations.');
        } finally {
            setBusy(false);
        }
    }

    async function toggleEnabled() {
        if (busy) {
            return;
        }

        setBusy(true);
        setActionError(null);

        try {
            const response = await fetch(`/admin/scheduled-scans/${source.id}`, {
                method: 'PATCH',
                headers: {
                    Accept: 'application/json',
                    'Content-Type': 'application/json',
                    'X-XSRF-TOKEN': xsrfToken(),
                },
                body: JSON.stringify({ enabled: !source.enabled }),
            });

            if (!response.ok) {
                throw new Error(`Could not ${source.enabled ? 'pause' : 'resume'} this source (${response.status}).`);
            }

            onChanged();
        } catch (reason) {
            setActionError(
                reason instanceof Error
                    ? reason.message
                    : `Could not ${source.enabled ? 'pause' : 'resume'} this source.`,
            );
        } finally {
            setBusy(false);
        }
    }

    async function togglePinned() {
        if (busy) {
            return;
        }

        setBusy(true);
        setActionError(null);

        try {
            const response = await fetch(`/admin/scheduled-scans/${source.id}/settings`, {
                method: 'PATCH',
                headers: {
                    Accept: 'application/json',
                    'Content-Type': 'application/json',
                    'X-XSRF-TOKEN': xsrfToken(),
                },
                body: JSON.stringify({
                    settings: {
                        start_folded: source.settings.start_folded,
                        tags: source.settings.tags,
                        pinned_at: pinned ? null : new Date().toISOString(),
                        scan_interval_seconds: source.settings.scan_interval_seconds,
                    },
                }),
            });

            if (!response.ok) {
                throw new Error(`Could not ${pinned ? 'unpin' : 'pin'} this group (${response.status}).`);
            }

            onChanged();
        } catch (reason) {
            setActionError(
                reason instanceof Error ? reason.message : `Could not ${pinned ? 'unpin' : 'pin'} this group.`,
            );
        } finally {
            setBusy(false);
        }
    }

    async function removeTag(tag: string) {
        if (busy) {
            return;
        }

        setBusy(true);
        setActionError(null);

        try {
            const response = await fetch(`/admin/scheduled-scans/${source.id}/settings`, {
                method: 'PATCH',
                headers: {
                    Accept: 'application/json',
                    'Content-Type': 'application/json',
                    'X-XSRF-TOKEN': xsrfToken(),
                },
                body: JSON.stringify({
                    settings: {
                        start_folded: source.settings.start_folded,
                        tags: source.settings.tags.filter((existing) => existing !== tag),
                        pinned_at: source.settings.pinned_at,
                        scan_interval_seconds: source.settings.scan_interval_seconds,
                    },
                }),
            });

            if (!response.ok) {
                throw new Error(`Could not remove the ${tag} tag (${response.status}).`);
            }

            onChanged();
        } catch (reason) {
            setActionError(reason instanceof Error ? reason.message : `Could not remove the ${tag} tag.`);
        } finally {
            setBusy(false);
        }
    }

    function deleteGroup() {
        if (
            !window.confirm(`Delete ${displayName} and all its gathered postings? This permanently removes the group.`)
        ) {
            return;
        }

        router.delete(`/admin/scheduled-scans/${source.id}`, { preserveScroll: true });
    }

    const table = useLegacyTable({
        columns: sourceColumns(
            {
                onEvaluate: (id) => void evaluateOne(id),
                onView: (id) => setDetailId(id),
                evaluationsBlocked,
            },
            source.mapping?.metadata ?? null,
            evaluationTimeoutMs,
            tab === 'evaluated',
        ),
        data: items,
        getCoreRowModel: getCoreRowModel(),
        getRowId: (row) => String(row.id),
        state: { rowSelection },
        onRowSelectionChange: setRowSelection,
    });

    const shownError = actionError ?? loadError;
    const pausedTitle = !source.enabled ? 'Resume this source first' : undefined;

    function toggleOpen() {
        const selection = window.getSelection();

        if (selection && !selection.isCollapsed) {
            return;
        }

        setOpen((value) => !value);
    }

    function handleHeaderClick() {
        if (skipNextToggleRef.current) {
            skipNextToggleRef.current = false;
            return;
        }

        toggleOpen();
    }

    return (
        <section className="overflow-hidden rounded-xl border bg-card text-card-foreground shadow">
            <div
                className="flex items-stretch gap-2 pr-3 sm:pr-4"
                onMouseDownCapture={() => {
                    skipNextToggleRef.current = false;
                }}
            >
                <div
                    role="button"
                    tabIndex={0}
                    onClick={handleHeaderClick}
                    onKeyDown={(event) => {
                        if (event.target !== event.currentTarget) {
                            return;
                        }

                        if (event.key === 'Enter' || event.key === ' ') {
                            event.preventDefault();
                            toggleOpen();
                        }
                    }}
                    aria-expanded={open}
                    aria-label={`${open ? 'Collapse' : 'Expand'} ${displayName}`}
                    className="flex min-w-0 flex-1 cursor-pointer items-center gap-3 p-3 text-left transition-colors hover:bg-muted/60 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none sm:p-4"
                >
                    <span className="relative shrink-0">
                        {faviconError ? (
                            <span
                                aria-hidden="true"
                                className="flex size-8 items-center justify-center rounded-md bg-muted text-sm font-semibold"
                            >
                                {letter}
                            </span>
                        ) : (
                            <img
                                src={`/admin/scheduled-scans/${source.id}/favicon`}
                                alt=""
                                className="size-8 rounded-md object-cover"
                                onError={() => setFaviconError(true)}
                            />
                        )}
                        {editingName && (
                            <span
                                aria-hidden="true"
                                className="absolute -right-1 -bottom-1 flex size-4 items-center justify-center rounded-full bg-card text-muted-foreground shadow-sm ring-1 ring-border"
                            >
                                <Pencil className="size-2.5" />
                            </span>
                        )}
                    </span>
                    <span className="min-w-0 flex-1">
                        <span className="flex flex-nowrap items-center gap-2">
                            <GroupTitle
                                sourceId={source.id}
                                name={source.name}
                                domain={domain}
                                onEditingChange={setEditingName}
                                onCommitByBlur={() => {
                                    skipNextToggleRef.current = true;
                                }}
                                onSaved={onChanged}
                                onError={setActionError}
                            />
                            {source.kind && (
                                <Badge variant="secondary" className="shrink-0">
                                    {kindLabel[source.kind] ?? source.kind}
                                </Badge>
                            )}
                            <Badge
                                variant="outline"
                                className="shrink-0"
                                title={`${describeScanInterval(source.settings.scan_interval_seconds)} · manual refresh is unaffected`}
                            >
                                Every {formatScanInterval(source.settings.scan_interval_seconds)}
                            </Badge>
                            {!source.has_mapping && (
                                <Badge variant="outline" className="shrink-0">
                                    Structure not learned
                                </Badge>
                            )}
                            {!source.enabled && (
                                <Badge variant="outline" className="shrink-0">
                                    Paused
                                </Badge>
                            )}
                            <span className="flex shrink-0 items-center gap-1.5 text-xs text-muted-foreground">
                                {source.fresh_count > 0 && (
                                    <span
                                        className="size-1.5 shrink-0 rounded-full bg-amber-500"
                                        title="New in the last hour"
                                    />
                                )}
                                {source.fresh_count} New / Total {totalCount}
                            </span>
                            {(sourceRefreshing || (refreshing && items.length > 0)) && (
                                <Loader2
                                    className="size-3.5 shrink-0 animate-spin text-muted-foreground"
                                    aria-label="Updating"
                                />
                            )}
                            <Button
                                type="button"
                                variant="ghost"
                                size="icon"
                                className="size-6 shrink-0"
                                aria-label="Edit tags"
                                onClick={(event) => {
                                    event.stopPropagation();
                                    setTagsOpen(true);
                                }}
                                onKeyDown={(event) => event.stopPropagation()}
                            >
                                <Plus className="size-3.5" />
                            </Button>
                            <Button
                                type="button"
                                variant="ghost"
                                size="icon"
                                className={cn(
                                    'size-6 shrink-0',
                                    pinned &&
                                        'bg-amber-500/10 text-amber-600 hover:bg-amber-500/20 hover:text-amber-700 dark:text-amber-400',
                                )}
                                aria-pressed={pinned}
                                aria-label={pinned ? 'Unpin group' : 'Pin group'}
                                title={pinned ? 'Unpin group' : 'Pin group'}
                                disabled={busy}
                                onClick={(event) => {
                                    event.stopPropagation();
                                    void togglePinned();
                                }}
                                onKeyDown={(event) => event.stopPropagation()}
                            >
                                <Pin className="size-3.5" fill={pinned ? 'currentColor' : 'none'} />
                            </Button>
                        </span>
                        {source.settings.tags.length > 0 && (
                            <span className="mt-1 flex flex-wrap items-center gap-2">
                                {source.settings.tags.map((tag) => (
                                    <Badge key={tag} variant="outline" className="gap-1.5">
                                        <span className="size-1.5 shrink-0 rounded-full bg-sky-500" />
                                        {tag}
                                        <button
                                            type="button"
                                            disabled={busy}
                                            onClick={(event) => {
                                                event.stopPropagation();
                                                void removeTag(tag);
                                            }}
                                            onKeyDown={(event) => event.stopPropagation()}
                                            aria-label={`Remove ${tag}`}
                                            className="rounded-full p-0.5 hover:bg-muted"
                                        >
                                            <X className="size-3" />
                                        </button>
                                    </Badge>
                                ))}
                            </span>
                        )}
                        <span className="block truncate text-xs text-muted-foreground" title={source.url}>
                            {source.url}
                        </span>
                        {source.last_error ? (
                            <span className="block truncate text-xs text-destructive" title={source.last_error}>
                                {source.last_error}
                            </span>
                        ) : source.last_fetched_at ? (
                            <span
                                className="block truncate text-xs text-muted-foreground"
                                title={formatFetchedAt(source.last_fetched_at)}
                            >
                                Last checked <strong>{formatTimeAgo(source.last_fetched_at)}</strong>
                            </span>
                        ) : (
                            <span className="block truncate text-xs text-muted-foreground">Not fetched yet</span>
                        )}
                    </span>
                    <ChevronDown
                        className={cn(
                            'size-4 shrink-0 text-muted-foreground transition-transform',
                            open && 'rotate-180',
                        )}
                    />
                </div>

                <div className="flex items-center">
                    <DropdownMenu>
                        <DropdownMenuTrigger asChild>
                            <Button
                                variant="ghost"
                                size="icon"
                                className="size-8 shrink-0"
                                aria-label={`Actions for ${displayName}`}
                            >
                                <MoreHorizontal />
                            </Button>
                        </DropdownMenuTrigger>
                        <DropdownMenuContent align="end">
                            <DropdownMenuItem disabled={busy} onSelect={() => setEditOpen(true)}>
                                <Pencil /> Edit URL
                            </DropdownMenuItem>
                            <DropdownMenuItem
                                disabled={!source.enabled || busy}
                                title={pausedTitle}
                                onSelect={() => {
                                    setSourceRefreshing(true);
                                    window.setTimeout(() => setSourceRefreshing(false), 60_000);
                                    router.post(
                                        `/admin/scheduled-scans/${source.id}/refresh`,
                                        {},
                                        { preserveScroll: true },
                                    );
                                }}
                            >
                                <RefreshCw /> Refresh now
                            </DropdownMenuItem>
                            <DropdownMenuItem disabled={busy} onSelect={() => setPickerOpen(true)}>
                                <MousePointerClick /> Pick fields…
                            </DropdownMenuItem>
                            <DropdownMenuItem
                                disabled={busy || source.fetched_count === 0 || evaluationsBlocked}
                                title={
                                    evaluationsBlocked
                                        ? 'Finish setup or configure AI first'
                                        : source.fetched_count === 0
                                          ? 'No new postings to evaluate'
                                          : undefined
                                }
                                onSelect={() => void evaluateAll()}
                            >
                                <ListChecks /> Evaluate all new
                            </DropdownMenuItem>
                            <DropdownMenuSeparator />
                            <DropdownMenuItem disabled={busy} onSelect={() => setSettingsOpen(true)}>
                                <Settings2 /> Settings
                            </DropdownMenuItem>
                            <DropdownMenuItem disabled={busy} onSelect={() => void toggleEnabled()}>
                                {source.enabled ? <Pause /> : <Play />}
                                {source.enabled ? 'Pause' : 'Resume'}
                            </DropdownMenuItem>
                            <DropdownMenuItem variant="destructive" disabled={busy} onSelect={deleteGroup}>
                                <Trash2 /> Delete group
                            </DropdownMenuItem>
                        </DropdownMenuContent>
                    </DropdownMenu>
                </div>
            </div>

            {shownError && (
                <p
                    role="alert"
                    className="mx-3 mt-3 rounded-md bg-destructive/10 px-3 py-2 text-sm text-destructive sm:mx-4"
                >
                    {shownError}
                </p>
            )}

            {serverMode && source.last_error && hasManualAuthMarker(source.last_error) && (
                <div className="border-t px-3 pt-3 sm:px-4">
                    <ManualBrowserHelp
                        situation="sign_in"
                        serverMode={serverMode}
                        remoteBrowserUrl={remoteBrowserUrl}
                        siteUrl={source.url}
                    />
                </div>
            )}

            {open && (
                <div className="space-y-3 border-t px-3 pt-3 pb-4 sm:px-4">
                    {!source.has_mapping && (
                        <div className="flex flex-wrap items-center gap-3 rounded-md bg-muted px-3 py-2" role="status">
                            <p className="text-sm">Fields not picked yet — this source isn’t gathering.</p>
                            <Button size="sm" onClick={() => setPickerOpen(true)}>
                                <MousePointerClick /> Pick fields…
                            </Button>
                        </div>
                    )}

                    <div className="relative max-w-sm">
                        <Search className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
                        <Input
                            value={query}
                            onChange={(event) => setQuery(event.target.value)}
                            placeholder="Search title, company, URL…"
                            aria-label={`Search ${tab} items from ${domain}`}
                            className="pl-8"
                        />
                    </div>

                    <div className="flex gap-2">
                        <Button
                            type="button"
                            size="sm"
                            variant={tab === 'new' ? 'secondary' : 'ghost'}
                            onClick={() => setTab('new')}
                            aria-pressed={tab === 'new'}
                        >
                            New · {source.fetched_count}
                        </Button>
                        <Button
                            type="button"
                            size="sm"
                            variant={tab === 'evaluated' ? 'secondary' : 'ghost'}
                            onClick={() => setTab('evaluated')}
                            aria-pressed={tab === 'evaluated'}
                        >
                            Evaluated · {source.evaluated_count}
                        </Button>
                    </div>

                    {selectedIds.length > 0 && (
                        <div className="flex flex-wrap items-center gap-2 rounded-md bg-muted px-3 py-2" role="status">
                            <span className="text-sm">{selectedIds.length} selected</span>
                            <Button
                                size="sm"
                                disabled={busy || evaluationsBlocked}
                                title={evaluationsBlocked ? 'Finish setup or configure AI first' : undefined}
                                onClick={() => void evaluateSelected()}
                            >
                                {busy ? <Loader2 className="animate-spin" /> : <Play />}
                                Evaluate selected ({selectedIds.length})
                            </Button>
                            <Button
                                size="sm"
                                variant="ghost"
                                onClick={() => setRowSelection({})}
                                aria-label="Clear selection"
                            >
                                <X />
                            </Button>
                        </div>
                    )}

                    {loading && items.length === 0 ? (
                        <p className="flex items-center gap-2 py-6 text-sm text-muted-foreground">
                            <Loader2 className="animate-spin" /> Loading…
                        </p>
                    ) : items.length === 0 ? (
                        <p className="py-6 text-sm text-muted-foreground">
                            {debouncedQuery
                                ? 'No postings match your search.'
                                : tab === 'evaluated'
                                  ? 'No evaluated postings yet — they appear here after evaluation.'
                                  : 'No new postings yet — they appear here as this source is fetched.'}
                        </p>
                    ) : (
                        <>
                            <Table className="min-w-[1240px]">
                                <TableHeader>
                                    {table.getHeaderGroups().map((headerGroup) => (
                                        <TableRow key={headerGroup.id}>
                                            {headerGroup.headers.map((header) => (
                                                <TableHead key={header.id}>
                                                    {header.isPlaceholder
                                                        ? null
                                                        : flexRender(
                                                              header.column.columnDef.header,
                                                              header.getContext(),
                                                          )}
                                                </TableHead>
                                            ))}
                                        </TableRow>
                                    ))}
                                </TableHeader>
                                <TableBody>
                                    {table.getRowModel().rows.map((row) => (
                                        <TableRow
                                            key={row.id}
                                            data-state={row.getIsSelected() ? 'selected' : undefined}
                                            className={cn(
                                                'cursor-pointer',
                                                (row.original.status === 'evaluated' || row.original.evaluated_at) &&
                                                    'bg-emerald-50/20 dark:bg-emerald-950/20',
                                            )}
                                            onClick={() => setDetailId(row.original.id)}
                                        >
                                            {row.getVisibleCells().map((cell) => (
                                                <TableCell key={cell.id}>
                                                    {flexRender(cell.column.columnDef.cell, cell.getContext())}
                                                </TableCell>
                                            ))}
                                        </TableRow>
                                    ))}
                                </TableBody>
                            </Table>

                            <div className="flex flex-col items-center gap-2">
                                <p className="text-xs text-muted-foreground">
                                    Showing {items.length} of {total}
                                </p>
                                {page < lastPage && (
                                    <Button
                                        variant="outline"
                                        className="w-1/3 min-w-36"
                                        onClick={() => void loadMore()}
                                        disabled={loading}
                                    >
                                        {loading && <Loader2 className="animate-spin" />}
                                        Load more
                                    </Button>
                                )}
                            </div>
                        </>
                    )}
                </div>
            )}

            <AddSourceDialog open={editOpen} onOpenChange={setEditOpen} source={source} onSaved={onChanged} />
            <GroupTagsDialog source={source} open={tagsOpen} onOpenChange={setTagsOpen} onSaved={() => onChanged()} />
            <GroupSettingsDialog
                source={source}
                open={settingsOpen}
                onOpenChange={setSettingsOpen}
                onSaved={(settings) => {
                    setOpen(!settings.start_folded);
                    onChanged();
                }}
            />

            <PickerDialog
                open={pickerOpen}
                onOpenChange={setPickerOpen}
                source={source}
                onSaved={() => {
                    void refreshLoaded();
                    onChanged();
                }}
            />

            <PipelineDetailSheet
                pipelineId={detailId}
                userId={userId}
                hasActiveRun={false}
                serverMode={serverMode}
                remoteBrowserUrl={remoteBrowserUrl}
                applyBlocked={evaluationsBlocked}
                applyBlockedLabel={evaluationsBlockedLabel}
                open={detailId !== null}
                onEvaluate={(id) => evaluateOne(id)}
                evaluating={evaluatingId !== null && evaluatingId === detailId}
                onOpenChange={(next) => {
                    if (!next) {
                        setDetailId(null);
                    }
                }}
            />
        </section>
    );
}
