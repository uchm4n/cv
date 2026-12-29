(() => {
    const MARKERS = ['captcha', 'recaptcha', 'hcaptcha', 'turnstile'];
    const FILLABLE = ['text', 'email', 'tel', 'url', 'textarea', 'select'];
    const SELECTOR = [
        'input:not([type=hidden]):not([type=search])',
        'textarea',
        'select',
        'button',
        'a[href]',
        '[role=button]',
        '[role=link]',
        '[role=combobox]',
        '[role=menuitem]',
        '[role=option]',
        '[role=checkbox]',
        '[role=radio]',
    ].join(',');
    const clean = (value) => (value || '').replace(/\s+/g, ' ').trim();

    const APPLY = [
        'apply',
        'apply now',
        'easy apply',
        'quick apply',
        'start application',
        'respond',
        'відгукнутися',
        'відгукнутися на вакансію',
        'подати заявку',
        'подати відгук',
        'відкликатися',
        'откликнуться',
        'откликнуться на вакансию',
        'подать заявку',
    ];
    const FINAL = [
        'submit',
        'send',
        'finish',
        'complete',
        'надіслати',
        'відправити',
        'завершити',
        'закінчити',
        'отправить',
        'завершить',
        'закончить',
    ];

    const roots = [];
    const collectRoots = (root) => {
        roots.push(root);
        root.querySelectorAll('*').forEach((el) => {
            if (el.shadowRoot) collectRoots(el.shadowRoot);
            if (el.tagName === 'IFRAME' || el.tagName === 'FRAME') {
                try {
                    const child = el.contentDocument;
                    if (child) collectRoots(child);
                } catch {
                    // Cross-origin frame documents are inaccessible; skip them.
                }
            }
        });
    };
    collectRoots(document);

    roots.forEach((root) => {
        root.querySelectorAll('[data-apply-ref]').forEach((el) => el.removeAttribute('data-apply-ref'));
    });

    const isVisible = (el) => {
        if (!el.isConnected) return false;
        const style = (el.ownerDocument.defaultView || window).getComputedStyle(el);
        if (style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse') return false;
        const rect = el.getBoundingClientRect();
        return rect.width > 0 && rect.height > 0;
    };

    const formOf = (el) => {
        // `el.form` honors the HTML form="id" association for controls rendered
        // outside their <form> (sticky footers, portals); `closest` covers the rest.
        const form = el.form || el.closest('form');
        if (!form) return { form_action: null, form_method: null, form_field_count: 0 };

        const count = Array.from(form.elements).filter((node) => {
            const tag = node.tagName.toLowerCase();
            if (!['input', 'textarea', 'select'].includes(tag) || node.disabled) return false;
            if (tag === 'input') {
                const type = (node.getAttribute('type') || 'text').toLowerCase();
                if (!['text', 'email', 'tel', 'url', 'file'].includes(type)) return false;
            }
            return isVisible(node);
        }).length;

        return {
            form_action: form.getAttribute('action') || null,
            form_method: (form.getAttribute('method') || '').toLowerCase() || null,
            form_field_count: count,
        };
    };

    const generation = (() => {
        if (window.crypto && typeof window.crypto.randomUUID === 'function') {
            try {
                return window.crypto.randomUUID();
            } catch {
                // Fall through to the timestamp fallback.
            }
        }
        // Monotonic per page, so two fallback ids cannot collide within a millisecond.
        window.__applyGeneration = (window.__applyGeneration || 0) + 1;
        return `${Date.now().toString(36)}-${window.__applyGeneration}`;
    })();

    const kindOf = (el) => {
        const tag = el.tagName.toLowerCase();
        const role = (el.getAttribute('role') || '').toLowerCase();

        // ARIA checkable roles win over the host tag, so shadcn/Radix buttons and divs count as checkables.
        if (role === 'checkbox') return 'checkbox';
        if (role === 'radio') return 'radio';

        if (tag === 'textarea') return 'textarea';
        if (tag === 'select') return 'select';
        if (tag === 'input') {
            const type = (el.getAttribute('type') || 'text').toLowerCase();
            if (type === 'submit' || type === 'button' || type === 'reset' || type === 'image') return 'button';
            if (type === 'password') return 'password';
            if (['text', 'email', 'tel', 'url', 'checkbox', 'radio', 'file'].includes(type)) return type;
            return 'text';
        }
        if (tag === 'button') return 'button';
        if (tag === 'a' || role === 'link') return 'link';
        if (role === 'combobox') return 'select';
        if (role === 'button' || role === 'menuitem' || role === 'option') return 'button';
        return 'other';
    };

    const labelOf = (el, tag, kind) => {
        const parts = [];
        const add = (value) => {
            const text = clean(value).slice(0, 160);
            if (text && !parts.includes(text)) parts.push(text);
        };

        if (el.labels) Array.from(el.labels).forEach((label) => add(label.innerText));

        const labelledBy = el.getAttribute('aria-labelledby');
        if (labelledBy) {
            labelledBy.split(/\s+/).forEach((id) => {
                const target = document.getElementById(id);
                if (target) add(target.innerText);
            });
        }

        add(el.getAttribute('aria-label'));
        if (['button', 'link', 'checkbox', 'radio'].includes(kind)) {
            add(el.innerText);
            add(el.textContent);
        }
        if (tag === 'input' && (el.type === 'submit' || el.type === 'button' || el.type === 'reset')) add(el.value);
        add(el.getAttribute('alt'));
        add(el.getAttribute('placeholder'));

        return parts.join(' / ');
    };

    const groupLabelOf = (el) => {
        const fieldset = el.closest('fieldset');
        if (fieldset) {
            const legend = Array.from(fieldset.children).find((child) => child.tagName === 'LEGEND');
            const text = clean(legend && legend.innerText);
            if (text) return text.slice(0, 160);
        }

        const group = el.closest('[role=group], [role=radiogroup]');
        if (group) {
            const labelledBy = (group.getAttribute('aria-labelledby') || '')
                .split(/\s+/)
                .map((id) => document.getElementById(id))
                .filter(Boolean)
                .map((node) => node.innerText)
                .join(' ');
            const text = clean(group.getAttribute('aria-label') || labelledBy);
            if (text) return text.slice(0, 160);
        }

        let node = el.parentElement;
        for (let depth = 0; node && depth < 3; depth += 1) {
            const heading = Array.from(node.children).find((child) => /^H[1-6]$/.test(child.tagName));
            const text = clean(heading && heading.innerText);
            if (text) return text.slice(0, 160);
            node = node.parentElement;
        }

        return '';
    };

    const nearbyOf = (el) => {
        const parts = [];
        const add = (value) => {
            const text = clean(value);
            if (text && text.length <= 160 && !parts.includes(text)) parts.push(text);
        };

        add(el.getAttribute('name'));
        add(el.id);
        add(el.getAttribute('title'));

        let node = el.parentElement;
        for (let depth = 0; node && depth < 3; depth += 1) {
            const controls = node.querySelectorAll(
                'input, textarea, select, button, a[href], [role=button], [role=combobox], [role=checkbox]',
            );
            const text = clean(node.innerText);
            if (controls.length <= 1 && text && text.length <= 120) {
                add(text);
                break;
            }
            node = node.parentElement;
        }

        return parts.join(' / ');
    };

    const isApplyHref = (href) => {
        const value = (href || '').toLowerCase();
        if (!value) return false;
        if (value === 'apply' || value === '#apply' || value === '/apply') return true;
        if (value.endsWith('#apply')) return true;
        return value
            .split(/[?#]/)[0]
            .split('/')
            .filter(Boolean)
            .some((segment) => segment === 'apply' || segment === 'apply-now' || segment === 'apply-here');
    };

    const applySignal = (el, label, href) => {
        const lower = (value) => (value || '').toLowerCase();
        const text = lower(label);

        // A final control (submit/send/finish/complete) is never an apply entry.
        if (FINAL.some((marker) => text.includes(marker))) return false;

        const matches = (value) => APPLY.some((marker) => value.includes(marker));

        return (
            matches(text) ||
            matches(lower(nearbyOf(el))) ||
            matches(lower(el.id)) ||
            matches(lower(el.getAttribute('name'))) ||
            isApplyHref(href)
        );
    };

    const optionsOf = (el, tag) => {
        const options = [];

        if (tag === 'select') {
            Array.from(el.options).forEach((option) => {
                const text = clean(option.textContent);
                if (text) options.push(text);
            });
        } else if (tag === 'input' && el.type === 'radio' && el.name) {
            Array.from(document.querySelectorAll('input[type=radio]'))
                .filter((radio) => radio.name === el.name)
                .forEach((radio) => {
                    const text = clean(radio.labels && radio.labels[0] ? radio.labels[0].innerText : radio.value);
                    if (text) options.push(text);
                });
        }

        return options;
    };

    const refs = new Map();
    const seen = new Set();
    const candidates = [];

    roots.forEach((root) => {
        root.querySelectorAll(SELECTOR).forEach((el) => {
            if (seen.has(el)) return;
            seen.add(el);

            if (el.matches(':disabled') || el.getAttribute('aria-disabled') === 'true') return;

            const tag = el.tagName.toLowerCase();
            const isFile = tag === 'input' && (el.getAttribute('type') || '').toLowerCase() === 'file';
            if (!isFile && !isVisible(el)) return;

            candidates.push(el);
        });
    });

    const elements = candidates.map((el, index) => {
        const reference = index + 1;
        const tag = el.tagName.toLowerCase();
        const kind = kindOf(el);
        const name = clean(el.getAttribute('name')) || null;
        let value = null;

        if (!['checkbox', 'radio', 'file', 'button', 'link'].includes(kind)) {
            value = clean(el.value) || null;
        }

        refs.set(reference, el);
        el.setAttribute('data-apply-ref', String(reference));

        const label = labelOf(el, tag, kind);

        return {
            ref: reference,
            kind,
            tag,
            label,
            nearby: nearbyOf(el),
            group_label: groupLabelOf(el) || null,
            name,
            value,
            required: el.required === true || el.getAttribute('aria-required') === 'true',
            checked: el.checked === true,
            options: optionsOf(el, tag),
            href: tag === 'a' && el.href ? el.href : null,
            target: el.getAttribute('target') || null,
            ...formOf(el),
            apply: applySignal(el, label, el.href || ''),
            // A button's default type is submit, but it only submits through a form owner.
            submit:
                kind === 'button' &&
                ((tag === 'button' && el.type === 'submit' && el.form !== null) ||
                    (tag === 'input' && (el.type === 'submit' || el.type === 'image'))),
        };
    });

    const fillable = elements.filter((element) => FILLABLE.includes(element.kind)).length;
    const fileInputs = document.querySelectorAll('input[type=file]').length;
    const labeled = elements.some(
        (element) =>
            !['button', 'link', 'other'].includes(element.kind) &&
            /(name|email|phone|resume|cv)/i.test(`${element.label} ${element.name || ''}`),
    );

    const hasPassword = Array.from(document.querySelectorAll('input[type=password]')).some(isVisible);

    // A challenge is only a visible widget or frame whose id/class/src names a CAPTCHA.
    // Footer text ("protected by reCAPTCHA"), hidden widgets, passive badges, and tiny
    // tracking images are noise.
    const hasMarker = (value) => MARKERS.some((marker) => (value || '').toLowerCase().includes(marker));
    const isPassiveBadge = (node) => {
        const identity = `${node.id} ${node.getAttribute('class') || ''}`.toLowerCase();
        if (identity.includes('grecaptcha-badge') || identity.includes('rc-anchor')) return true;

        const src = node.getAttribute('src') || '';
        if (!src) return false;

        try {
            return new URL(src, location.href).searchParams.get('size') === 'invisible';
        } catch {
            return false;
        }
    };
    const isMeaningful = (node) => {
        const rect = node.getBoundingClientRect();
        return rect.width > 20 || rect.height > 20;
    };
    const hasCaptcha = Array.from(document.querySelectorAll('[id], [class], [src]')).some(
        (node) =>
            isVisible(node) &&
            isMeaningful(node) &&
            !isPassiveBadge(node) &&
            (hasMarker(node.id) || hasMarker(node.getAttribute('class')) || hasMarker(node.getAttribute('src'))),
    );

    const activeDialog = Array.from(document.querySelectorAll('[role=dialog][aria-modal=true]')).find(isVisible);
    const dialog = activeDialog ? clean(activeDialog.innerText).slice(0, 500) || null : null;

    let fullText = '';
    if (document.body) {
        const clone = document.body.cloneNode(true);
        clone
            .querySelectorAll('script, style, noscript, template, svg, nav, header, footer, aside')
            .forEach((node) => node.remove());

        // innerText on a detached clone falls back to textContent, so give the clone
        // layout inside an offscreen holder and read it from there.
        const holder = document.createElement('div');
        holder.setAttribute('aria-hidden', 'true');
        holder.style.cssText = 'position:fixed;top:0;left:-100000px;width:1200px;';
        holder.appendChild(clone);
        document.body.appendChild(holder);

        try {
            fullText = holder.innerText || '';
        } finally {
            holder.remove();
        }

        fullText = fullText
            .replace(/[ \t]+/g, ' ')
            .replace(/\n{3,}/g, '\n\n')
            .trim();
    }

    window.__applyRefs = refs;
    window.__applyResolve = (ref) => {
        const el = window.__applyRefs.get(ref);
        return el && el.isConnected ? el : null;
    };

    return JSON.stringify({
        url: location.href,
        title: document.title,
        text: fullText.slice(0, 12000),
        language: clean(document.documentElement.lang).slice(0, 20),
        has_form: fillable >= 3 || fileInputs > 0 || labeled,
        has_password: hasPassword,
        has_captcha: hasCaptcha,
        generation,
        dialog,
        elements,
    });
})();
