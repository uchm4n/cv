(() => {
    const overlay = document.createElement('div');
    overlay.style.cssText =
        'position:fixed;pointer-events:none;border:2px solid #2563eb;background:rgba(37,99,235,.10);z-index:2147483647;display:none';
    const label = document.createElement('div');
    label.style.cssText =
        'position:fixed;pointer-events:none;background:#2563eb;color:#fff;font:11px/1.4 monospace;padding:2px 6px;z-index:2147483647;display:none;border-radius:3px;white-space:nowrap';
    document.body.appendChild(overlay);
    document.body.appendChild(label);

    let mode = 'field';

    const BLOCK_TAGS = new Set([
        'P',
        'DIV',
        'LI',
        'BR',
        'TR',
        'H1',
        'H2',
        'H3',
        'H4',
        'H5',
        'H6',
        'SECTION',
        'ARTICLE',
        'UL',
        'OL',
        'BLOCKQUOTE',
        'TABLE',
        'HEADER',
        'FOOTER',
    ]);

    function selectorFor(el) {
        const test = el.getAttribute && el.getAttribute('data-test');
        if (test) {
            // Preserve the value verbatim (spaces included, e.g.
            // "job-tile-title-link UpCLink"); only escape what would break
            // out of the quoted attribute selector.
            return `[data-test="${test.replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"]`;
        }
        // Auto-generated ids (…-4, …-12) are unique per item and change every
        // fetch — never base a selector on them; classes stay stable.
        if (el.id && !/-\d+$/.test(el.id)) {
            try {
                const selector = '#' + CSS.escape(el.id);
                if (document.querySelectorAll(selector).length === 1) return selector;
            } catch {
                /* fall through to tag + classes */
            }
        }
        const tag = el.tagName.toLowerCase();
        const classes = [...el.classList].join('.');
        return classes ? `${tag}.${classes}` : tag;
    }

    function countFor(el) {
        try {
            return document.querySelectorAll(selectorFor(el)).length;
        } catch {
            return 0;
        }
    }

    function meaningful(el) {
        return Boolean(el.id) || el.hasAttribute('data-test') || el.classList.length > 0;
    }

    // Clicks land on the innermost node under the cursor. Climb past bare tags
    // (plain spans/divs) so a field pick lands on its meaningful container.
    function closestMeaningful(el) {
        let current = el;
        while (current && current !== document.body && !meaningful(current)) {
            current = current.parentElement;
        }
        return current && current !== document.body ? current : el;
    }

    // For the list pick: among meaningful ancestors whose signature repeats at
    // least 3 times, choose the one whose first match carries the most text
    // (the card container, not an inner repeated part like a clamp wrapper);
    // ties go to the higher ancestor.
    function repeatedAncestor(el) {
        let best = null;
        let current = el;
        while (current && current !== document.body) {
            if (meaningful(current) && countFor(current) >= 3) {
                const firstMatch = document.querySelector(selectorFor(current));
                const score = firstMatch ? (firstMatch.textContent || '').length : 0;
                if (!best || score >= best.score) {
                    best = { element: current, score };
                }
            }
            current = current.parentElement;
        }
        return best ? best.element : null;
    }

    function resolveTarget(el) {
        return mode === 'list' ? repeatedAncestor(el) || closestMeaningful(el) : closestMeaningful(el);
    }

    // Well-formatted plain text: block elements become line breaks, list items
    // get bullets, consecutive whitespace collapses.
    function formattedText(el, limit) {
        const clone = el.cloneNode(true);
        clone.querySelectorAll('script,style,noscript,template,svg').forEach((node) => node.remove());

        let text = '';
        const walk = (node) => {
            if (node.nodeType === Node.TEXT_NODE) {
                text += node.textContent.replace(/\s+/g, ' ');
                return;
            }
            if (node.nodeType !== Node.ELEMENT_NODE) return;
            const tag = node.tagName;
            const block = BLOCK_TAGS.has(tag);
            if (tag === 'BR') {
                text += '\n';
                return;
            }
            if (block) text += '\n';
            if (tag === 'LI') text += '• ';
            for (const child of node.childNodes) walk(child);
            if (block) text += '\n';
        };
        walk(clone);

        return text
            .replace(/\n{3,}/g, '\n\n')
            .split('\n')
            .map((line) => line.trim())
            .filter((line) => line.length > 0)
            .join('\n')
            .slice(0, limit);
    }

    let current = null;

    function highlight(el) {
        current = el;
        const rect = el.getBoundingClientRect();
        overlay.style.display = 'block';
        overlay.style.left = rect.left + 'px';
        overlay.style.top = rect.top + 'px';
        overlay.style.width = rect.width + 'px';
        overlay.style.height = rect.height + 'px';
        label.textContent = `${selectorFor(el)} ×${countFor(el)}`;
        label.style.display = 'block';
        label.style.left = rect.left + 'px';
        label.style.top = Math.max(0, rect.top - 22) + 'px';
    }

    document.addEventListener(
        'mouseover',
        (event) => {
            if (event.target === overlay || event.target === label) return;
            if (event.target instanceof Element) highlight(resolveTarget(event.target));
        },
        true,
    );
    document.addEventListener(
        'scroll',
        () => {
            if (current) highlight(current);
        },
        true,
    );
    window.addEventListener('resize', () => {
        if (current) highlight(current);
    });

    window.addEventListener('message', (event) => {
        if (event.data && event.data.type === 'scheduled-picker:mode') {
            mode = event.data.mode === 'list' ? 'list' : 'field';
            if (current) highlight(resolveTarget(current));
        }
    });

    document.addEventListener(
        'click',
        (event) => {
            event.preventDefault();
            event.stopPropagation();
            const target = event.target;
            if (!(target instanceof Element)) return;

            const fieldElement = closestMeaningful(target);
            const listElement = repeatedAncestor(target) || fieldElement;
            const link = fieldElement.closest
                ? fieldElement.closest('a') || fieldElement.querySelector('a[href]')
                : null;
            // The posting link inside the repeated card: lets a list pick fill
            // the URL field in the same click.
            const listLink = listElement.tagName === 'A' ? listElement : listElement.querySelector('a[href]');

            // Position of the picked element among same-selector matches inside
            // the list item (0-based): disambiguates repeated blocks within a
            // card, e.g. the title clamp vs. the description clamp.
            function matchIndexWithin(item, element, selector) {
                if (!element) return 0;
                try {
                    // The item itself is not in querySelectorAll; the server ignores the index when the item matches.
                    return Math.max(0, [...item.querySelectorAll(selector)].indexOf(element));
                } catch {
                    return 0;
                }
            }

            const fieldSelector = selectorFor(fieldElement);

            window.parent.postMessage(
                {
                    type: 'scheduled-picker:pick',
                    selector: fieldSelector,
                    matchIndex: matchIndexWithin(listElement, fieldElement, fieldSelector),
                    text: formattedText(fieldElement, 2000),
                    href: link ? link.href : null,
                    linkSelector: link ? selectorFor(link) : null,
                    linkMatchIndex: link ? matchIndexWithin(listElement, link, selectorFor(link)) : 0,
                    matchCount: countFor(fieldElement),
                    listSelector: selectorFor(listElement),
                    listText: formattedText(listElement, 500),
                    listMatchCount: countFor(listElement),
                    listLinkSelector: listLink ? selectorFor(listLink) : null,
                    listLinkMatchIndex: listLink ? matchIndexWithin(listElement, listLink, selectorFor(listLink)) : 0,
                    listHref: listLink ? listLink.href : null,
                },
                '*',
            );
        },
        true,
    );
})();
