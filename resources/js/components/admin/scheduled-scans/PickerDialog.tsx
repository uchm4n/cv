import { Check, ChevronDown, ChevronRight, Loader2, MousePointerClick, X } from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';

import { Badge } from '@/components/ui/badge';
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
import { cn, xsrfToken } from '@/lib/utils';
import type {
    FieldMapping,
    MappingFieldName,
    PickerPreview,
    PickerSession,
    ScanSourceCard,
    SourceMapping,
} from '@/types';

import MetadataValues from './MetadataValues';
import { buildMapping, type Pick, restoreDraft } from './picker-draft';

interface PickerDialogProps {
    open: boolean;
    onOpenChange: (open: boolean) => void;
    source: ScanSourceCard;
    onSaved: () => void;
}

const KIND_LABEL: Record<string, string> = { html: 'HTML page', json: 'JSON', xml: 'XML' };

const STANDARD_FIELDS: { key: MappingFieldName; label: string }[] = [
    { key: 'title', label: 'Title' },
    { key: 'url', label: 'URL' },
    { key: 'description', label: 'Description' },
    { key: 'company', label: 'Company' },
    { key: 'location', label: 'Location' },
    { key: 'salary', label: 'Price' },
    { key: 'posted_at', label: 'Posted' },
    { key: 'employment_type', label: 'Employment' },
    { key: 'apply_url', label: 'Apply URL' },
];

const LIST_FIELD = 'list';

interface PickerMessage {
    type: string;
    selector: string;
    matchIndex: number;
    text: string;
    href: string | null;
    linkSelector: string | null;
    linkMatchIndex: number;
    matchCount: number;
    listSelector: string | null;
    listText: string | null;
    listMatchCount: number;
    listLinkSelector: string | null;
    listLinkMatchIndex: number;
    listHref: string | null;
}

async function postJson<T>(url: string, body: unknown, signal?: AbortSignal): Promise<T> {
    const response = await fetch(url, {
        signal,
        method: 'POST',
        headers: { Accept: 'application/json', 'Content-Type': 'application/json', 'X-XSRF-TOKEN': xsrfToken() },
        body: JSON.stringify(body),
    });

    if (!response.ok) {
        const error = (await response.json().catch(() => null)) as { message?: string } | null;
        throw new Error(error?.message ?? `Request failed (${response.status})`);
    }

    return response.json() as Promise<T>;
}

