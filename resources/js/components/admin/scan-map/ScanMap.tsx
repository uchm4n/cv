import { Link, router, usePage } from '@inertiajs/react';
import { ChevronLeft, ChevronRight, Plus } from 'lucide-react';
import { useEffect, useState } from 'react';

import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { useScanRuns } from '@/hooks/useScanRuns';
import type { CvOption, ScanMapData, ScanRunCard, ScanView, SharedData } from '@/types';

import DayView from './DayView';
import MobileScanMap from './MobileScanMap';
import MonthView from './MonthView';
import PipelineDetailSheet from './PipelineDetailSheet';
import ScanDialog from './ScanDialog';
import ScanRunStrip from './ScanRunStrip';
import WeekView from './WeekView';
import { formatDateParam, initialCalendarDate, parseDateParam, shiftDate, viewRange } from './helpers';

interface ScanMapProps {
    scanMap: ScanMapData;
    scanRuns: ScanRunCard[];
    cvOptions: CvOption[];
    activeBaseCvId: number | null;
    userId: number;
    scanBlocked?: 'setup' | 'ai' | null;
    onScanFinished: () => void;
}

const dayFormat = new Intl.DateTimeFormat(undefined, {
    weekday: 'short',
    month: 'short',
    day: 'numeric',
    year: 'numeric',
});
const monthFormat = new Intl.DateTimeFormat(undefined, { month: 'long', year: 'numeric' });
const shortDayFormat = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });

function rangeLabel(view: ScanView, date: Date): string {
    if (view === 'month') {
        return monthFormat.format(date);
    }

    if (view === 'week') {
        const { from, to } = viewRange('week', date);
        const end = new Date(to);
        end.setDate(end.getDate() - 1);

        return `${shortDayFormat.format(from)} – ${shortDayFormat.format(end)}`;
    }

    return dayFormat.format(date);
}

