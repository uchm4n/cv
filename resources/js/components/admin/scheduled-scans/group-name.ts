export const GROUP_NAME_MAX_LENGTH = 80;

export function groupDisplayName(name: string | null, domain: string): string {
    const trimmed = name?.trim();

    return trimmed ? trimmed : domain;
}

export function clampGroupName(value: string): string {
    const characters = Array.from(value);

    return characters.length <= GROUP_NAME_MAX_LENGTH ? value : characters.slice(0, GROUP_NAME_MAX_LENGTH).join('');
}

export function groupNameChange(current: string | null, draft: string): { name: string | null; changed: boolean } {
    const trimmed = draft.trim();
    const name = trimmed === '' ? null : clampGroupName(trimmed);

    return { name, changed: name !== current };
}
