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

    const collectRoots = (root, into) => {
        into.push(root);
        root.querySelectorAll('*').forEach((el) => {
            if (el.shadowRoot) collectRoots(el.shadowRoot, into);
            if (el.tagName === 'IFRAME' || el.tagName === 'FRAME') {
                try {
                    const child = el.contentDocument;
                    if (child) collectRoots(child, into);
                } catch {
                    // Cross-origin frame documents are inaccessible; skip them.
                }
            }
        });
        return into;
    };
    const roots = collectRoots(document, []);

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

    const composedParent = (node) => {
        if (!node) return null;
        if (node.parentElement) return node.parentElement;
        const root = typeof node.getRootNode === 'function' ? node.getRootNode() : null;
        return root && root.host ? root.host : null;
    };

    const owningRoot = (el) =>
        typeof el.getRootNode === 'function' ? el.getRootNode() : el.ownerDocument || document;
    const findById = (el, id) => {
        if (!id) return null;
        const root = owningRoot(el);
        if (root && typeof root.getElementById === 'function') {
            const found = root.getElementById(id);
            if (found) return found;
        }
        if (root && typeof root.querySelectorAll === 'function') {
            return Array.from(root.querySelectorAll('[id]')).find((node) => node.id === id) || null;
        }
        return null;
    };

    const rendered = (el) => {
        if (!el.isConnected) return false;
        const win = el.ownerDocument.defaultView || window;
        let node = el;
        while (node) {
            if (node.nodeType === 1) {
                if (node.hasAttribute('hidden') || node.hasAttribute('inert') || node.inert === true) return false;
                const style = win.getComputedStyle(node);
                if (style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse') {
                    return false;
                }
            }
            node = composedParent(node);
        }
        return true;
    };

    const visuallyHidden = (el) => {
        const win = el.ownerDocument.defaultView || window;
        const rect = el.getBoundingClientRect();
        if (rect.width <= 1 || rect.height <= 1) return true;

        let node = el;
        while (node) {
            if (node.nodeType === 1) {
                const style = win.getComputedStyle(node);
                if (parseFloat(style.opacity) === 0) return true;

                const clip = (style.clip || '').replace(/\s+/g, '');
                if (clip.startsWith('rect(')) {
                    const parts = clip
                        .slice(5, -1)
                        .split(',')
                        .map((part) => parseFloat(part));
                    if (
                        parts.length === 4 &&
                        parts.every(Number.isFinite) &&
                        (parts[1] - parts[3] <= 1 || parts[2] - parts[0] <= 1)
                    ) {
                        return true;
                    }
                }

                if ((style.clipPath || '').replace(/\s+/g, '').includes('inset(50%)')) return true;
            }
            node = composedParent(node);
        }
        return false;
    };

    const headingOf = (node) => {
        if (!node || node.nodeType !== 1) return '';
        const tag = node.tagName.toLowerCase();
        const role = (node.getAttribute('role') || '').toLowerCase();
        if (!/^h[1-6]$/.test(tag) && role !== 'heading') return '';
        return clean(node.innerText).slice(0, 160);
    };

    const sectionOf = (el) => {
        const form = el.form || el.closest('form');
        const scan = (node) => {
            const own = headingOf(node);
            if (own) return own;
            for (let sibling = node.previousElementSibling; sibling; sibling = sibling.previousElementSibling) {
                const text = headingOf(sibling);
                if (text) return text;
            }
            for (const child of node.children) {
                const text = headingOf(child);
                if (text) return text;
            }
            return '';
        };

        let found = scan(el);
        if (found) return found;

        let node = el.parentElement;
        let depth = 0;
        const limit = form ? Infinity : 4;
        while (node && depth < limit) {
            found = scan(node);
            if (found) return found;
            if (node === form) break;
            node = node.parentElement;
            depth += 1;
        }
        return '';
    };

    const ATTRIBUTES = [
        'name',
        'id',
        'autocomplete',
        'placeholder',
        'inputmode',
        'pattern',
        'minlength',
        'maxlength',
        'min',
        'max',
        'step',
        'accept',
    ];
    const BOOLEAN_ATTRIBUTES = ['multiple', 'required', 'readonly', 'disabled'];

    const descriptorOf = (el, tag) => {
        const escape = (value) => String(value).slice(0, 80).replace(/"/g, '&quot;');
        let html = `<${tag}`;
        if (tag === 'input') html += ` type="${escape(el.type || 'text')}"`;
        ATTRIBUTES.forEach((name) => {
            const value = el.getAttribute(name);
            if (value !== null) html += ` ${name}="${escape(value)}"`;
        });
        BOOLEAN_ATTRIBUTES.forEach((name) => {
            if (el.hasAttribute(name)) html += ` ${name}`;
        });
        const role = el.getAttribute('role');
        if (role !== null) html += ` role="${escape(role)}"`;
        html += '>';
        return html.slice(0, 240);
    };

    const formIndexes = new Map();
    const formIndexOf = (el) => {
        const form = el.form || el.closest('form');
        if (!form) return 0;
        if (!formIndexes.has(form)) formIndexes.set(form, formIndexes.size + 1);
        return formIndexes.get(form);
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
        if (role === 'combobox') return 'select';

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
                const target = findById(el, id);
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
                .map((id) => findById(group, id))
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
            Array.from(owningRoot(el).querySelectorAll('input[type=radio]'))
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
            if (!isFile && !rendered(el)) return;

            candidates.push(el);
        });
    });

    const elements = candidates.map((el, index) => {
        const reference = index + 1;
        const tag = el.tagName.toLowerCase();
        const kind = kindOf(el);
        const name = clean(el.getAttribute('name')) || null;
        let value = null;

        if (kind === 'select' && tag !== 'select') {
            const current = tag === 'input' ? clean(el.value) : clean(el.innerText);
            value =
                clean(el.getAttribute('aria-valuetext')).slice(0, 120) ||
                current.slice(0, 120) ||
                null;
        } else if (!['checkbox', 'radio', 'file', 'button', 'link'].includes(kind)) {
            value = clean(el.value) || null;
        }

        refs.set(reference, el);
        el.setAttribute('data-apply-ref', String(reference));

        const label = labelOf(el, tag, kind);
        const isRendered = rendered(el);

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
            html: descriptorOf(el, tag),
            section: sectionOf(el) || null,
            dom_id: clean(el.id) || null,
            hidden: isRendered && visuallyHidden(el),
            form_index: formIndexOf(el),
        };
    });

    const fillable = elements.filter((element) => FILLABLE.includes(element.kind)).length;
    const fileInputs = roots.reduce(
        (count, root) => count + root.querySelectorAll('input[type=file]').length,
        0,
    );
    const labeled = elements.some(
        (element) =>
            !['button', 'link', 'other'].includes(element.kind) &&
            /(name|email|phone|resume|cv)/i.test(`${element.label} ${element.name || ''}`),
    );

    const hasPassword = roots.some((root) =>
        Array.from(root.querySelectorAll('input[type=password]')).some(isVisible),
    );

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
            const base = (node.ownerDocument && node.ownerDocument.location
                ? node.ownerDocument.location.href
                : location.href);
            return new URL(src, base).searchParams.get('size') === 'invisible';
        } catch {
            return false;
        }
    };
    const isMeaningful = (node) => {
        const rect = node.getBoundingClientRect();
        return rect.width > 20 || rect.height > 20;
    };
    const hasCaptcha = roots.some((root) =>
        Array.from(root.querySelectorAll('[id], [class], [src]')).some(
            (node) =>
                isVisible(node) &&
                isMeaningful(node) &&
                !isPassiveBadge(node) &&
                (hasMarker(node.id) || hasMarker(node.getAttribute('class')) || hasMarker(node.getAttribute('src'))),
        ),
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

    const normalizeOption = (text) => (text || '').replace(/\s+/g, ' ').trim().toLowerCase();
    const optionText = (el) => clean(el.innerText || el.textContent);
    const visibleOptions = () => {
        const seen = new Set();
        const options = [];
        collectRoots(document, []).forEach((root) => {
            root.querySelectorAll('[role=option]').forEach((el) => {
                if (seen.has(el) || !isVisible(el)) return;
                seen.add(el);
                options.push(el);
            });
        });
        return options;
    };
    window.__applyOptions = () => visibleOptions().map(optionText).filter(Boolean);
    window.__applyPickOption = (text) => {
        const wanted = normalizeOption(text);
        const option = visibleOptions().find((el) => normalizeOption(optionText(el)) === wanted);
        if (!option) return false;
        option.click();
        return true;
    };

    const documents = new Set();
    roots.forEach((root) => {
        const doc = root.ownerDocument || root;
        if (doc.documentElement) documents.add(doc);
    });
    if (window.__applyObserver) window.__applyObserver.disconnect();
    window.__applySeq = window.__applySeq || 0;
    window.__applyObserver = new MutationObserver(() => {
        window.__applySeq += 1;
    });
    documents.forEach((doc) => {
        window.__applyObserver.observe(doc.documentElement, { childList: true, subtree: true });
    });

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
