import { describe, expect, it } from 'vite-plus/test';

import { nextStep, previousStep, setupIncomplete } from './onboarding';

describe('nextStep', () => {
    it('matches the brief assertions', () => {
        expect(nextStep('profile', true)).toBe('browser');
        expect(nextStep('profile', false)).toBe('ai');
        expect(nextStep('browser', false)).toBe('preferences');
    });

    it('walks welcome to profile and preferences to complete', () => {
        expect(nextStep('welcome', false)).toBe('profile');
        expect(nextStep('ai', true)).toBe('browser');
        expect(nextStep('preferences', false)).toBe('complete');
        expect(nextStep('complete', true)).toBe('complete');
    });
});

describe('pdf configuration returns to profile', () => {
    it('steps back from AI to profile after configuring a provider', () => {
        expect(previousStep('ai')).toBe('profile');
        expect(nextStep('profile', true)).toBe('browser');
    });
});

describe('skipped setup can be reopened', () => {
    it('treats complete as finished, never incomplete', () => {
        expect(setupIncomplete('complete')).toBe(false);
        expect(setupIncomplete('welcome')).toBe(true);
        expect(setupIncomplete(null)).toBe(false);
        expect(nextStep('complete', false)).toBe('complete');
    });
});

describe('resume after browser setup', () => {
    it('continues from browser to preferences regardless of AI state', () => {
        expect(previousStep('preferences')).toBe('browser');
        expect(nextStep('browser', true)).toBe('preferences');
        expect(nextStep('browser', false)).toBe('preferences');
    });
});
