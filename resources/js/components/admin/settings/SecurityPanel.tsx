import { router, useForm } from '@inertiajs/react';
import { useState } from 'react';

import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Input } from '@/components/ui/input';

interface SecurityPanelProps {
    passwordEnabled: boolean;
}

export default function SecurityPanel({ passwordEnabled }: SecurityPanelProps) {
    const setForm = useForm({ current_password: '', password: '', password_confirmation: '' });
    const disableForm = useForm({ current_password: '' });
    const [locking, setLocking] = useState(false);

    return (
        <div className="space-y-6">
            <Card>
                <CardHeader>
                    <CardTitle>Workspace password</CardTitle>
                    <CardDescription>
                        {passwordEnabled
                            ? 'Password protection is on. Changing or turning it off requires the current password and signs out your other sessions.'
                            : 'Password protection is off: launch tickets open this workspace directly. Set a password to require it on every launch.'}
                    </CardDescription>
                </CardHeader>
                <CardContent>
                    <form
                        onSubmit={(event) => {
                            event.preventDefault();
                            setForm.put('/admin/settings/password', {
                                onSuccess: () => setForm.reset(),
                                onFinish: () => setForm.reset('password', 'password_confirmation'),
                            });
                        }}
                        className="space-y-4"
                    >
                        {passwordEnabled && (
                            <div className="space-y-2">
                                <label htmlFor="current-password" className="text-sm font-medium">
                                    Current password
                                </label>
                                <Input
                                    id="current-password"
                                    type="password"
                                    value={setForm.data.current_password}
                                    onChange={(event) => setForm.setData('current_password', event.target.value)}
                                    autoComplete="current-password"
                                    aria-invalid={Boolean(setForm.errors.current_password)}
                                    aria-describedby={
                                        setForm.errors.current_password ? 'current-password-error' : undefined
                                    }
                                />
                                {setForm.errors.current_password && (
                                    <p id="current-password-error" className="text-xs text-destructive">
                                        {setForm.errors.current_password}
                                    </p>
                                )}
                            </div>
                        )}
                        <div className="space-y-2">
                            <label htmlFor="new-password" className="text-sm font-medium">
                                {passwordEnabled ? 'New password' : 'Password'}
                            </label>
                            <Input
                                id="new-password"
                                type="password"
                                value={setForm.data.password}
                                onChange={(event) => setForm.setData('password', event.target.value)}
                                autoComplete="new-password"
                                aria-invalid={Boolean(setForm.errors.password)}
                                aria-describedby={setForm.errors.password ? 'new-password-error' : undefined}
                            />
                            <p className="text-xs text-muted-foreground">6 to 72 bytes.</p>
                            {setForm.errors.password && (
                                <p id="new-password-error" className="text-xs text-destructive">
                                    {setForm.errors.password}
                                </p>
                            )}
                        </div>
                        <div className="space-y-2">
                            <label htmlFor="new-password-confirmation" className="text-sm font-medium">
                                Confirm password
                            </label>
                            <Input
                                id="new-password-confirmation"
                                type="password"
                                value={setForm.data.password_confirmation}
                                onChange={(event) => setForm.setData('password_confirmation', event.target.value)}
                                autoComplete="new-password"
                                aria-invalid={Boolean(setForm.errors.password_confirmation)}
                                aria-describedby={
                                    setForm.errors.password_confirmation ? 'new-password-confirmation-error' : undefined
                                }
                            />
                            {setForm.errors.password_confirmation && (
                                <p id="new-password-confirmation-error" className="text-xs text-destructive">
                                    {setForm.errors.password_confirmation}
                                </p>
                            )}
                        </div>
                        <Button type="submit" disabled={setForm.processing}>
                            {setForm.processing
                                ? 'Saving…'
                                : passwordEnabled
                                  ? 'Change password'
                                  : 'Turn on password protection'}
                        </Button>
                    </form>

                    {passwordEnabled && (
                        <form
                            onSubmit={(event) => {
                                event.preventDefault();
                                disableForm.delete('/admin/settings/password', {
                                    onFinish: () => disableForm.reset('current_password'),
                                });
                            }}
                            className="mt-6 space-y-3 border-t pt-4"
                        >
                            <div className="space-y-2">
                                <label htmlFor="disable-password" className="text-sm font-medium">
                                    Current password to turn protection off
                                </label>
                                <Input
                                    id="disable-password"
                                    type="password"
                                    value={disableForm.data.current_password}
                                    onChange={(event) => disableForm.setData('current_password', event.target.value)}
                                    autoComplete="current-password"
                                    aria-invalid={Boolean(disableForm.errors.current_password)}
                                    aria-describedby={
                                        disableForm.errors.current_password ? 'disable-password-error' : undefined
                                    }
                                />
                                {disableForm.errors.current_password && (
                                    <p id="disable-password-error" className="text-xs text-destructive">
                                        {disableForm.errors.current_password}
                                    </p>
                                )}
                            </div>
                            <Button type="submit" variant="outline" disabled={disableForm.processing}>
                                {disableForm.processing ? 'Turning off…' : 'Turn off password protection'}
                            </Button>
                        </form>
                    )}
                </CardContent>
            </Card>

            <Card>
                <CardHeader>
                    <CardTitle>Lock</CardTitle>
                    <CardDescription>
                        Locking signs out every tab, revokes outstanding launch tickets, and drops live connections.
                    </CardDescription>
                </CardHeader>
                <CardContent>
                    <Button
                        type="button"
                        variant="outline"
                        disabled={locking}
                        onClick={() => {
                            setLocking(true);
                            router.post('/admin/lock', {}, { onFinish: () => setLocking(false) });
                        }}
                    >
                        {locking ? 'Locking…' : 'Lock workspace'}
                    </Button>
                </CardContent>
            </Card>
        </div>
    );
}
