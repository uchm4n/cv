import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import { formatDateParam } from '@/components/admin/scan-map/helpers';

import AppliedJobsActivity from './AppliedJobsActivity';

describe('AppliedJobsActivity', () => {
    it('renders a focusable 24-bar strip with the current-day caption', () => {
        const now = new Date();
        const appliedAt = new Date(now.getFullYear(), now.getMonth(), now.getDate(), 12, 0).toISOString();
        const html = renderToStaticMarkup(
            <AppliedJobsActivity view="day" date={formatDateParam(now)} appliedInRange={[appliedAt]} />,
        );

        expect(html.match(/data-bucket=/g)).toHaveLength(24);
        expect(html).toContain('1 today');
        expect(html).toContain('role="img"');
        expect(html).toContain('tabindex="0"');
    });

    it('renders every day of the selected month and zero copy for empty data', () => {
        const html = renderToStaticMarkup(<AppliedJobsActivity view="month" date="2026-12-17" appliedInRange={[]} />);

        expect(html.match(/data-bucket=/g)).toHaveLength(31);
        expect(html).toContain('No applications');
    });
});
