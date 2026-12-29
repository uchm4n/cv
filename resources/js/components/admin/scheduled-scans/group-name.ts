export const GROUP_NAME_MAX_LENGTH = 80;

export function groupDisplayName(name: string | null, domain: string): string {
    const trimmed = name?.trim();

    return trimmed ? trimmed : domain;
}

export function clampGroupName(value: string): string {
    const characters = Array.from(value);

    return characters.length <= GROUP_NAME_MAX_LENGTH ? value : characters.slice(0, GROUP_NAME_MAX_LENGTH).join('');
}

export function clampGroupNameDraft(value: string): string {
    const trimmed = value.trim();

    return Array.from(trimmed).length > GROUP_NAME_MAX_LENGTH ? clampGroupName(trimmed) : value;
}

export function groupNameChange(
    current: string | null,
    draft: string,
    fallback: string | null = null,
): { name: string | null; changed: boolean } {
    const raw = draft.trim() || null;
    const name = current === null && fallback !== null && raw === fallback ? null : raw && clampGroupName(raw);

    return { name, changed: name !== current };
}
