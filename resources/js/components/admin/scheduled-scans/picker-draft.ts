import type { FieldMapping, SourceKind, SourceMapping } from '@/types';

export interface Pick extends Omit<FieldMapping, 'select' | 'index'> {
    selector: string;
    index: number;
    text: string;
}

export interface PickerDraft {
    picks: Record<string, Pick>;
    metaKeys: string[];
}

function restore({ select, attr, many, index = 0, children = false, display = 'comma' }: FieldMapping): Pick {
    return { selector: select, attr, many, index, children, display, text: '' };
}

export function restoreDraft(mapping: SourceMapping | null): PickerDraft {
    if (!mapping) return { picks: {}, metaKeys: [] };
    const picks: Record<string, Pick> = {
        list: restore({ select: mapping.list, attr: null, many: false }),
    };
    for (const [key, field] of Object.entries(mapping.fields)) picks[key] = restore(field);
    for (const [key, field] of Object.entries(mapping.metadata)) picks[`meta:${key}`] = restore(field);
    return { picks, metaKeys: Object.keys(mapping.metadata) };
}

export function jsonPickMany(value: unknown): boolean {
    return Array.isArray(value);
}

export function applyPick(previous: Pick | undefined, pick: Pick): Pick {
    return {
        ...pick,
        many: previous?.many ?? pick.many,
        children: previous?.children,
        display: previous?.display,
        index: Math.max(0, pick.index),
    };
}

function field({ selector, attr, many, index, children = false, display = 'comma' }: Pick): FieldMapping {
    return { select: selector, attr, many, index, children, display };
}

export function buildMapping({ picks, metaKeys }: PickerDraft, kind: SourceKind): SourceMapping | null {
    if (!picks.list || !picks.url) return null;
    const fields: Record<string, FieldMapping> = {};
    for (const [key, pick] of Object.entries(picks)) {
        if (key !== 'list' && !key.startsWith('meta:')) fields[key] = field(pick);
    }
    const metadata: Record<string, FieldMapping> = {};
    for (const key of metaKeys) {
        const pick = picks[`meta:${key}`];
        if (!pick) return null;
        metadata[key] = field(pick);
    }
    return { kind, list: picks.list.selector, fields, metadata, version: 3 };
}
