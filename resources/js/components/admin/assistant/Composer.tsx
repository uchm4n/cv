import { Send } from 'lucide-react';
import { useState } from 'react';

import { Button } from '@/components/ui/button';
import { Textarea } from '@/components/ui/textarea';

interface ComposerProps {
    onSend: (message: string) => void;
    disabled: boolean;
    placeholder?: string;
}

export default function Composer({ onSend, disabled, placeholder }: ComposerProps) {
    const [value, setValue] = useState('');

    function send() {
        const message = value.trim();

        if (!message || disabled) {
            return;
        }

        onSend(message);
        setValue('');
    }

    return (
        <div className="flex items-end gap-2 border-t border-border pt-3">
            <Textarea
                value={value}
                onChange={(event) => setValue(event.target.value)}
                onKeyDown={(event) => {
                    if (event.key === 'Enter' && !event.shiftKey) {
                        event.preventDefault();
                        send();
                    }
                }}
                rows={2}
                disabled={disabled}
                placeholder={placeholder ?? (disabled ? 'Assistant is thinking…' : 'Ask about your CV or pipeline…')}
                className="min-h-10 resize-none"
                aria-label="Assistant message"
            />
            <Button
                size="icon"
                onClick={send}
                disabled={disabled || value.trim().length === 0}
                aria-label="Send message"
            >
                <Send />
            </Button>
        </div>
    );
}
