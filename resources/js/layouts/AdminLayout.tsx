import { useEcho } from '@laravel/echo-react';
import { Link, usePage } from '@inertiajs/react';
import { BookOpen, CalendarClock, FilePenLine, FileText, LayoutDashboard, LogOut, Settings } from 'lucide-react';
import type { ReactNode } from 'react';

import UpdateControls from '@/components/admin/settings/UpdateControls';
import { Badge } from '@/components/ui/badge';
import { realtimeChannel } from '@/lib/realtime';
import { cn } from '@/lib/utils';
import type { SharedData } from '@/types';

interface AdminLayoutProps {
    active: 'dashboard' | 'scheduled-scans' | 'knowledge-vault' | 'cv' | 'settings' | 'onboarding';
    children: ReactNode;
}

interface NavItem {
    key: 'dashboard' | 'scheduled-scans' | 'knowledge-vault' | 'cv' | 'settings';
    href: string;
    label: string;
    icon: typeof LayoutDashboard;
    external?: boolean;
    target?: string;
}

const baseNavItems: NavItem[] = [
    { key: 'dashboard', href: '/admin', label: 'Dashboard', icon: LayoutDashboard },
    { key: 'scheduled-scans', href: '/admin/scheduled-scans', label: 'Scheduled scans', icon: CalendarClock },
    { key: 'cv', href: '/admin/cv', label: 'CV Editor', icon: FilePenLine },
];

const knowledgeVaultNavItem: NavItem = {
    key: 'knowledge-vault',
    href: '/admin/knowledge-vault',
    label: 'Knowledge Vault',
    icon: BookOpen,
};

const settingsNavItem: NavItem = { key: 'settings', href: '/admin/settings', label: 'Settings', icon: Settings };

function broadcastLock() {
    try {
        new BroadcastChannel('cv-local-lock').postMessage({ locked: true });
    } catch {
        // BroadcastChannel unsupported: the server-side epoch check
        // still revokes this tab on its next request.
    }
}

function LockListener({ userId, serverMode, audience }: { userId: number; serverMode: boolean; audience?: string }) {
    useEcho(realtimeChannel('scan-runs', userId, serverMode, audience), 'LocalLock', () => {
        broadcastLock();
        window.location.replace('/admin/login');
    });

    return null;
}

function initials(name: string) {
    return name
        .split(/\s+/)
        .filter(Boolean)
        .slice(0, 2)
        .map((part) => part[0]?.toUpperCase() ?? '')
        .join('');
}

export default function AdminLayout({ active, children }: AdminLayoutProps) {
    const { auth, status, local_standalone, knowledge_vault, serverMode, realtime_audience } =
        usePage<SharedData>().props;
    const user = auth.user;
    const [dashboard, scheduledScans, cv] = baseNavItems;
    const navItems: NavItem[] = [
        dashboard,
        scheduledScans,
        ...(knowledge_vault ? [knowledgeVaultNavItem] : []),
        cv,
        ...(local_standalone ? [settingsNavItem] : []),
    ];

    return (
        <div className="min-h-screen bg-muted/40">
            {user && <LockListener userId={user.id} serverMode={serverMode} audience={realtime_audience} />}
            <div className="lg:fixed lg:inset-y-0 lg:left-0 lg:flex lg:w-60 lg:flex-col">
                <aside className="flex flex-col border-b border-sidebar-border bg-sidebar text-sidebar-foreground lg:h-full lg:border-b-0 lg:border-r">
                    <div className="px-4 py-4 lg:px-5">
                        <a
                            href="/"
                            target="_blank"
                            rel="noreferrer"
                            title="View public CV"
                            aria-label="View public CV"
                            className="flex items-center gap-3 rounded-md focus-visible:ring-2 focus-visible:ring-sidebar-ring focus-visible:outline-none"
                        >
                            <div className="flex size-9 shrink-0 items-center justify-center rounded-lg bg-sidebar-primary text-sidebar-primary-foreground">
                                <FileText className="size-5" />
                            </div>
                            <div className="min-w-0">
                                <p className="truncate text-sm font-semibold">CV</p>
                                <p className="truncate text-xs text-sidebar-foreground/60">
                                    {serverMode ? 'Server' : 'Command Center'}
                                </p>
                            </div>
                        </a>
                    </div>

                    <nav
                        aria-label="Admin navigation"
                        className="flex flex-wrap gap-1 px-3 pb-3 lg:flex-col lg:flex-nowrap lg:gap-1.5 lg:py-3"
                    >
                        {navItems.map(({ key, href, label, icon: Icon, external, target }) => {
                            const className = cn(
                                'flex items-center gap-2 rounded-md px-3 py-2 text-sm font-medium transition-colors',
                                active === key
                                    ? 'bg-sidebar-primary text-sidebar-primary-foreground'
                                    : 'text-sidebar-foreground/80 hover:bg-sidebar-accent hover:text-sidebar-accent-foreground',
                            );

                            return external ? (
                                <a
                                    key={key}
                                    href={href}
                                    className={className}
                                    target={target}
                                    aria-current={active === key ? 'page' : undefined}
                                >
                                    <Icon className="size-4 shrink-0" />
                                    {label}
                                </a>
                            ) : (
                                <Link
                                    key={key}
                                    href={href}
                                    className={className}
                                    aria-current={active === key ? 'page' : undefined}
                                >
                                    <Icon className="size-4 shrink-0" />
                                    {label}
                                </Link>
                            );
                        })}
                    </nav>

                    {user && (
                        <div className="mt-auto border-t border-sidebar-border p-4">
                            <div className="flex items-center gap-3">
                                <div className="flex size-9 shrink-0 items-center justify-center rounded-full bg-sidebar-accent text-sm font-semibold text-sidebar-accent-foreground">
                                    {initials(user.name)}
                                </div>
                                <div className="min-w-0 flex-1">
                                    <p className="truncate text-sm font-medium">{user.name}</p>
                                    {!local_standalone && (
                                        <p className="truncate text-xs text-sidebar-foreground/60">{user.email}</p>
                                    )}
                                </div>
                            </div>
                            <div className="mt-3 flex items-center justify-between gap-2">
                                <Badge variant="secondary" className="capitalize">
                                    {user.role}
                                </Badge>
                                <Link
                                    href="/admin/logout"
                                    method="post"
                                    as="button"
                                    className="inline-flex items-center gap-2 rounded-md px-3 py-2 text-sm font-medium text-sidebar-foreground/80 transition-colors hover:bg-sidebar-accent hover:text-sidebar-accent-foreground"
                                >
                                    <LogOut className="size-4" />
                                    Sign out
                                </Link>
                            </div>
                        </div>
                    )}
                </aside>
            </div>

            <div className="lg:pl-60">
                {status && (
                    <div className="border-b border-accent-foreground/15 bg-accent px-4 py-2 text-sm text-accent-foreground">
                        {status}
                    </div>
                )}
                <main className="p-4 sm:p-6 lg:p-8">{children}</main>
            </div>
            {local_standalone && user && active !== 'settings' && <UpdateControls serverMode={serverMode} />}
        </div>
    );
}
