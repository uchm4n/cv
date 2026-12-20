interface Props {
    categories: string[];
    topic: { id: number; name: string; category: string };
    disabled: boolean;
    errorId?: string;
}

export default function CategorySelect({ categories, topic, disabled, errorId }: Props) {
    return (
        <label className="flex flex-wrap items-center gap-2 text-sm font-medium">
            <span>
                Category<span className="sr-only"> for {topic.name}</span>
            </span>
            <select
                key={`${topic.id}-${topic.category}`}
                name="category"
                defaultValue={topic.category}
                disabled={disabled}
                aria-describedby={errorId}
                className="h-9 max-w-full rounded-md border border-input bg-background px-3 text-sm shadow-sm focus-visible:ring-1 focus-visible:ring-ring disabled:opacity-50"
            >
                {categories.map((category) => (
                    <option key={category}>{category}</option>
                ))}
            </select>
        </label>
    );
}
