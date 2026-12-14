import { Head, useForm, usePage } from '@inertiajs/react';
import { ShieldCheck } from 'lucide-react';
import type { FormEvent } from 'react';

import { Button } from '@/components/ui/button';
import { Card, CardContent } from '@/components/ui/card';
import { Input } from '@/components/ui/input';

export default function Login() {
    const { status, local_standalone } = usePage<{
        status: string | null;
        local_standalone: boolean;
    }>().props;
    const { data, setData, transform, post, processing, errors, reset } = useForm({
        email: '',
        password: '',
        remember: false,
    });

    function submit(event: FormEvent<HTMLFormElement>) {
        event.preventDefault();

        // Standalone sign-in is password-only: submit nothing else.
        transform((form) => (local_standalone ? { password: form.password } : form));
        post('/admin/login', {
            onFinish: () => reset('password'),
        });
    }

    return (
        <>
            <Head title="Admin access" />

            <div className="flex min-h-screen items-center justify-center bg-gradient-to-br from-background via-secondary/50 to-accent/40 px-4 py-12">
                <Card className="w-full max-w-sm overflow-hidden rounded-2xl border-border/80 shadow-xl">
                    <div className="h-1 w-full bg-gradient-to-r from-primary to-chart-2" />

                    <CardContent className="p-8">
                        <div className="flex size-12 items-center justify-center rounded-xl bg-primary text-primary-foreground shadow-sm">
                            <ShieldCheck className="size-6" />
                        </div>

                        <h1 className="mt-5 text-xl font-semibold tracking-tight">Admin access</h1>
                        <p className="mt-1 text-sm text-muted-foreground">Sign in to manage your CV.</p>

                        {status && (
                            <div className="mt-6 rounded-lg border border-accent-foreground/15 bg-accent px-3 py-2 text-sm text-accent-foreground">
                                {status}
                            </div>
                        )}

                        <form className="mt-6 space-y-4" onSubmit={submit}>
                            {!local_standalone && (
                                <div className="space-y-1.5">
                                    <label htmlFor="email" className="text-sm font-medium">
                                        Email
                                    </label>
                                    <Input
                                        id="email"
                                        name="email"
                                        type="email"
                                        autoComplete="email"
                                        autoFocus
                                        required
                                        placeholder="you@example.com"
                                        value={data.email}
                                        onChange={(event) => setData('email', event.target.value)}
                                        aria-invalid={Boolean(errors.email)}
                                        aria-describedby={errors.email ? 'email-error' : undefined}
                                    />
                                    {errors.email && (
                                        <p id="email-error" className="text-xs text-destructive">
                                            {errors.email}
                                        </p>
                                    )}
                                </div>
                            )}

                            <div className="space-y-1.5">
                                <label htmlFor="password" className="text-sm font-medium">
                                    Password
                                </label>
                                <Input
                                    id="password"
                                    name="password"
                                    type="password"
                                    autoComplete="current-password"
                                    autoFocus={local_standalone}
                                    required
                                    placeholder="••••••••"
                                    value={data.password}
                                    onChange={(event) => setData('password', event.target.value)}
                                    aria-invalid={Boolean(errors.password)}
                                    aria-describedby={errors.password ? 'password-error' : undefined}
                                />
                                {errors.password && (
                                    <p id="password-error" className="text-xs text-destructive">
                                        {errors.password}
                                    </p>
                                )}
                            </div>

                            {!local_standalone && (
                                <label
                                    htmlFor="remember"
                                    className="flex items-center gap-2 text-sm text-muted-foreground"
                                >
                                    <input
                                        id="remember"
                                        name="remember"
                                        type="checkbox"
                                        checked={data.remember}
                                        onChange={(event) => setData('remember', event.target.checked)}
                                        className="size-4 rounded border-input accent-primary"
                                    />
                                    Remember me
                                </label>
                            )}

                            <Button type="submit" className="w-full" disabled={processing}>
                                {processing ? 'Signing in…' : 'Sign in'}
                            </Button>
                        </form>

                        <p className="mt-6 text-center text-xs text-muted-foreground">Authorized personnel only.</p>
                    </CardContent>
                </Card>
            </div>
        </>
    );
}