function escapePointer(segment: string | number): string {
    return String(segment).replace(/~/g, '~0').replace(/\//g, '~1');
}

function toPointer(segments: (string | number)[]): string {
    return segments.length === 0 ? '' : `/${segments.map(escapePointer).join('/')}`;
}

function previewText(value: unknown): string {
    if (typeof value === 'string') return value.slice(0, 160);
    if (typeof value === 'number' || typeof value === 'boolean') return String(value);
    if (Array.isArray(value)) return `[${value.length} items]`;
    if (value !== null && typeof value === 'object') return `{${Object.keys(value).length} keys}`;
    return 'null';
}

// --- JSON tree ---

function JsonNodeView({
    value,
    segments,
    depth,
    expanded,
    onToggle,
    onPick,
}: {
    value: unknown;
    segments: (string | number)[];
    depth: number;
    expanded: Set<string>;
    onToggle: (key: string) => void;
    onPick: (segments: (string | number)[], value: unknown) => void;
}) {
    const pathKey = toPointer(segments) || '$';
    const isArray = Array.isArray(value);
    const isObject = value !== null && typeof value === 'object' && !isArray;
    const isContainer = isArray || isObject;
    const open = expanded.has(pathKey) || depth <= 1;
    const label = segments.length === 0 ? '$' : String(segments[segments.length - 1]);

    return (
        <div>
            <div
                className={cn(
                    'flex items-center gap-1 rounded px-1 py-0.5 hover:bg-muted/60',
                    !isObject && 'cursor-pointer',
                )}
                style={{ paddingLeft: `${depth * 14 + 4}px` }}
                onClick={() => {
                    if (!isObject) onPick(segments, value);
                }}
            >
                {isContainer ? (
                    <button
                        type="button"
                        aria-label={open ? 'Collapse' : 'Expand'}
                        className="shrink-0"
                        onClick={(event) => {
                            event.stopPropagation();
                            onToggle(pathKey);
                        }}
                    >
                        {open ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
                    </button>
                ) : (
                    <span className="w-3.5 shrink-0" />
                )}
                <span className="font-medium">{label}</span>
                <span className="truncate text-muted-foreground">{previewText(value)}</span>
                {isArray && (
                    <span className="truncate text-xs text-muted-foreground">
                        — click “List item” mode then this array
                    </span>
                )}
            </div>
            {isContainer && open && (
                <div>
                    {isArray &&
                        (value as unknown[])
                            .slice(0, 20)
                            .map((childValue, index) => (
                                <JsonNodeView
                                    key={index}
                                    value={childValue}
                                    segments={[...segments, index]}
                                    depth={depth + 1}
                                    expanded={expanded}
                                    onToggle={onToggle}
                                    onPick={onPick}
                                />
                            ))}
                    {isObject &&
                        Object.entries(value as Record<string, unknown>).map(([key, childValue]) => (
                            <JsonNodeView
                                key={key}
                                value={childValue}
                                segments={[...segments, key]}
                                depth={depth + 1}
                                expanded={expanded}
                                onToggle={onToggle}
                                onPick={onPick}
                            />
                        ))}
                    {isArray && (value as unknown[]).length > 20 && (
                        <p
                            className="text-xs text-muted-foreground"
                            style={{ paddingLeft: `${(depth + 1) * 14 + 18}px` }}
                        >
                            … and {(value as unknown[]).length - 20} more items
                        </p>
                    )}
                </div>
            )}
        </div>
    );
}

// --- XML tree ---

interface XmlNodeData {
    name: string;
    attributes: Record<string, string>;
    text: string;
    children: XmlNodeData[];
}

function toXmlTree(element: Element): XmlNodeData {
    const attributes: Record<string, string> = {};
    for (let i = 0; i < element.attributes.length; i++) {
        const attr = element.attributes[i];
        attributes[attr.name] = attr.value;
    }

    const text = [...element.childNodes]
        .filter((node) => node.nodeType === Node.TEXT_NODE)
        .map((node) => node.textContent ?? '')
        .join(' ')
        .trim()
        .replace(/\s+/g, ' ');

    return {
        name: element.tagName.toLowerCase(),
        attributes,
        text,
        children: [...element.children].map(toXmlTree),
    };
}

function XmlNodeView({
    node,
    segments,
    depth,
    expanded,
    onToggle,
    onPickElement,
    onPickAttr,
}: {
    node: XmlNodeData;
    segments: string[];
    depth: number;
    expanded: Set<string>;
    onToggle: (key: string) => void;
    onPickElement: (segments: string[], node: XmlNodeData) => void;
    onPickAttr: (path: string, attr: string, text: string) => void;
}) {
    const pathKey = segments.join('/');
    const open = expanded.has(pathKey) || depth <= 1;
    const attrNames = Object.keys(node.attributes);

    return (
        <div>
            <div
                className="flex cursor-pointer items-center gap-1 rounded px-1 py-0.5 hover:bg-muted/60"
                style={{ paddingLeft: `${depth * 14 + 4}px` }}
                onClick={() => onPickElement(segments, node)}
            >
                {node.children.length > 0 || attrNames.length > 0 ? (
                    <button
                        type="button"
                        aria-label={open ? 'Collapse' : 'Expand'}
                        className="shrink-0"
                        onClick={(event) => {
                            event.stopPropagation();
                            onToggle(pathKey);
                        }}
                    >
                        {open ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
                    </button>
                ) : (
                    <span className="w-3.5 shrink-0" />
                )}
                <span className="font-medium">‹{node.name}›</span>
                <span className="truncate text-muted-foreground">{node.text.slice(0, 120)}</span>
            </div>
            {open && (
                <div>
                    {attrNames.map((attr) => (
                        <button
                            key={attr}
                            type="button"
                            className="block w-full truncate rounded px-1 py-0.5 text-left text-muted-foreground hover:bg-muted/60"
                            style={{ paddingLeft: `${(depth + 1) * 14 + 18}px` }}
                            onClick={() => onPickAttr(pathKey, attr, node.attributes[attr])}
                        >
                            @{attr} = “{node.attributes[attr].slice(0, 80)}”
                        </button>
                    ))}
                    {node.children.map((child, index) => (
                        <XmlNodeView
                            key={`${child.name}-${index}`}
                            node={child}
                            segments={[...segments, child.name]}
                            depth={depth + 1}
                            expanded={expanded}
                            onToggle={onToggle}
                            onPickElement={onPickElement}
                            onPickAttr={onPickAttr}
                        />
                    ))}
                </div>
            )}
        </div>
    );
}

export default function PickerDialog(props: PickerDialogProps) {
    return props.open ? <PickerEditor key={`${props.source.id}:${props.source.url}`} {...props} /> : null;
}

function PickerEditor({ open, onOpenChange, source, onSaved }: PickerDialogProps) {
    const [initial] = useState(() => ({
        ...restoreDraft(source.mapping),
        kind: source.kind,
        savedKind: source.mapping?.kind,
    }));
    const [restarted, setRestarted] = useState(false);
    const [attempt, setAttempt] = useState(0);
    const [session, setSession] = useState<PickerSession | null>(null);
    const [sessionLoading, setSessionLoading] = useState(false);
    const [sessionError, setSessionError] = useState<string | null>(null);
    const [activeField, setActiveField] = useState<string>(LIST_FIELD);
    const [picks, setPicks] = useState(initial.picks);
    const [metaKeys, setMetaKeys] = useState(initial.metaKeys);
    const [newMetaKey, setNewMetaKey] = useState('');
    const [keyError, setKeyError] = useState('');
    const [pickError, setPickError] = useState('');
    const [result, setResult] = useState<{ mapping: SourceMapping; preview?: PickerPreview; error?: string }>();
    const [saving, setSaving] = useState(false);
    const [saveError, setSaveError] = useState<string | null>(null);
    const [dataBody, setDataBody] = useState<string>('');
    const [jsonValue, setJsonValue] = useState<unknown>(null);
    const [jsonParseError, setJsonParseError] = useState<string | null>(null);
    const [xmlRoot, setXmlRoot] = useState<XmlNodeData | null>(null);
    const [expanded, setExpanded] = useState<Set<string>>(new Set());
    const iframeRef = useRef<HTMLIFrameElement | null>(null);

    const toggleExpanded = useCallback((key: string) => {
        setExpanded((prev) => {
            const next = new Set(prev);
            if (next.has(key)) {
                next.delete(key);
            } else {
                next.add(key);
            }
            return next;
        });
    }, []);

    useEffect(() => {
        const controller = new AbortController();
        const { signal } = controller;
        setSessionLoading(true);
        setSessionError(null);
        async function createSession() {
            const created = await postJson<PickerSession>(
                '/admin/scheduled-scans/picker-sessions',
                {
                    url: source.url,
                    kind: initial.kind,
                },
                signal,
            );
            if (signal.aborted) return;

            if (created.kind !== 'html') {
                const data = await fetch(`/admin/scheduled-scans/picker-sessions/${created.id}/data`, {
                    signal,
                    headers: { Accept: 'application/json' },
                });
                if (!data.ok) throw new Error(`Could not load source data (${data.status})`);
                const payload = (await data.json()) as { body: string };
                if (signal.aborted) return;
                setDataBody(payload.body);
            }
            setSession(created);
        }
        void createSession()
            .catch((error: unknown) => {
                if (!signal.aborted)
                    setSessionError(error instanceof Error ? error.message : 'Could not fetch the source page.');
            })
            .finally(() => {
                if (!signal.aborted) setSessionLoading(false);
            });
        return () => controller.abort();
    }, [attempt, initial.kind, source.url]);

    useEffect(() => {
        if (session?.kind !== 'json' || !dataBody) return;
        try {
            setJsonValue(JSON.parse(dataBody) as unknown);
            setJsonParseError(null);
        } catch (error) {
            setJsonValue(null);
            setJsonParseError(error instanceof Error ? error.message : 'Invalid JSON');
        }
    }, [session, dataBody]);

    useEffect(() => {
        if (session?.kind !== 'xml' || !dataBody) return;
        const doc = new DOMParser().parseFromString(dataBody, 'text/xml');
        const root = doc.documentElement;
        setXmlRoot(root ? toXmlTree(root) : null);
    }, [session, dataBody]);

    const mismatch = !restarted && initial.savedKind && session && initial.savedKind !== session.kind;
    // A new object on every draft revision invalidates even a successful preview before the debounce runs.
    const mapping = useMemo(
        () => (session && !mismatch ? buildMapping({ picks, metaKeys }, session.kind) : null),
        [session, mismatch, picks, metaKeys],
    );
    const preview = result?.mapping === mapping ? result.preview : undefined;
    const previewError = result?.mapping === mapping ? result.error : undefined;

    useEffect(() => {
        setPickError('');
        setSaveError(null);
        if (!mapping || !session) return;
        const controller = new AbortController();
        const timer = setTimeout(() => {
            void postJson<PickerPreview>(
                `/admin/scheduled-scans/picker-sessions/${session.id}/preview`,
                { mapping },
                controller.signal,
            )
                .then((preview) => {
                    if (!controller.signal.aborted) setResult({ mapping, preview });
                })
                .catch((error: unknown) => {
                    if (!controller.signal.aborted)
                        setResult({ mapping, error: error instanceof Error ? error.message : 'Preview failed' });
                });
        }, 400);

        return () => {
            clearTimeout(timer);
            controller.abort();
        };
    }, [mapping, session]);

    const sendPickerMode = useCallback((field: string) => {
        iframeRef.current?.contentWindow?.postMessage(
            { type: 'scheduled-picker:mode', mode: field === LIST_FIELD ? 'list' : 'field' },
            '*',
        );
    }, []);

    useEffect(() => {
        sendPickerMode(activeField);
    }, [activeField, sendPickerMode, session]);

    const setPick = useCallback((field: string, pick: Pick) => {
        setPickError('');
        setPicks((prev) => ({
            ...prev,
            [field]: {
                ...pick,
                many: prev[field]?.many ?? pick.many,
                children: prev[field]?.children,
                display: prev[field]?.display,
                index: Math.max(0, pick.index),
            },
        }));
    }, []);

    useEffect(() => {
        function onMessage(event: MessageEvent) {
            if (saving || !iframeRef.current || event.source !== iframeRef.current.contentWindow) return;
            const data = event.data as PickerMessage | null;
            if (!data || data.type !== 'scheduled-picker:pick') return;

            if (activeField === LIST_FIELD) {
                // The snapshot's picker climbs to the repeated card, so a click
                // on any inner span still selects the item element. The card's
                // posting link fills the URL field in the same gesture.
                setPick(LIST_FIELD, {
                    selector: data.listSelector ?? data.selector,
                    attr: null,
                    many: false,
                    index: 0,
                    text: `${data.listMatchCount} items — ${data.listText ?? data.text}`,
                });
                if (data.listLinkSelector) {
                    setPicks((prev) =>
                        prev['url']
                            ? prev
                            : {
                                  ...prev,
                                  url: {
                                      selector: data.listLinkSelector as string,
                                      attr: 'href',
                                      many: false,
                                      index: Math.max(0, data.listLinkMatchIndex),
                                      text: data.listHref ?? '',
                                  },
                              },
                    );
                }
                return;
            }

            if (activeField === 'url' && data.listLinkSelector && !data.href) {
                // Clicking anywhere on the card while picking URL still finds
                // the posting link inside it.
                setPick('url', {
                    selector: data.listLinkSelector,
                    attr: 'href',
                    many: false,
                    index: data.listLinkMatchIndex,
                    text: data.listHref ?? data.text,
                });
                return;
            }

            if (activeField === 'url') {
                setPick('url', {
                    selector: data.linkSelector ?? data.selector,
                    attr: 'href',
                    many: false,
                    index: data.linkMatchIndex,
                    text: data.href ?? data.text,
                });
                return;
            }

            if (activeField === 'apply_url') {
                setPick('apply_url', {
                    selector: data.linkSelector ?? data.selector,
                    attr: 'href',
                    many: false,
                    index: data.linkMatchIndex,
                    text: data.href ?? data.text,
                });
                return;
            }

            setPick(activeField, {
                selector: data.selector,
                attr: null,
                many: false,
                index: data.matchIndex,
                text: data.text,
            });

            if (activeField === 'title' && data.linkSelector) {
                setPicks((prev) =>
                    prev['url']
                        ? prev
                        : {
                              ...prev,
                              url: {
                                  selector: data.linkSelector as string,
                                  attr: 'href',
                                  many: false,
                                  index: Math.max(0, data.linkMatchIndex),
                                  text: data.href ?? '',
                              },
                          },
                );
            }
        }

        window.addEventListener('message', onMessage);
        return () => window.removeEventListener('message', onMessage);
    }, [activeField, setPick, saving]);

    const listSegments = useMemo(() => {
        const list = picks[LIST_FIELD]?.selector;
        return list ? list.split('/').filter(Boolean) : null;
    }, [picks]);

    function relativizeJson(segments: (string | number)[]): { pointer: string; listPointer: string } | null {
        const list = picks[LIST_FIELD];
        if (list) {
            const listSegs = list.selector
                .split('/')
                .filter(Boolean)
                .map((s) => s.replace(/~1/g, '/').replace(/~0/g, '~'));
            if (segments.length > listSegs.length && listSegs.every((seg, i) => String(segments[i]) === seg)) {
                const rest = segments.slice(listSegs.length + 1);
                return { pointer: toPointer(rest.map(String)), listPointer: list.selector };
            }
            return null;
        }
        return null;
    }

    function handleJsonPick(segments: (string | number)[], value: unknown) {
        if (activeField === LIST_FIELD) {
            if (Array.isArray(value)) {
                setPick(LIST_FIELD, {
                    selector: toPointer(segments.map(String)),
                    attr: null,
                    many: false,
                    index: 0,
                    text: `${value.length} items`,
                });
            }
            return;
        }

        const rel = relativizeJson(segments);
        if (!rel) {
            setPickError('Pick the list array first, then click values inside its items.');
            return;
        }

        setPick(activeField, {
            selector: rel.pointer,
            attr: null,
            many: false,
            index: 0,
            text: previewText(value),
        });
    }

    function handleXmlElementPick(segments: string[], node: XmlNodeData) {
        const path = segments.join('/');
        if (activeField === LIST_FIELD) {
            setPick(LIST_FIELD, { selector: path, attr: null, many: false, index: 0, text: node.text.slice(0, 120) });
            return;
        }

        if (
            listSegments &&
            segments.length > listSegments.length &&
            listSegments.every((seg, i) => segments[i] === seg)
        ) {
            const rest = segments.slice(listSegments.length);
            setPick(activeField, {
                selector: rest.join('/'),
                attr: null,
                many: picks[activeField]?.many ?? false,
                index: 0,
                text: node.text.slice(0, 160),
            });
            return;
        }

        setPickError('Pick the list element first, then click values inside its items.');
    }

    function handleXmlAttrPick(path: string, attr: string, text: string) {
        if (activeField === LIST_FIELD) return;

        if (listSegments) {
            const segs = path.split('/');
            if (segs.length >= listSegments.length && listSegments.every((seg, i) => segs[i] === seg)) {
                const rest = segs.slice(listSegments.length).join('/');
                setPick(activeField, { selector: rest, attr, many: false, index: 0, text: text.slice(0, 160) });
                return;
            }
        }

        setPickError('Pick the list element first, then click attributes inside its items.');
    }

    function addMetaKey() {
        const key = newMetaKey.trim();
        if (!/^[a-z][a-z0-9_]*$/.test(key))
            return setKeyError('Start with a lowercase letter. Use lowercase letters, digits and underscores only.');
        if (metaKeys.includes(key)) return setKeyError('This key already exists.');
        if (STANDARD_FIELDS.some((f) => f.key === key) || ['page_type', 'raw_text', 'description_html'].includes(key))
            return setKeyError('This key is reserved.');
        setKeyError('');
        setMetaKeys((prev) => [...prev, key]);
        setNewMetaKey('');
        setActiveField(`meta:${key}`);
    }

    const custom = activeField.startsWith('meta:');
    const active = picks[activeField];
    function updatePick(changes: Partial<Pick>) {
        setPicks({ ...picks, [activeField]: { ...active, ...changes } });
    }

    function clearField() {
        const next = { ...picks };
        delete next[activeField];
        setPicks(next);
        setPickError('');
        setKeyError('');
        if (custom) {
            setMetaKeys(metaKeys.filter((key) => `meta:${key}` !== activeField));
            setActiveField(LIST_FIELD);
        }
    }

    const canSave = !!mapping && (preview?.count ?? 0) > 0 && !saving;
    async function save() {
        if (!canSave || !mapping || !session) return;

        setSaving(true);
        setSaveError(null);
        try {
            await postJson(`/admin/scheduled-scans/${source.id}/mapping`, { mapping, session_id: session.id });
            onSaved();
            onOpenChange(false);
        } catch (error) {
            setSaveError(error instanceof Error ? error.message : 'Save failed');
        } finally {
            setSaving(false);
        }
    }

    function blockReason() {
        if (saving || mismatch || !session) return null;
        if (!picks.list) return 'Pick the list item first.';
        if (!picks.url) return 'Pick the URL inside a list item.';
        if (!mapping) return 'Pick a value for each custom key or remove it.';
        if (previewError) return previewError;
        if (!preview) return 'Checking preview…';
        if (!preview.count) return 'No items match yet — check the list and URL picks.';
        return null;
    }
    const saveBlockReason = blockReason();
    const fieldRows: { key: string; label: string }[] = [
        { key: LIST_FIELD, label: 'List item' },
        ...STANDARD_FIELDS,
        ...metaKeys.map((key) => ({ key: `meta:${key}`, label: key })),
    ];

    return (
        <Dialog open={open} onOpenChange={saving ? undefined : onOpenChange}>
            <DialogContent className="flex h-[88vh] flex-col sm:max-w-6xl">
                <DialogHeader>
                    <DialogTitle>Pick fields — {source.url}</DialogTitle>
                    <DialogDescription>
                        Click an element in the source to assign it to the selected field. The preview below shows
                        exactly what will be staged.
                    </DialogDescription>
                </DialogHeader>

                {sessionLoading ? (
                    <div className="flex flex-1 items-center justify-center gap-2 text-sm text-muted-foreground">
                        <Loader2 className="animate-spin" /> Fetching source…
                    </div>
                ) : sessionError ? (
                    <div className="flex flex-1 flex-col items-center justify-center gap-3">
                        <p className="max-w-md text-center text-sm text-destructive">{sessionError}</p>
                        <Button variant="outline" onClick={() => setAttempt(attempt + 1)}>
                            Retry
                        </Button>
                    </div>
                ) : mismatch && session && initial.savedKind ? (
                    <div className="flex flex-1 flex-col items-center justify-center gap-3">
                        <p>
                            The saved picks are for {KIND_LABEL[initial.savedKind]}, but this snapshot is{' '}
                            {KIND_LABEL[session.kind]}. Restart to pick new fields. Your saved mapping changes only when
                            you save.
                        </p>
                        <Button
                            onClick={() => {
                                setPicks({});
                                setMetaKeys([]);
                                setRestarted(true);
                            }}
                        >
                            Restart
                        </Button>
                    </div>
                ) : session ? (
                    <div inert={saving} className="flex min-h-0 flex-1 gap-3">
                        <div className="w-56 shrink-0 space-y-3 overflow-y-auto border-r pr-3">
                            <div className="space-y-1">
                                {fieldRows.map((field) => {
                                    const pick = picks[field.key];
                                    return (
                                        <button
                                            key={field.key}
                                            type="button"
                                            onClick={() => {
                                                setPickError('');
                                                setActiveField(field.key);
                                            }}
                                            className={cn(
                                                'flex w-full items-center justify-between gap-2 rounded-md px-2 py-1.5 text-left text-sm',
                                                activeField === field.key
                                                    ? 'bg-primary text-primary-foreground'
                                                    : 'hover:bg-muted',
                                            )}
                                        >
                                            <span>{field.label}</span>
                                            {pick ? (
                                                <Check className="size-4 shrink-0" />
                                            ) : field.key === LIST_FIELD || field.key === 'url' ? (
                                                <span className="text-xs text-destructive-foreground/70">required</span>
                                            ) : null}
                                        </button>
                                    );
                                })}
                            </div>

                            <div className="flex gap-1">
                                <Input
                                    value={newMetaKey}
                                    aria-label="Custom key"
                                    onChange={(event) => {
                                        setKeyError('');
                                        setNewMetaKey(event.target.value);
                                    }}
                                    placeholder="metadata_key"
                                    className="h-8 text-xs"
                                    onKeyDown={(event) => {
                                        if (event.key === 'Enter') {
                                            event.preventDefault();
                                            addMetaKey();
                                        }
                                    }}
                                />
                                <Button type="button" variant="outline" size="sm" onClick={addMetaKey}>
                                    Add
                                </Button>
                            </div>

                            {keyError && (
                                <p role="alert" className="text-xs text-destructive">
                                    {keyError}
                                </p>
                            )}
                            {custom && active && (
                                <>
                                    <label className="block text-sm">
                                        Extraction
                                        <select
                                            className="block w-full rounded border bg-background p-1"
                                            value={active.children ? 'children' : active.many ? 'all' : 'single'}
                                            onChange={(event) => {
                                                const mode = event.target.value;
                                                updatePick({
                                                    many: mode === 'all',
                                                    children: mode === 'children',
                                                    attr: mode === 'children' ? null : active.attr,
                                                });
                                            }}
                                        >
                                            <option value="single">Single value</option>
                                            <option value="all">All matches</option>
                                            {session.kind === 'html' && (
                                                <option value="children">Child elements</option>
                                            )}
                                        </select>
                                    </label>
                                    <label className="block text-sm">
                                        Display
                                        <select
                                            className="block w-full rounded border bg-background p-1"
                                            value={active.display ?? 'comma'}
                                            onChange={(event) =>
                                                updatePick({ display: event.target.value as FieldMapping['display'] })
                                            }
                                        >
                                            <option value="comma">Comma</option>
                                            <option value="space">Space</option>
                                            <option value="pipe">Pipe</option>
                                            <option value="badges">Badges</option>
                                        </select>
                                    </label>
                                </>
                            )}
                            {!custom && activeField !== LIST_FIELD && active && (
                                <label className="flex items-center gap-2 text-sm">
                                    <Checkbox
                                        checked={active.many}
                                        onCheckedChange={(checked) => updatePick({ many: checked === true })}
                                    />
                                    Join all matches (many)
                                </label>
                            )}

                            {activeField !== LIST_FIELD && picks[activeField] && (
                                <label className="flex items-center gap-2 text-sm">
                                    <span className="text-muted-foreground">Match #</span>
                                    <Input
                                        type="number"
                                        min={1}
                                        className="h-8 w-16"
                                        value={picks[activeField].index + 1}
                                        onChange={(event) => {
                                            const value = Number.parseInt(event.target.value, 10);
                                            const index = Number.isFinite(value) ? Math.max(0, value - 1) : 0;
                                            updatePick({ index });
                                        }}
                                        aria-label="Match index within each item"
                                    />
                                </label>
                            )}

                            {picks[activeField] && (
                                <div className="space-y-1 text-xs break-all">
                                    <p className="font-mono text-muted-foreground">
                                        {active.selector}
                                        {active.attr && ` @${active.attr}`}
                                    </p>
                                    <p className="line-clamp-6 whitespace-pre-wrap text-muted-foreground">
                                        {picks[activeField].text}
                                    </p>
                                </div>
                            )}
                            {(custom || (active && activeField !== LIST_FIELD && activeField !== 'url')) && (
                                <Button type="button" variant="outline" size="sm" onClick={clearField}>
                                    {custom ? 'Remove key' : 'Clear field'}
                                </Button>
                            )}
                            {pickError && (
                                <p role="alert" className="text-xs text-destructive">
                                    {pickError}
                                </p>
                            )}
                        </div>

                        <div className="flex min-w-0 flex-1 flex-col gap-2">
                            <div className="flex items-center gap-2 text-xs text-muted-foreground">
                                <MousePointerClick className="size-4" />
                                <span>
                                    {KIND_LABEL[session.kind]} snapshot · {session.final_url}
                                </span>
                                <Badge variant="outline">{fieldRows.find((f) => f.key === activeField)?.label}</Badge>
                            </div>

                            <div className="min-h-0 flex-1 overflow-hidden rounded-md border">
                                {session.kind === 'html' ? (
                                    <iframe
                                        ref={iframeRef}
                                        title="Source page snapshot"
                                        sandbox="allow-scripts"
                                        className="h-full w-full"
                                        src={`/admin/scheduled-scans/picker-sessions/${session.id}/page`}
                                        onLoad={() => sendPickerMode(activeField)}
                                    />
                                ) : session.kind === 'json' ? (
                                    jsonParseError ? (
                                        <pre className="h-full overflow-auto p-3 text-xs">{dataBody}</pre>
                                    ) : (
                                        <div className="h-full overflow-auto p-2 font-mono text-xs">
                                            {jsonValue !== null && (
                                                <JsonNodeView
                                                    value={jsonValue}
                                                    segments={[]}
                                                    depth={0}
                                                    expanded={expanded}
                                                    onToggle={toggleExpanded}
                                                    onPick={handleJsonPick}
                                                />
                                            )}
                                        </div>
                                    )
                                ) : (
                                    <div className="h-full overflow-auto p-2 font-mono text-xs">
                                        {xmlRoot && (
                                            <XmlNodeView
                                                node={xmlRoot}
                                                segments={[xmlRoot.name]}
                                                depth={0}
                                                expanded={expanded}
                                                onToggle={toggleExpanded}
                                                onPickElement={handleXmlElementPick}
                                                onPickAttr={handleXmlAttrPick}
                                            />
                                        )}
                                    </div>
                                )}
                            </div>

                            {preview && preview.count > 0 && (
                                <div className="max-h-48 shrink-0 space-y-2 overflow-y-auto rounded-md border p-2 text-xs">
                                    <p className="font-medium">{preview.count} items match</p>
                                    {preview.items.map((item, index) => (
                                        <div key={index} className="space-y-1">
                                            <div className="whitespace-normal break-words text-muted-foreground">
                                                <span className="font-medium text-foreground">{item.title ?? '—'}</span>
                                                {item.description ? (
                                                    <span className="whitespace-pre-wrap"> — {item.description}</span>
                                                ) : null}
                                            </div>
                                            <MetadataValues values={item.metadata} fields={mapping?.metadata ?? null} />
                                        </div>
                                    ))}
                                </div>
                            )}
                        </div>
                    </div>
                ) : null}

                {saveError && <p className="text-sm text-destructive">{saveError}</p>}

                <DialogFooter className="items-center gap-3 sm:justify-between">
                    {saveBlockReason ? (
                        <p
                            role="status"
                            className={cn(
                                'text-sm sm:mr-auto',
                                previewError || preview?.count === 0 ? 'text-destructive' : 'text-muted-foreground',
                            )}
                        >
                            {saveBlockReason}
                        </p>
                    ) : (
                        <span className="sm:mr-auto" />
                    )}
                    <div className="flex gap-2">
                        <Button variant="outline" onClick={() => onOpenChange(false)} disabled={saving}>
                            <X /> Cancel
                        </Button>
                        <Button onClick={() => void save()} disabled={!canSave} title={saveBlockReason ?? undefined}>
                            {saving && <Loader2 className="animate-spin" />}
                            Save mapping & fetch
                        </Button>
                    </div>
                </DialogFooter>
            </DialogContent>
        </Dialog>
    );
}
