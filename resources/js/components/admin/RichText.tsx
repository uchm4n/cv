import { Bold, Italic } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';

import { cn } from '@/lib/utils';

interface RichTextProps {
    value: string;
    onChange: (html: string) => void;
    label: string;
    className?: string;
}

export default function RichText({ value, onChange, label, className }: RichTextProps) {
    const editorRef = useRef<HTMLDivElement>(null);
    const [focused, setFocused] = useState(false);

    useEffect(() => {
        const editor = editorRef.current;
        if (editor && !focused && editor.innerHTML !== value) {
            editor.innerHTML = value;
        }
    }, [value, focused]);

    function runCommand(command: 'bold' | 'italic') {
        const editor = editorRef.current;
        if (!editor) return;
        editor.focus();
        document.execCommand(command);
        onChange(editor.innerHTML);
    }

    return (
        <div className={cn('overflow-hidden rounded-md border border-input bg-transparent shadow-sm', className)}>
            <div className="flex items-center gap-1 border-b border-input bg-muted/50 px-2 py-1">
                <button
                    type="button"
                    aria-label="Bold"
                    title="Bold"
                    onMouseDown={(event) => event.preventDefault()}
                    onClick={() => runCommand('bold')}
                    className="inline-flex size-7 items-center justify-center rounded text-muted-foreground hover:bg-accent hover:text-accent-foreground"
                >
                    <Bold className="size-4" />
                </button>
                <button
                    type="button"
                    aria-label="Italic"
                    title="Italic"
                    onMouseDown={(event) => event.preventDefault()}
                    onClick={() => runCommand('italic')}
                    className="inline-flex size-7 items-center justify-center rounded text-muted-foreground hover:bg-accent hover:text-accent-foreground"
                >
                    <Italic className="size-4" />
                </button>
            </div>
            <div
                ref={editorRef}
                role="textbox"
                aria-label={label}
                aria-multiline="true"
                contentEditable
                suppressContentEditableWarning
                className="min-h-20 w-full px-3 py-2 text-sm outline-none"
                onInput={(event) => onChange(event.currentTarget.innerHTML)}
                onFocus={() => setFocused(true)}
                onBlur={() => setFocused(false)}
            />
        </div>
    );
}
