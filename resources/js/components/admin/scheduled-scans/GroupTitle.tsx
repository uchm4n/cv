import { useEffect, useRef, useState, type KeyboardEvent } from 'react';

import { xsrfToken } from '@/lib/utils';

import { clampGroupNameDraft, groupDisplayName, groupNameChange } from './group-name';

interface GroupTitleProps {
    sourceId: number;
    name: string | null;
    domain: string;
    onEditingChange: (editing: boolean) => void;
    onCommitByBlur: () => void;
    onSaved: () => void;
    onError: (message: string | null) => void;
}

interface SavedName {
    name: string | null;
}

export default function GroupTitle({
    sourceId,
    name,
    domain,
    onEditingChange,
    onCommitByBlur,
    onSaved,
    onError,
}: GroupTitleProps) {
    const [savedName, setSavedName] = useState<string | null>(name);
    const [editing, setEditing] = useState(false);
    const [draft, setDraft] = useState('');
    const editingRef = useRef(false);
    const inputRef = useRef<HTMLInputElement>(null);
    const requestSeqRef = useRef(0);
    const displayName = groupDisplayName(savedName, domain);

    useEffect(() => {
        if (!editing) {
            return;
        }

        inputRef.current?.focus();
        inputRef.current?.select();
    }, [editing]);

    function startEditing() {
        setDraft(displayName);
        editingRef.current = true;
        setEditing(true);
        onEditingChange(true);
    }

    function leaveEditing() {
        editingRef.current = false;
        setEditing(false);
        onEditingChange(false);
    }

    function cancel() {
        if (!editingRef.current) {
            return;
        }

        leaveEditing();
    }

    function commit(byBlur: boolean) {
        if (!editingRef.current) {
            return;
        }

        if (byBlur) {
            onCommitByBlur();
        }

        leaveEditing();

        const change = groupNameChange(savedName, draft, domain);

        if (!change.changed) {
            return;
        }

        const previous = savedName;
        const optimistic = change.name;
        const requestId = ++requestSeqRef.current;
        let failure = 'Could not save the name.';

        setSavedName(optimistic);
        onError(null);

        void (async () => {
            try {
                const response = await fetch(`/admin/scheduled-scans/${sourceId}/name`, {
                    method: 'PATCH',
                    headers: {
                        Accept: 'application/json',
                        'Content-Type': 'application/json',
                        'X-XSRF-TOKEN': xsrfToken(),
                    },
                    body: JSON.stringify({ name: optimistic }),
                });

                if (!response.ok) {
                    failure = `Could not save the name (${response.status}).`;
                    throw new Error(failure);
                }

                const saved = (await response.json()) as SavedName;

                if (requestSeqRef.current !== requestId) {
                    return;
                }

                setSavedName(saved.name);
                onSaved();
            } catch {
                if (requestSeqRef.current !== requestId) {
                    return;
                }

                setSavedName(previous);
                onError(failure);
            }
        })();
    }

    function handleKeyDown(event: KeyboardEvent<HTMLInputElement>) {
        if (event.nativeEvent.isComposing) {
            return;
        }

        if (event.key === 'Enter') {
            event.preventDefault();
            commit(false);
        } else if (event.key === 'Escape') {
            event.preventDefault();
            cancel();
        }
    }

    return (
        <span
            data-group-title
            onClick={(event) => event.stopPropagation()}
            className="flex min-w-0 shrink items-center"
        >
            {editing ? (
                <span className="relative inline-flex min-w-0 max-w-full rounded-sm focus-within:ring-2 focus-within:ring-ring">
                    <span aria-hidden="true" className="invisible whitespace-pre text-base leading-6 font-semibold">
                        {draft || '\u00a0'}
                    </span>
                    <input
                        ref={inputRef}
                        value={draft}
                        onChange={(event) => setDraft(clampGroupNameDraft(event.target.value))}
                        onKeyDown={handleKeyDown}
                        onBlur={() => {
                            if (editingRef.current) {
                                commit(true);
                            }
                        }}
                        aria-label={`Rename ${displayName}`}
                        autoComplete="off"
                        spellCheck={false}
                        className="absolute inset-0 w-full min-w-0 cursor-text border-0 bg-transparent p-0 text-base leading-6 font-semibold shadow-none outline-none"
                    />
                </span>
            ) : (
                <button
                    type="button"
                    onClick={startEditing}
                    title={savedName ? `Rename group · ${domain}` : 'Rename group'}
                    className="min-w-0 max-w-full cursor-text truncate rounded-sm bg-transparent p-0 text-left text-base leading-6 font-semibold focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
                >
                    {displayName}
                </button>
            )}
        </span>
    );
}
