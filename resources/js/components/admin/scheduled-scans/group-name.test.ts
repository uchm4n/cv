import { describe, expect, it } from 'vite-plus/test';

import { GROUP_NAME_MAX_LENGTH, clampGroupName, groupDisplayName, groupNameChange } from './group-name';

describe('group name helpers', () => {
    it('falls back to the domain when no custom name is set', () => {
        expect(groupDisplayName(null, 'example.com')).toBe('example.com');
        expect(groupDisplayName('  ', 'example.com')).toBe('example.com');
        expect(groupDisplayName('Rust jobs', 'example.com')).toBe('Rust jobs');
    });

    it('caps names at 80 characters without splitting emoji', () => {
        expect(GROUP_NAME_MAX_LENGTH).toBe(80);
        expect(clampGroupName('🚀'.repeat(81))).toBe('🚀'.repeat(80));
        expect(clampGroupName('Rust jobs')).toBe('Rust jobs');
    });

    it('trims, clamps, clears, and detects changed names', () => {
        expect(groupNameChange('Rust jobs', '  Rust jobs  ')).toEqual({ name: 'Rust jobs', changed: false });
        expect(groupNameChange('Rust jobs', '   ')).toEqual({ name: null, changed: true });
        expect(groupNameChange(null, '  ')).toEqual({ name: null, changed: false });
        expect(groupNameChange(null, '  New name  ')).toEqual({ name: 'New name', changed: true });
        expect(groupNameChange(null, `  ${'n'.repeat(85)}  `)).toEqual({ name: 'n'.repeat(80), changed: true });
        expect(groupNameChange(null, 'example.com', 'example.com')).toEqual({ name: null, changed: false });
        expect(groupNameChange('Old name', ' example.com ', 'example.com')).toEqual({
            name: 'example.com',
            changed: true,
        });
    });
});