export default function ScanMap({
    scanMap,
    scanRuns,
    cvOptions,
    activeBaseCvId,
    userId,
    scanBlocked = null,
    onScanFinished,
}: ScanMapProps) {
    const [view, setView] = useState<ScanView>(scanMap.view);
    const [date, setDate] = useState(() => parseDateParam(scanMap.date));
    const [selectedPipelineId, setSelectedPipelineId] = useState<number | null>(null);
    const [scanOpen, setScanOpen] = useState(false);
    const { serverMode, remoteBrowserUrl } = usePage<SharedData>().props;
    const { runs, hasActiveRun } = useScanRuns(scanRuns, userId, onScanFinished);

    useEffect(() => {
        const pipeline = new URLSearchParams(window.location.search).get('pipeline');
        if (pipeline && /^\d+$/.test(pipeline)) {
            setSelectedPipelineId(Number(pipeline));
        }
    }, []);

    useEffect(() => {
        setView(scanMap.view);

        if (scanMap.date_provided) {
            setDate(parseDateParam(scanMap.date));
        }
    }, [scanMap.view, scanMap.date, scanMap.date_provided]);

    useEffect(() => {
        if (!scanMap.date_provided) {
            setDate(initialCalendarDate(false, scanMap.date));
        }
    }, [scanMap.date, scanMap.date_provided]);

    useEffect(() => {
        const { from, to } = viewRange(view, date);

        if (Date.parse(scanMap.from) === from.getTime() && Date.parse(scanMap.to) === to.getTime()) {
            return;
        }

        router.get(
            '/admin',
            {
                view,
                date: formatDateParam(date),
                from: from.toISOString(),
                to: to.toISOString(),
            },
            {
                preserveState: true,
                preserveScroll: true,
                only: ['scan_map', 'stats', 'assistant_messages', 'assistant_has_more'],
            },
        );
    }, [view, date, scanMap.from, scanMap.to]);

    function selectPipeline(pipelineId: number) {
        setSelectedPipelineId(pipelineId);
    }

    function showDay(day: Date) {
        setView('day');
        setDate(day);
    }

    return (
        <Card>
            <CardHeader className="gap-3">
                <div className="flex flex-wrap items-start justify-between gap-3">
                    <div>
                        <CardTitle>Time-Based Scan Map</CardTitle>
                        <CardDescription>When jobs entered the pipeline, by source.</CardDescription>
                    </div>
                    <Tabs value={view} onValueChange={(value) => setView(value as ScanView)}>
                        <TabsList>
                            <TabsTrigger value="day">Day</TabsTrigger>
                            <TabsTrigger value="week">Week</TabsTrigger>
                            <TabsTrigger value="month">Month</TabsTrigger>
                        </TabsList>
                    </Tabs>
                </div>
                <div className="flex flex-wrap items-center gap-2">
                    <Button
                        variant="outline"
                        size="icon"
                        aria-label={`Previous ${view}`}
                        onClick={() => setDate(shiftDate(view, date, -1))}
                    >
                        <ChevronLeft />
                    </Button>
                    <Button
                        variant="outline"
                        size="icon"
                        aria-label={`Next ${view}`}
                        onClick={() => setDate(shiftDate(view, date, 1))}
                    >
                        <ChevronRight />
                    </Button>
                    <Button variant="outline" size="sm" onClick={() => setDate(new Date())}>
                        Today
                    </Button>
                    <p className="text-sm font-medium">{rangeLabel(view, date)}</p>
                    <div className="ml-auto flex items-center gap-2">
                        <span className="text-xs text-muted-foreground">
                            {scanMap.entries.length} pipeline{scanMap.entries.length === 1 ? '' : 's'}
                        </span>
                        {cvOptions.length === 0 ? (
                            <Button asChild size="sm" variant="outline">
                                <Link href="/admin/cv/create">Create CV profile</Link>
                            </Button>
                        ) : scanBlocked ? (
                            <>
                                <Button
                                    size="sm"
                                    disabled
                                    title={
                                        scanBlocked === 'ai' ? 'Configure an AI provider first' : 'Finish setup first'
                                    }
                                >
                                    <Plus />
                                    New scan
                                </Button>
                                <Link
                                    href="/admin/onboarding"
                                    className="text-sm font-medium text-primary hover:underline"
                                >
                                    {scanBlocked === 'ai' ? 'Configure AI' : 'Continue setup'}
                                </Link>
                            </>
                        ) : (
                            <Button
                                size="sm"
                                onClick={() => setScanOpen(true)}
                                disabled={hasActiveRun}
                                title={hasActiveRun ? 'A scan is already running' : undefined}
                            >
                                <Plus />
                                New scan
                            </Button>
                        )}
                    </div>
                </div>
                <ScanRunStrip runs={runs} serverMode={serverMode} remoteBrowserUrl={remoteBrowserUrl} />
            </CardHeader>
            <CardContent>
                <div className="hidden lg:block">
                    {view === 'month' && <MonthView scanMap={scanMap} onSelect={selectPipeline} onMore={showDay} />}
                    {view === 'week' && <WeekView scanMap={scanMap} onSelect={selectPipeline} />}
                    {view === 'day' && (
                        <DayView
                            scanMap={scanMap}
                            onSelect={selectPipeline}
                            onToday={() => showDay(new Date())}
                            onWeek={() => setView('week')}
                        />
                    )}
                </div>
                <div className="lg:hidden">
                    <MobileScanMap
                        key={`${view}:${scanMap.date}`}
                        view={view}
                        scanMap={scanMap}
                        onSelect={selectPipeline}
                        onToday={() => showDay(new Date())}
                        onWeek={() => setView('week')}
                    />
                </div>
            </CardContent>

            <PipelineDetailSheet
                pipelineId={selectedPipelineId}
                userId={userId}
                hasActiveRun={hasActiveRun}
                serverMode={serverMode}
                remoteBrowserUrl={remoteBrowserUrl}
                applyBlocked={scanBlocked !== null}
                applyBlockedLabel={scanBlocked === 'ai' ? 'Configure AI' : 'Continue setup'}
                open={selectedPipelineId !== null}
                onOpenChange={(open) => {
                    if (!open) {
                        setSelectedPipelineId(null);
                    }
                }}
            />

            <ScanDialog
                key={activeBaseCvId ?? 'unselected'}
                open={scanOpen}
                onOpenChange={setScanOpen}
                cvOptions={cvOptions}
                activeBaseCvId={activeBaseCvId}
                hasActiveRun={hasActiveRun}
            />
        </Card>
    );
}
