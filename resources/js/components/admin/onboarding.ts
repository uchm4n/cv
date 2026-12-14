export type OnboardingStep = 'welcome' | 'profile' | 'ai' | 'browser' | 'preferences' | 'complete';

export const ONBOARDING_STEPS: readonly OnboardingStep[] = [
    'welcome',
    'profile',
    'ai',
    'browser',
    'preferences',
    'complete',
];

/**
 * Display-only mirror of the server checkpoint transition. The server
 * re-derives the target from the persisted step (and its own AI
 * configuration check), so this is used only to label progress and
 * controls — never as the authority.
 */
export function nextStep(step: OnboardingStep, aiConfigured: boolean): OnboardingStep {
    switch (step) {
        case 'welcome':
            return 'profile';
        case 'profile':
            return aiConfigured ? 'browser' : 'ai';
        case 'ai':
            return 'browser';
        case 'browser':
            return 'preferences';
        case 'preferences':
        case 'complete':
            return 'complete';
    }
}

export function previousStep(step: OnboardingStep): OnboardingStep {
    switch (step) {
        case 'profile':
            return 'welcome';
        case 'ai':
            return 'profile';
        case 'browser':
            return 'ai';
        case 'preferences':
            return 'browser';
        case 'welcome':
        case 'complete':
            return step;
    }
}

/** True while a standalone workspace still owes setup steps. */
export function setupIncomplete(step: OnboardingStep | null | undefined): boolean {
    return step !== null && step !== undefined && step !== 'complete';
}
