(() => {
    const VERSION = '__ONDAY_VERSION__';
    const previous = window.__onday;
    const refs = previous && previous.refs ? previous.refs : new Map();
    const refOf = previous && previous.refOf ? previous.refOf : new WeakMap();
    let nextRef = previous && previous.nextRef ? previous.nextRef() : 1;

    const SKIP_TAGS = new Set(['script', 'style', 'noscript', 'template', 'head', 'meta', 'link', 'title']);

    function normalize(s) {
        return String(s == null ? '' : s).replace(/\s+/g, ' ').trim();
    }

    function childrenFlat(node) {
        const out = [];
        const root = node.shadowRoot;
        if (root) for (const c of root.children) out.push(c);
        const kids = node.children || [];
        for (const c of kids) out.push(c);
        if (node.tagName === 'SLOT' && node.assignedElements) for (const c of node.assignedElements()) out.push(c);
        return out;
    }

    function childNodesFlat(node) {
        const out = [];
        if (node.shadowRoot) for (const c of node.shadowRoot.childNodes) out.push(c);
        for (const c of node.childNodes) out.push(c);
        if (node.tagName === 'SLOT' && node.assignedNodes) for (const c of node.assignedNodes()) out.push(c);
        return out;
    }

    function describe(el) {
        if (!el || el.nodeType !== 1) return String(el);
        let s = '<' + el.tagName.toLowerCase();
        if (el.id) s += ' id="' + el.id + '"';
        for (const attr of ['data-testid', 'name', 'role', 'aria-label', 'type']) {
            const v = el.getAttribute(attr);
            if (v) s += ' ' + attr + '="' + v.slice(0, 40) + '"';
        }
        const cls = typeof el.className === 'string' ? el.className.trim() : '';
        if (cls) s += ' class="' + cls.slice(0, 60) + '"';
        return s + '>';
    }

    // ── visibility ────────────────────────────────────────────────────────
    function isVisible(el) {
        if (!el || !el.isConnected) return false;
        const cs = getComputedStyle(el);
        if (cs.visibility !== 'visible' || cs.display === 'none') return false;
        for (let p = el.parentElement; p; p = p.parentElement) {
            if (getComputedStyle(p).display === 'none') return false;
        }
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0;
    }

    // Set while `hiddenMatch` resolves a selector: what is hidden then matches
    // as if it showed.
    let hiddenCounts = false;

    function isHiddenForAria(el) {
        if (hiddenCounts) return false;
        if (el.hidden || el.getAttribute('aria-hidden') === 'true' || el.inert) return true;
        const cs = getComputedStyle(el);
        return cs.display === 'none' || cs.visibility === 'hidden' || cs.visibility === 'collapse';
    }

    // ── roles and accessible names ────────────────────────────────────────
    const INPUT_ROLES = {
        button: 'button', submit: 'button', reset: 'button', image: 'button', file: 'button', color: 'button',
        checkbox: 'checkbox', radio: 'radio', range: 'slider', number: 'spinbutton', search: 'searchbox',
        email: 'textbox', tel: 'textbox', text: 'textbox', url: 'textbox', password: 'textbox',
        date: 'textbox', 'datetime-local': 'textbox', month: 'textbox', time: 'textbox', week: 'textbox',
    };

    function hasExplicitName(el) {
        return !!(normalize(el.getAttribute('aria-label')) || el.getAttribute('aria-labelledby') || normalize(el.getAttribute('title')));
    }

    function insideSectioning(el) {
        return !!(el.parentElement && el.parentElement.closest('article, aside, main, nav, section'));
    }

    function implicitRole(el) {
        const tag = el.tagName.toLowerCase();
        switch (tag) {
            case 'a': case 'area': return el.hasAttribute('href') ? 'link' : null;
            case 'button': return 'button';
            case 'input': {
                const t = (el.getAttribute('type') || 'text').toLowerCase();
                if (t === 'hidden') return null;
                if (el.hasAttribute('list') && ['text', 'search', 'email', 'tel', 'url'].includes(t)) return 'combobox';
                return INPUT_ROLES[t] || 'textbox';
            }
            case 'textarea': return 'textbox';
            case 'select': return el.multiple || el.size > 1 ? 'listbox' : 'combobox';
            case 'option': return 'option';
            case 'optgroup': case 'fieldset': case 'details': case 'address': return 'group';
            case 'img': return el.getAttribute('alt') === '' ? 'presentation' : 'img';
            case 'h1': case 'h2': case 'h3': case 'h4': case 'h5': case 'h6': return 'heading';
            case 'ul': case 'ol': case 'menu': return 'list';
            case 'li': return 'listitem';
            case 'nav': return 'navigation';
            case 'main': return 'main';
            case 'aside': return 'complementary';
            case 'header': return insideSectioning(el) ? null : 'banner';
            case 'footer': return insideSectioning(el) ? null : 'contentinfo';
            case 'form': return hasExplicitName(el) ? 'form' : null;
            case 'section': return hasExplicitName(el) ? 'region' : null;
            case 'search': return 'search';
            case 'article': return 'article';
            case 'dialog': return 'dialog';
            case 'table': return 'table';
            case 'thead': case 'tbody': case 'tfoot': return 'rowgroup';
            case 'tr': return 'row';
            case 'td': return 'cell';
            case 'th': return el.getAttribute('scope') === 'row' ? 'rowheader' : 'columnheader';
            case 'caption': return 'caption';
            case 'progress': return 'progressbar';
            case 'meter': return 'meter';
            case 'hr': return 'separator';
            case 'p': return 'paragraph';
            case 'blockquote': return 'blockquote';
            case 'figure': return 'figure';
            case 'output': return 'status';
            case 'datalist': return 'listbox';
            case 'iframe': case 'frame': return 'iframe';
            case 'summary': return 'button';
            default: return null;
        }
    }

    function getRole(el) {
        const explicit = (el.getAttribute('role') || '').trim().split(/\s+/)[0];
        if (explicit) return explicit === 'none' ? 'presentation' : explicit;
        return implicitRole(el);
    }

    const NAME_FROM_CONTENT = new Set([
        'button', 'cell', 'checkbox', 'columnheader', 'gridcell', 'heading', 'link', 'menuitem',
        'menuitemcheckbox', 'menuitemradio', 'option', 'radio', 'row', 'rowheader', 'switch', 'tab',
        'tooltip', 'treeitem', 'caption', 'term', 'listitem',
    ]);

    function textFromContent(el, depth, exclude) {
        const out = [];
        for (const child of childNodesFlat(el)) {
            if (child.nodeType === 3) { out.push(child.textContent); continue; }
            if (child.nodeType !== 1 || child === exclude) continue;
            const tag = child.tagName.toLowerCase();
            if (SKIP_TAGS.has(tag) || isHiddenForAria(child)) continue;
            if (tag === 'input' || tag === 'textarea') { out.push(' ' + (child.value || '') + ' '); continue; }
            if (tag === 'select') { out.push(' ' + Array.from(child.selectedOptions).map(o => o.textContent).join(' ') + ' '); continue; }
            const aria = child.getAttribute('aria-label');
            if (aria) { out.push(' ' + aria + ' '); continue; }
            if (tag === 'img') { out.push(' ' + (child.getAttribute('alt') || '') + ' '); continue; }
            const display = getComputedStyle(child).display;
            const inline = display === 'inline' || display === 'contents';
            const inner = depth > 8 ? child.textContent : textFromContent(child, depth + 1, exclude);
            out.push(inline ? inner : ' ' + inner + ' ');
        }
        return out.join('');
    }

    function accName(el) {
        const labelledby = el.getAttribute('aria-labelledby');
        if (labelledby) {
            const text = labelledby.split(/\s+/).map(id => {
                const n = el.ownerDocument.getElementById(id);
                return n ? (n.getAttribute('aria-label') || textFromContent(n, 1)) : '';
            }).join(' ');
            if (normalize(text)) return normalize(text);
        }
        const label = el.getAttribute('aria-label');
        if (label && label.trim()) return normalize(label);
        const tag = el.tagName.toLowerCase();
        if (tag === 'input' || tag === 'textarea' || tag === 'select') {
            const t = (el.getAttribute('type') || '').toLowerCase();
            if (t === 'button' || t === 'submit' || t === 'reset') {
                return normalize(el.value || (t === 'submit' ? 'Submit' : t === 'reset' ? 'Reset' : ''));
            }
            if (t === 'image') return normalize(el.getAttribute('alt') || el.value || 'Submit');
            const labels = el.labels ? Array.from(el.labels) : [];
            if (labels.length) {
                const text = normalize(labels.map(l => textFromContent(l, 1, el)).join(' '));
                if (text) return text;
            }
            const title = el.getAttribute('title');
            if (title) return normalize(title);
            return normalize(el.getAttribute('placeholder'));
        }
        if (tag === 'img' || tag === 'area') {
            const alt = el.getAttribute('alt');
            if (alt) return normalize(alt);
        }
        if (tag === 'fieldset') {
            const legend = el.querySelector(':scope > legend');
            if (legend) return normalize(textFromContent(legend, 1));
        }
        if (tag === 'table') {
            const caption = el.querySelector(':scope > caption');
            if (caption) return normalize(textFromContent(caption, 1));
        }
        if (tag === 'figure') {
            const caption = el.querySelector(':scope > figcaption');
            if (caption) return normalize(textFromContent(caption, 1));
        }
        const role = getRole(el);
        if (NAME_FROM_CONTENT.has(role)) {
            const text = normalize(textFromContent(el, 0));
            if (text) return text;
        }
        const title = el.getAttribute('title');
        if (title) return normalize(title);
        if (tag === 'svg') {
            const t = el.querySelector(':scope > title');
            if (t) return normalize(t.textContent);
        }
        return '';
    }

    const CHECKED_ROLES = ['checkbox', 'menuitemcheckbox', 'option', 'radio', 'switch', 'menuitemradio', 'treeitem'];

    // Playwright's getChecked: a native checkbox or radio reads its own state,
    // anything else aria-checked on a role that can be checked, and every other
    // element is not a checkbox at all.
    function getChecked(el, allowMixed) {
        if (allowMixed && el.tagName === 'INPUT' && el.indeterminate) return 'mixed';
        if (el.tagName === 'INPUT' && ['checkbox', 'radio'].includes(el.type)) return el.checked;
        if (CHECKED_ROLES.includes(getRole(el) || '')) {
            const checked = (el.getAttribute('aria-checked') || '').toLowerCase();
            if (checked === 'true') return true;
            if (allowMixed && checked === 'mixed') return 'mixed';
            return false;
        }
        return 'error';
    }

    function checkedState(el, role) {
        if (!CHECKED_ROLES.includes(role)) return null;
        const checked = getChecked(el, true);
        return checked === 'error' ? false : checked;
    }

    // What a locator's checked queries read: a label stands for its control, a
    // mixed state is unchecked, and null means no checkbox or radio.
    function checkedTarget(el) {
        const target = retarget(el, 'follow-label');
        const checked = target ? getChecked(target, false) : 'error';
        return {
            checked: checked === 'error' ? null : checked,
            radio: !!target && target.tagName === 'INPUT' && target.type === 'radio',
        };
    }

    function isDisabled(el) {
        if (el.getAttribute('aria-disabled') === 'true') return true;
        try { return el.matches(':disabled'); } catch (e) { return false; }
    }

    function states(el, role) {
        const out = [];
        const checked = checkedState(el, role);
        if (checked === true) out.push('checked');
        else if (checked === 'mixed') out.push('checked=mixed');
        if (isDisabled(el)) out.push('disabled');
        const expanded = el.getAttribute('aria-expanded');
        if (expanded === 'true') out.push('expanded');
        else if (expanded === 'false') out.push('expanded=false');
        if (el.getAttribute('aria-selected') === 'true' || (el.tagName === 'OPTION' && el.selected)) out.push('selected');
        const pressed = el.getAttribute('aria-pressed');
        if (pressed === 'true') out.push('pressed');
        else if (pressed === 'mixed') out.push('pressed=mixed');
        if (role === 'heading') {
            const level = el.getAttribute('aria-level') || (/^H([1-6])$/.exec(el.tagName) || [])[1];
            if (level) out.push('level=' + level);
        }
        if (el.required || el.getAttribute('aria-required') === 'true') out.push('required');
        if (el === document.activeElement && el !== document.body) out.push('active');
        return out;
    }

    const VALUE_ROLES = new Set(['textbox', 'searchbox', 'spinbutton', 'combobox', 'slider']);

    function valueOf(el, role) {
        if (!VALUE_ROLES.has(role)) return null;
        if (el.tagName === 'SELECT') return Array.from(el.selectedOptions).map(o => normalize(o.textContent)).join(', ');
        if ('value' in el && typeof el.value === 'string') return el.type === 'password' && el.value ? '••••' : el.value;
        if (el.isContentEditable) return normalize(el.textContent);
        const now = el.getAttribute('aria-valuenow');
        return now == null ? null : now;
    }

    // `prefix` names the frame (`f1`, …; empty for the top document) so a ref routes back to it.
    function refFor(el, prefix) {
        let ref = refOf.get(el);
        if (!ref) {
            ref = (prefix || '') + 'e' + nextRef++;
            refOf.set(el, ref);
        }
        refs.set(ref, new WeakRef(el));
        return ref;
    }

    function byRef(ref) {
        const weak = refs.get(ref);
        const el = weak ? weak.deref() : null;
        return el && el.isConnected ? el : null;
    }

    // ── aria snapshot ─────────────────────────────────────────────────────
    const LEAF_ROLES = new Set(['textbox', 'searchbox', 'spinbutton', 'slider', 'img', 'separator', 'progressbar', 'meter', 'iframe']);

    function buildTree(node, out, budget) {
        for (const child of childNodesFlat(node)) {
            if (budget.left <= 0) return;
            if (child.nodeType === 3) {
                const text = normalize(child.textContent);
                if (text) out.push({ text });
                continue;
            }
            if (child.nodeType !== 1) continue;
            const tag = child.tagName.toLowerCase();
            if (SKIP_TAGS.has(tag) || isHiddenForAria(child)) continue;
            const role = getRole(child);
            if (!role || role === 'presentation' || role === 'generic') {
                buildTree(child, out, budget);
                continue;
            }
            budget.left--;
            const entry = { role, name: accName(child), ref: refFor(child, budget.prefix), states: states(child, role), children: [] };
            if (role === 'iframe' && hasContent(child)) entry.frame = true;
            const value = valueOf(child, role);
            if (value) entry.value = value;
            if (role === 'link' && child.getAttribute('href')) entry.url = child.getAttribute('href');
            if (!LEAF_ROLES.has(role)) buildTree(child, entry.children, budget);
            entry.children = mergeText(entry.children);
            if (entry.children.length === 1 && entry.children[0].text === entry.name) entry.children = [];
            out.push(entry);
        }
    }

    function isFrame(el) {
        return el.tagName === 'IFRAME' || el.tagName === 'FRAME';
    }

    // A frame with a document of its own; the caller reaches it whatever its origin.
    function hasContent(el) {
        return isFrame(el) && !!el.contentWindow;
    }

    function mergeText(items) {
        const out = [];
        for (const item of items) {
            const last = out[out.length - 1];
            if (item.text !== undefined && last && last.text !== undefined) last.text += ' ' + item.text;
            else out.push(item);
        }
        return out;
    }

    // The tree as data; the caller splices in frame contents and renders it.
    function snapshot(root, maxNodes, prefix) {
        const start = root || document.body || document.documentElement;
        const budget = { left: maxNodes, prefix };
        const items = [];
        if (root && root.nodeType === 1 && !SKIP_TAGS.has(root.tagName.toLowerCase())) {
            // Walk a stand-in parent so the root itself is emitted, not just its children.
            buildTree({ childNodes: [root], shadowRoot: null, tagName: 'DIV' }, items, budget);
        } else {
            buildTree(start, items, budget);
        }
        return { items: mergeText(items), truncated: budget.left <= 0 };
    }

    // ── selectors ─────────────────────────────────────────────────────────
    function splitChain(selector) {
        const parts = [];
        let current = '';
        let quote = null;
        let depth = 0;
        for (let i = 0; i < selector.length; i++) {
            const c = selector[i];
            if (quote) {
                current += c;
                if (c === '\\' && i + 1 < selector.length) { current += selector[++i]; continue; }
                if (c === quote) quote = null;
                continue;
            }
            if (c === '"' || c === "'") { quote = c; current += c; continue; }
            if (c === '[' || c === '(') depth++;
            if (c === ']' || c === ')') depth--;
            if (depth === 0 && c === '>' && selector[i + 1] === '>') {
                parts.push(current.trim());
                current = '';
                i++;
                continue;
            }
            current += c;
        }
        if (current.trim()) parts.push(current.trim());
        return parts;
    }

    const ENGINES = new Set(['css', 'text', 'testid', 'role', 'ref', 'nth', 'visible', 'has-text', 'xpath', 'id', 'label', 'placeholder', 'alt', 'title']);

    function parsePart(part) {
        const m = /^([a-z-]+)=([\s\S]*)$/.exec(part);
        if (m && ENGINES.has(m[1])) return { engine: m[1], body: m[2].trim() };
        return { engine: 'css', body: part };
    }

    function unquote(body) {
        const m = /^(["'])([\s\S]*)\1$/.exec(body);
        return m ? m[2].replace(/\\(.)/g, '$1') : body;
    }

    function textMatcher(body) {
        const re = /^\/([\s\S]*)\/([a-z]*)$/.exec(body);
        if (re) {
            const regex = new RegExp(re[1], re[2]);
            return t => regex.test(t);
        }
        const exact = /^(["'])([\s\S]*)\1([is]?)$/.exec(body);
        if (exact) {
            const want = normalize(exact[2].replace(/\\(.)/g, '$1'));
            if (exact[3] === 'i') return t => normalize(t).toLowerCase() === want.toLowerCase();
            return t => normalize(t) === want;
        }
        const needle = normalize(body).toLowerCase();
        return t => normalize(t).toLowerCase().includes(needle);
    }

    // An element's text as written, hidden parts and all, less what never shows.
    function writtenText(el) {
        return childNodesFlat(el).map(child => {
            if (child.nodeType === 3) return child.textContent;
            if (child.nodeType !== 1 || SKIP_TAGS.has(child.tagName.toLowerCase())) return '';
            return writtenText(child);
        }).join('');
    }

    function elementText(el) {
        const tag = el.tagName;
        if (tag === 'INPUT' && ['button', 'submit', 'reset'].includes((el.type || '').toLowerCase())) return el.value;
        if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return '';
        if (hiddenCounts) return writtenText(el);
        return typeof el.innerText === 'string' ? el.innerText : el.textContent;
    }

    function rootElement(root) {
        if (root === document) return document.documentElement;
        return root;
    }

    function deepQuery(root, css) {
        const out = [];
        const visit = (scope) => {
            for (const el of scope.querySelectorAll(css)) out.push(el);
            for (const el of scope.querySelectorAll('*')) if (el.shadowRoot) visit(el.shadowRoot);
        };
        visit(root);
        return out;
    }

    function allElements(root) {
        const out = [];
        const visit = (el) => {
            for (const c of childrenFlat(el)) { out.push(c); visit(c); }
        };
        visit(rootElement(root));
        return out;
    }

    function textEngine(root, body) {
        const matcher = textMatcher(body);
        const plain = /^\/|^["']/.test(body) ? null : normalize(body).toLowerCase();
        const out = [];
        const walk = (el) => {
            const tag = el.tagName.toLowerCase();
            if (SKIP_TAGS.has(tag)) return false;
            // Prune subtrees that cannot contain the text; button-like inputs carry it in `value`.
            if (plain && !el.shadowRoot && tag !== 'input'
                && !(el.textContent || '').toLowerCase().includes(plain)
                && !el.querySelector('input[type=button], input[type=submit], input[type=reset]')) {
                return false;
            }
            let childMatched = false;
            for (const c of childrenFlat(el)) if (walk(c)) childMatched = true;
            if (childMatched) return true;
            const text = elementText(el);
            if (text && matcher(text)) { out.push(el); return true; }
            return false;
        };
        const start = rootElement(root);
        if (start.nodeType === 1) walk(start);
        else for (const c of start.children) walk(c);
        return out;
    }

    function parseRole(body) {
        const m = /^([a-z]+)([\s\S]*)$/i.exec(body);
        if (!m) throw new Error('bad role selector: ' + body);
        const spec = { role: m[1].toLowerCase(), attrs: [] };
        const attrRe = /\[\s*([a-z-]+)\s*(?:=\s*("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|\/(?:[^\/\\]|\\.)*\/[a-z]*|[^\]\s]+)\s*([is])?)?\s*\]/gi;
        let a;
        while ((a = attrRe.exec(m[2]))) spec.attrs.push({ name: a[1].toLowerCase(), value: a[2], flag: a[3] });
        return spec;
    }

    function roleEngine(root, body) {
        const spec = parseRole(body);
        let nameMatch = null;
        let includeHidden = false;
        const stateChecks = [];
        for (const attr of spec.attrs) {
            if (attr.name === 'name') {
                const raw = attr.value || '';
                if (raw.startsWith('/')) nameMatch = textMatcher(raw);
                else {
                    const text = unquote(raw);
                    const exact = attr.flag === 's' || spec.attrs.some(x => x.name === 'exact');
                    nameMatch = exact ? (t => t === normalize(text)) : (t => t.toLowerCase().includes(normalize(text).toLowerCase()));
                }
            } else if (attr.name === 'include-hidden') {
                includeHidden = attr.value === undefined || attr.value === 'true';
            } else if (attr.name !== 'exact') {
                const want = attr.value === undefined ? 'true' : unquote(attr.value);
                stateChecks.push({ name: attr.name, want });
            }
        }
        const hiddenByAncestor = (el) => {
            for (let p = el; p; p = p.parentElement || (p.getRootNode && p.getRootNode().host)) {
                if (p.nodeType === 1 && isHiddenForAria(p)) return true;
            }
            return false;
        };
        return allElements(root).filter(el => {
            if (getRole(el) !== spec.role) return false;
            if (!includeHidden && hiddenByAncestor(el)) return false;
            if (nameMatch && !nameMatch(accName(el))) return false;
            const st = states(el, spec.role);
            const stateValue = (name) => {
                if (st.includes(name)) return 'true';
                const pair = st.find(s => s.startsWith(name + '='));
                return pair ? pair.slice(name.length + 1) : 'false';
            };
            return stateChecks.every(check => stateValue(check.name) === check.want);
        });
    }

    function attrEngine(root, attr, body) {
        const matcher = textMatcher(body);
        return deepQuery(root, '[' + attr + ']').filter(el => matcher(el.getAttribute(attr) || ''));
    }

    function labelEngine(root, body) {
        const matcher = textMatcher(body);
        return allElements(root).filter(el => {
            const tag = el.tagName;
            const control = tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || el.isContentEditable
                || el.hasAttribute('aria-labelledby') || el.hasAttribute('aria-label');
            if (!control || (tag === 'INPUT' && el.type === 'hidden')) return false;
            const name = accName(el);
            return name && matcher(name);
        });
    }

    function queryEngine(engine, body, root, testIdAttr) {
        switch (engine) {
            case 'css': return deepQuery(root, body);
            case 'xpath': {
                const out = [];
                const result = document.evaluate(body, root, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
                for (let i = 0; i < result.snapshotLength; i++) out.push(result.snapshotItem(i));
                return out;
            }
            case 'id': return deepQuery(root, '[id="' + CSS.escape(unquote(body)) + '"]');
            case 'testid': return deepQuery(root, '[' + testIdAttr + '="' + unquote(body).replace(/\\/g, '\\\\').replace(/"/g, '\\"') + '"]');
            case 'text': return textEngine(root, body);
            case 'role': return roleEngine(root, body);
            case 'label': return labelEngine(root, body);
            case 'placeholder': return attrEngine(root, 'placeholder', body);
            case 'alt': return attrEngine(root, 'alt', body);
            case 'title': return attrEngine(root, 'title', body);
            case 'ref': {
                const el = byRef(unquote(body));
                return el && (root === document || rootElement(root).contains(el)) ? [el] : [];
            }
            default: throw new Error('unknown selector engine ' + engine);
        }
    }

    function refOwner(ref) {
        const m = /^(f\d+)e\d+$/.exec(ref);
        return m ? m[1] : '';
    }

    // Resolve in this document. A tagged array tells the caller where to continue:
    // ['elements', ...els], ['enter', rest, ...frames] when the chain steps into
    // frames, or ['frame', prefix, rest] for a ref another frame handed out.
    function resolve(selector, testIdAttr, prefix) {
        const parts = splitChain(selector);
        let current = [document];
        for (let i = 0; i < parts.length; i++) {
            const { engine, body } = parsePart(parts[i]);
            if (engine === 'ref') {
                const owner = refOwner(unquote(body));
                if (owner !== prefix) return ['frame', owner, parts.slice(i).join(' >> ')];
            }
            if (engine === 'nth') {
                const n = parseInt(body, 10);
                const idx = n < 0 ? current.length + n : n;
                current = idx >= 0 && idx < current.length ? [current[idx]] : [];
                continue;
            }
            if (engine === 'visible') {
                if (hiddenCounts) continue;
                const want = body !== 'false';
                current = current.filter(e => isVisible(e) === want);
                continue;
            }
            if (engine === 'has-text') {
                const matcher = textMatcher(body);
                current = current.filter(e => matcher(elementText(e) || ''));
                continue;
            }
            if (current.length && current.every(e => e.nodeType === 1 && hasContent(e))) {
                return ['enter', parts.slice(i).join(' >> '), ...current];
            }
            const seen = new Set();
            const next = [];
            for (const root of current) {
                for (const el of queryEngine(engine, body, root, testIdAttr)) {
                    if (!seen.has(el)) { seen.add(el); next.push(el); }
                }
            }
            current = next;
        }
        return ['elements', ...current.filter(n => n && n.nodeType === 1)];
    }

    // ── settling ──────────────────────────────────────────────────────────
    // What a wait asks of a document: whether it is still changing, and, once it
    // is not, what in it the selector may have meant.

    // A watch nobody has read for this long belongs to a wait that is over.
    const WATCH_IDLE_MS = 5000;
    // How long after a navigation the requests the page made while loading may
    // still be open, where the capture came too late to see them.
    const UNSEEN_REQUESTS_MS = 10000;
    let watch = null;

    function startWatch(now) {
        const started = { changed: now, read: now, roots: new WeakSet(), observer: null };
        started.observer = new MutationObserver(() => {
            started.changed = performance.now();
            if (started.changed - started.read < WATCH_IDLE_MS) return;
            started.observer.disconnect();
            if (watch === started) watch = null;
        });
        return started;
    }

    // Mutations do not cross a shadow boundary, and attaching a root is not one,
    // so each read looks for roots the watch does not cover yet.
    function watchRoot(root, now) {
        if (!watch.roots.has(root)) {
            watch.roots.add(root);
            watch.changed = now;
            watch.observer.observe(root, { childList: true, subtree: true, characterData: true, attributes: true });
        }
        for (const el of root.querySelectorAll('*')) if (el.shadowRoot) watchRoot(el.shadowRoot, now);
    }

    function documentState() {
        const now = performance.now();
        if (!watch) watch = startWatch(now);
        watch.read = now;
        watchRoot(document, now);
        return {
            quietMs: Math.floor(now - watch.changed),
            complete: document.readyState === 'complete',
            origin: location.origin,
            unseenRequests: !window.__ondayCapturedFromStart && now < UNSEEN_REQUESTS_MS,
            openRequests: window.__ondayOpenRequests ? [...window.__ondayOpenRequests.values()] : [],
        };
    }

    // The first match when hidden elements count, described; null without one.
    function hiddenMatch(selector, testIdAttr, prefix) {
        hiddenCounts = true;
        try {
            const [tag, ...found] = resolve(selector, testIdAttr, prefix);
            const match = found.find(item => typeof item !== 'string');
            return tag !== 'frame' && match ? describe(match) : null;
        } finally {
            hiddenCounts = false;
        }
    }

    // The words of a text, a testid or an id, whatever joins them.
    function wordsOf(text) {
        return text.replace(/([a-z])([A-Z])/g, '$1 $2').toLowerCase().split(/[^\p{L}\p{N}]+/u).filter(Boolean);
    }

    function letterPairs(words) {
        const text = words.join(' ');
        const pairs = new Map();
        for (let i = 0; i + 1 < text.length; i++) {
            const pair = text.slice(i, i + 2);
            pairs.set(pair, (pairs.get(pair) || 0) + 1);
        }
        return { pairs, count: Math.max(text.length - 1, 0) };
    }

    // From 0 to 1: how many letter pairs two texts share (Dice's coefficient),
    // or, for a phrase inside a longer text, how many of the wanted words.
    function likeness(wanted, offered) {
        const left = letterPairs(wanted), right = letterPairs(offered);
        if (!left.count || !right.count) return wanted.join(' ') === offered.join(' ') ? 1 : 0;
        let shared = 0;
        for (const [pair, count] of left.pairs) shared += Math.min(count, right.pairs.get(pair) || 0);
        const telling = wanted.filter(word => word.length > 2);
        const found = telling.filter(word => offered.includes(word)).length;
        return Math.max(2 * shared / (left.count + right.count), telling.length ? 0.8 * found / telling.length : 0);
    }

    // The first step of the chain that matches nothing: its engine and its words.
    function sought(selector, testIdAttr, prefix) {
        const parts = splitChain(selector);
        let missing = parts.findIndex((_, i) => {
            const found = resolve(parts.slice(0, i + 1).join(' >> '), testIdAttr, prefix);
            return found[0] === 'elements' && found.length === 1;
        });
        if (missing < 0) missing = parts.length - 1;
        while (missing > 0 && ['nth', 'visible'].includes(parsePart(parts[missing]).engine)) missing--;
        const { engine, body } = parsePart(parts[missing]);
        if (engine === 'role') {
            const spec = parseRole(body);
            const name = spec.attrs.find(attr => attr.name === 'name');
            return { engine, words: wordsOf(name && name.value ? unquote(name.value) : spec.role) };
        }
        if (engine !== 'css') return { engine, words: wordsOf(unquote(body)) };
        const named = [...body.matchAll(/"([^"]*)"|'([^']*)'|[#.]([\w-]+)/g)].map(match => match[1] || match[2] || match[3] || '');
        return { engine, words: wordsOf(named.length ? named.join(' ') : body) };
    }

    const OFFERED_TEXT = 120;
    const LIKE_ENOUGH = 0.35;

    // The selectors an element could be asked for by, each with the text to compare.
    function offers(el, testIdAttr) {
        const out = [];
        const role = getRole(el);
        const name = role && role !== 'presentation' ? accName(el) : '';
        if (name && name.length <= OFFERED_TEXT) out.push(['role=' + role + '[name=' + JSON.stringify(name) + ']', name]);
        if ([...el.childNodes].some(child => child.nodeType === 3 && normalize(child.textContent))) {
            const text = normalize(elementText(el));
            const cut = text.length > OFFERED_TEXT;
            if (text) out.push([cut ? 'text=' + text.slice(0, OFFERED_TEXT).trim() : 'text=' + JSON.stringify(text), text]);
        }
        const testId = el.getAttribute(testIdAttr);
        if (testId) out.push(['testid=' + JSON.stringify(testId), testId]);
        if (el.id) out.push(['#' + CSS.escape(el.id), el.id]);
        return out;
    }

    // Selectors for up to `limit` visible elements closest to the one sought.
    function nearest(selector, testIdAttr, prefix, limit) {
        const { engine, words } = sought(selector, testIdAttr, prefix);
        // Of an element's equally close offers, the kind asked for is the one given.
        const asked = ([offer]) => offer.startsWith(engine + '=') ? 0 : 1;
        const best = new Map();
        for (const el of allElements(document)) {
            if (SKIP_TAGS.has(el.tagName.toLowerCase()) || !isVisible(el)) continue;
            let closest = null;
            for (const [offer, text] of offers(el, testIdAttr).sort((left, right) => asked(left) - asked(right))) {
                const score = likeness(words, wordsOf(text));
                if (score >= LIKE_ENOUGH && (!closest || score > closest.score)) closest = { offer, score };
            }
            if (closest && !best.has(closest.offer)) best.set(closest.offer, closest.score);
        }
        return [...best].sort((left, right) => right[1] - left[1]).slice(0, limit).map(([offer]) => offer);
    }

    // ── actionability ─────────────────────────────────────────────────────
    function probe(el, hoverSel, requireEnabled) {
        if (!el || !el.isConnected) return { ok: false, reason: 'detached from the document' };
        const hover = hoverSel ? !!el.closest(hoverSel) : false;
        const rect = el.getBoundingClientRect();
        if (rect.width === 0 || rect.height === 0) return { ok: false, reason: 'zero size' };
        const cs = getComputedStyle(el);
        if (cs.visibility !== 'visible') return { ok: false, reason: 'hidden (visibility ' + cs.visibility + ')' };
        if (!hover && parseFloat(cs.opacity) < 0.99) return { ok: false, reason: 'transparent (opacity ' + cs.opacity + ')' };
        for (let p = el.parentElement; p && p !== document.body; p = p.parentElement) {
            const pcs = getComputedStyle(p);
            if (pcs.visibility === 'hidden') return { ok: false, reason: 'ancestor hidden: ' + describe(p) };
            const exempt = hoverSel ? p.matches(hoverSel) : false;
            if (!exempt && parseFloat(pcs.opacity) < 0.99) {
                return {
                    ok: false,
                    reason: 'ancestor transparent: ' + describe(p) + ' data-state=' + p.getAttribute('data-state') +
                        ' opacity=' + pcs.opacity + ' animation=' + pcs.animationName + '/' + pcs.animationFillMode +
                        ' running=' + (p.getAnimations ? p.getAnimations().length : -1),
                };
            }
        }
        if (requireEnabled && isDisabled(el)) return { ok: false, reason: 'disabled' };
        return { ok: true, rect: [rect.x, rect.y, rect.width, rect.height] };
    }

    function deepHit(doc, x, y) {
        let hit = doc.elementFromPoint(x, y);
        while (hit && hit.shadowRoot) {
            const inner = hit.shadowRoot.elementFromPoint(x, y);
            if (!inner || inner === hit) break;
            hit = inner;
        }
        return hit;
    }

    function composedContains(ancestor, node) {
        for (let n = node; n; n = n.parentNode || (n.host || null)) {
            if (n === ancestor) return true;
        }
        return false;
    }

    // The part of `rect`, one of `el`'s boxes, a person sees: inside the viewport
    // and inside every box around `el` that clips its overflow, on each axis it
    // clips. An absolutely placed element escapes the boxes below its containing
    // block, and a fixed one every box. `viewport` is the part inside the
    // viewport alone, which tells a target off screen from one a box hides.
    function visiblePart(el, rect) {
        const viewport = {
            left: Math.max(rect.left, 0),
            top: Math.max(rect.top, 0),
            right: Math.min(rect.right, window.innerWidth),
            bottom: Math.min(rect.bottom, window.innerHeight),
        };
        const part = { ...viewport, clippedBy: null };
        let position = getComputedStyle(el).position;
        for (let box = el.parentElement; box && box !== document.body && box !== document.documentElement; box = box.parentElement) {
            if (position === 'fixed') break;
            const style = getComputedStyle(box);
            const escapes = position === 'absolute' && style.position === 'static';
            if (!escapes) {
                const clipsX = style.overflowX !== 'visible', clipsY = style.overflowY !== 'visible';
                if (clipsX || clipsY) {
                    const outer = box.getBoundingClientRect();
                    const left = outer.left + box.clientLeft, top = outer.top + box.clientTop;
                    if (clipsX) {
                        part.left = Math.max(part.left, left);
                        part.right = Math.min(part.right, left + box.clientWidth);
                    }
                    if (clipsY) {
                        part.top = Math.max(part.top, top);
                        part.bottom = Math.min(part.bottom, top + box.clientHeight);
                    }
                    if (!part.clippedBy && (part.right <= part.left || part.bottom <= part.top)) part.clippedBy = box;
                }
                position = style.position === 'static' ? position : style.position;
            }
        }
        return { part, viewport };
    }

    // The element a Classic pointer move at (x, y) is offset from, and the
    // point the move starts at: its in-view centre as WebDriver defines it, the
    // middle of its first client rect cut to the viewport alone. It is the
    // nearest of `el` and its ancestors that shows whole and holds the point,
    // which no driver scrolls before it moves; `el` itself when none does.
    function classicOrigin(el, x, y) {
        let origin = el;
        for (let box = el; box && box !== document.documentElement; box = box.parentElement) {
            const outer = box.getBoundingClientRect();
            const holds = x >= outer.left && x < outer.right && y >= outer.top && y < outer.bottom;
            if (holds && fullyInView(box)) {
                origin = box;
                break;
            }
        }
        const rect = origin.getClientRects()[0] || origin.getBoundingClientRect();
        const left = Math.max(rect.left, 0), right = Math.min(rect.right, window.innerWidth);
        const top = Math.max(rect.top, 0), bottom = Math.min(rect.bottom, window.innerHeight);
        return [origin, Math.floor((left + right) / 2), Math.floor((top + bottom) / 2)];
    }

    // Why nothing of an element shows, from `visiblePart`'s answer for its box.
    function hiddenReason(seen) {
        if (seen.viewport.right <= seen.viewport.left || seen.viewport.bottom <= seen.viewport.top) {
            return { reason: 'outside the viewport', outside: true };
        }
        return { reason: 'hidden by ' + describe(seen.part.clippedBy || document.documentElement) + ', which clips it', outside: false };
    }

    // The middle of the part of the element a person sees, and whether a pointer
    // there hits it.
    function hitPoint(el) {
        if (!el || !el.isConnected) return { ok: false, reason: 'detached from the document', x: 0, y: 0, outside: false };
        const r = el.getBoundingClientRect();
        const seen = visiblePart(el, r);
        const { left, top, right, bottom } = seen.part;
        if (right <= left || bottom <= top) {
            const hidden = hiddenReason(seen);
            return { ok: false, reason: hidden.reason, x: Math.round(r.left), y: Math.round(r.top), outside: hidden.outside };
        }
        const x = Math.floor((left + right) / 2), y = Math.floor((top + bottom) / 2);
        const hit = deepHit(document, x, y);
        if (!hit) return { ok: false, reason: 'nothing at (' + x + ', ' + y + ')', x, y, outside: false };
        // As Playwright's hit-target check: only the target or something inside it
        // counts. An ancestor answering means the point is not on the target, as when
        // the target's own scroll box clips it and the page behind takes the point.
        if (composedContains(el, hit)) return { ok: true, reason: '', x, y, outside: false };
        if (hit.tagName === 'LABEL' && hit.control === el) return { ok: true, reason: '', x, y, outside: false };
        return { ok: false, reason: describe(hit) + ' intercepts pointer events at (' + x + ', ' + y + ')', x, y, outside: false };
    }

    // Where the frame's content box starts in this document's viewport. Measured from
    // the parent side so it holds for cross-origin frames too.
    function frameOffset(frame) {
        const r = frame.getBoundingClientRect();
        const cs = getComputedStyle(frame);
        return [r.left + frame.clientLeft + parseFloat(cs.paddingLeft), r.top + frame.clientTop + parseFloat(cs.paddingTop)];
    }

    // Carry a point in the frame's viewport into this one, checking the frame receives it.
    function frameHit(frame, x, y) {
        const [dx, dy] = frameOffset(frame);
        const px = Math.floor(x + dx), py = Math.floor(y + dy);
        if (px < 0 || py < 0 || px >= window.innerWidth || py >= window.innerHeight) {
            return { ok: false, reason: describe(frame) + ' is outside the viewport', x: px, y: py, outside: true };
        }
        const hit = deepHit(document, px, py);
        if (hit !== frame) {
            return { ok: false, reason: (hit ? describe(hit) : 'nothing') + ' intercepts pointer events over ' + describe(frame) + ' at (' + px + ', ' + py + ')', x: px, y: py, outside: false };
        }
        return { ok: true, reason: '', x: px, y: py, outside: false };
    }

    // Whether `overflow` keeps a person from scrolling a box on that axis.
    function locksScroll(overflow) {
        return overflow === 'hidden' || overflow === 'clip';
    }

    // Every offset a person could not change around `el`: on each axis, every
    // box that clips without scrolling, and the page itself when its overflow is
    // locked, as an open modal locks it. The walk climbs through each
    // same-origin frame, since a browser carries a frame's scroll out into the
    // page around it.
    function lockedOffsets(el) {
        const held = [];
        for (let node = el; node; ) {
            const doc = node.ownerDocument;
            const view = doc.defaultView;
            if (!view) break;
            const root = doc.documentElement;
            const rootStyle = view.getComputedStyle(root);
            const bodyStyle = doc.body ? view.getComputedStyle(doc.body) : rootStyle;
            // The body's overflow is the page's when the root leaves its own visible.
            const propagates = rootStyle.overflowX === 'visible' && rootStyle.overflowY === 'visible';
            const pageStyle = propagates ? bodyStyle : rootStyle;
            const pageX = locksScroll(pageStyle.overflowX), pageY = locksScroll(pageStyle.overflowY);
            if (pageX || pageY) held.push({ view, x: pageX, y: pageY, left: view.scrollX, top: view.scrollY });
            for (let box = node.parentElement; box && box !== root; box = box.parentElement) {
                if (propagates && box === doc.body) break;
                const style = view.getComputedStyle(box);
                const x = locksScroll(style.overflowX), y = locksScroll(style.overflowY);
                if (x || y) held.push({ box, x, y, left: box.scrollLeft, top: box.scrollTop });
            }
            // A page across an origin boundary is guarded by its own pass. WebKit
            // logs reading `frameElement` there as the page's error, so the
            // parent's origin is checked first where the browser lists it.
            const ancestors = view.location.ancestorOrigins;
            if (ancestors && ancestors.length && ancestors[0] !== view.location.origin) break;
            node = view.frameElement;
        }
        return held;
    }

    // Run `scroll`, then put back every offset `lockedOffsets` holds. A scroll
    // such a box would need leaves the target out of reach, and the checks that
    // follow report it rather than act on a screen no person sees.
    function scrollAsAPerson(el, scroll) {
        const held = lockedOffsets(el);
        try {
            scroll();
        } finally {
            for (const lock of held) {
                if (lock.view) {
                    lock.view.scrollTo(lock.x ? lock.left : lock.view.scrollX, lock.y ? lock.top : lock.view.scrollY);
                    continue;
                }
                if (lock.x) lock.box.scrollLeft = lock.left;
                if (lock.y) lock.box.scrollTop = lock.top;
            }
        }
    }

    // Scroll this document until a point in the frame's viewport is on screen, then
    // report where it landed.
    function revealFrame(frame, x, y) {
        scrollAsAPerson(frame, () => {
            frame.scrollIntoView({ block: 'nearest', inline: 'nearest', behavior: 'instant' });
            const [dx, dy] = frameOffset(frame);
            const px = x + dx, py = y + dy;
            if (py < 0 || py >= window.innerHeight) window.scrollBy(0, py - window.innerHeight / 2);
            if (px < 0 || px >= window.innerWidth) window.scrollBy(px - window.innerWidth / 2, 0);
        });
        return frameHit(frame, x, y);
    }

    // Whether all of `el` shows: inside the viewport and inside every ancestor
    // that clips what overflows it.
    function fullyInView(el) {
        const rect = el.getBoundingClientRect();
        const holds = (box) =>
            rect.top >= box.top && rect.bottom <= box.bottom &&
            rect.left >= box.left && rect.right <= box.right;
        if (!holds({ top: 0, left: 0, bottom: window.innerHeight, right: window.innerWidth })) {
            return false;
        }
        for (let box = el.parentElement; box; box = box.parentElement) {
            const style = getComputedStyle(box);
            const clips = `${style.overflowX} ${style.overflowY}`;
            if (/auto|scroll|hidden|clip/.test(clips) && !holds(box.getBoundingClientRect())) {
                return false;
            }
        }
        return true;
    }

    // Scroll `el` into view only when it is out of it, centred, as Playwright
    // does through Chromium's `DOM.scrollIntoViewIfNeeded`. Firefox has no
    // native call, so the same check runs here: a scroll the target did not
    // need can close the menu it sits in.
    function scrollIntoViewIfNeeded(el) {
        scrollAsAPerson(el, () => {
            if (typeof el.scrollIntoViewIfNeeded === 'function') {
                el.scrollIntoViewIfNeeded(true);
                return;
            }
            if (fullyInView(el)) return;
            el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
        });
    }

    // Scroll every box a person could scroll so `el` sits at `block` (start,
    // center or end), or with `null` only as far as it is out of view.
    function scrollAligned(el, block) {
        if (block === null) {
            scrollIntoViewIfNeeded(el);
            return;
        }
        scrollAsAPerson(el, () => el.scrollIntoView({ block, inline: block, behavior: 'instant' }));
    }

    // ── pointer actions, as Playwright's ──────────────────────────────────
    // Ports of Playwright's injected script for its pointer actions:
    // `retarget`, `checkElementStates`, `_clickablePoint`, `expectHitTarget`
    // and `setupHitTargetInterceptor`.

    function parentElementOrShadowHost(element) {
        if (element.parentElement) return element.parentElement;
        if (!element.parentNode) return undefined;
        if (element.parentNode.nodeType === 11 && element.parentNode.host) return element.parentNode.host;
        return undefined;
    }

    function enclosingShadowRootOrDocument(element) {
        let node = element;
        while (node.parentNode) node = node.parentNode;
        if (node.nodeType === 11 || node.nodeType === 9) return node;
        return undefined;
    }

    function retarget(node, behavior) {
        let element = node.nodeType === 1 ? node : node.parentElement;
        if (!element) return null;
        if (behavior === 'none') return element;
        if (!element.matches('input, textarea, select') && !element.isContentEditable) {
            if (behavior === 'button-link') element = element.closest('button, [role=button], a, [role=link]') || element;
            else element = element.closest('button, [role=button], [role=checkbox], [role=radio]') || element;
        }
        if (behavior === 'follow-label') {
            if (!element.matches('a, input, textarea, button, select, [role=link], [role=button], [role=checkbox], [role=radio]') && !element.isContentEditable) {
                const enclosingLabel = element.closest('label');
                if (enclosingLabel && enclosingLabel.control) element = enclosingLabel.control;
            }
        }
        return element;
    }

    function isVisibleTextNode(node) {
        const range = node.ownerDocument.createRange();
        range.selectNode(node);
        const rect = range.getBoundingClientRect();
        return rect.width > 0 && rect.height > 0;
    }

    function isStyleVisibilityVisible(element, style) {
        if (typeof element.checkVisibility === 'function' && !element.checkVisibility()) return false;
        return style.visibility === 'visible';
    }

    function isElementVisible(element) {
        const style = getComputedStyle(element);
        if (style.display === 'contents') {
            for (let child = element.firstChild; child; child = child.nextSibling) {
                if (child.nodeType === 1 && isElementVisible(child)) return true;
                if (child.nodeType === 3 && isVisibleTextNode(child)) return true;
            }
            return false;
        }
        if (!isStyleVisibilityVisible(element, style)) return false;
        const rect = element.getBoundingClientRect();
        return rect.width > 0 && rect.height > 0;
    }

    const ARIA_DISABLED_ROLES = new Set(['application', 'button', 'composite', 'gridcell', 'group', 'input', 'link', 'menuitem', 'scrollbar', 'separator', 'tab', 'checkbox', 'columnheader', 'combobox', 'grid', 'listbox', 'menu', 'menubar', 'menuitemcheckbox', 'menuitemradio', 'option', 'radio', 'radiogroup', 'row', 'rowheader', 'searchbox', 'select', 'slider', 'spinbutton', 'switch', 'tablist', 'textbox', 'toolbar', 'tree', 'treegrid', 'treeitem']);

    function isNativelyDisabled(element) {
        const tag = element.tagName;
        if (!['BUTTON', 'INPUT', 'SELECT', 'TEXTAREA', 'OPTION', 'OPTGROUP'].includes(tag)) return false;
        if (element.hasAttribute('disabled')) return true;
        if (tag === 'OPTION' && element.closest('OPTGROUP[DISABLED]')) return true;
        const fieldSet = element.closest('FIELDSET[DISABLED]');
        if (!fieldSet) return false;
        const legend = fieldSet.querySelector(':scope > LEGEND');
        return !legend || !legend.contains(element);
    }

    function hasAriaDisabledInChain(element) {
        const attribute = (element.getAttribute('aria-disabled') || '').toLowerCase();
        if (attribute === 'true') return true;
        if (attribute === 'false') return false;
        const parent = parentElementOrShadowHost(element);
        return parent ? hasAriaDisabledInChain(parent) : false;
    }

    function isAriaDisabled(element) {
        if (isNativelyDisabled(element)) return true;
        return ARIA_DISABLED_ROLES.has(getRole(element) || '') && hasAriaDisabledInChain(element);
    }

    function topmostModalDialog(document) {
        let dialogs;
        try { dialogs = document.querySelectorAll('dialog:modal'); } catch (error) { return undefined; }
        if (!dialogs.length) return undefined;
        const dialog = dialogs[dialogs.length - 1];
        const ancestors = new Set();
        for (let element = parentElementOrShadowHost(dialog); element; element = parentElementOrShadowHost(element)) ancestors.add(element);
        return { dialog, ancestors };
    }

    function isElementInert(element) {
        if (element.hasAttribute('inert')) return true;
        const modal = topmostModalDialog(element.ownerDocument);
        if (modal && element === modal.dialog) return false;
        const parent = parentElementOrShadowHost(element);
        if (parent) return isElementInert(parent);
        return element.isConnected && !!modal;
    }

    const FRAME_MS = 16;

    // The next animation frame. A hidden document, as in a minimized window,
    // renders no frames, so there a frame's worth of time stands in for one.
    function nextFrame() {
        return new Promise((resolve) => {
            const hidden = () => {
                if (document.visibilityState === 'hidden') setTimeout(done, FRAME_MS);
            };
            const done = () => {
                document.removeEventListener('visibilitychange', hidden);
                resolve();
            };
            if (document.visibilityState === 'hidden') return void setTimeout(done, FRAME_MS);
            document.addEventListener('visibilitychange', hidden);
            requestAnimationFrame(done);
        });
    }

    // As `checkElementStates`: stable first, over animation frames, then the rest.
    async function elementIsStable(node) {
        let lastRect;
        for (;;) {
            await nextFrame();
            const element = retarget(node, 'no-follow-label');
            if (!element || !element.isConnected) return 'notconnected';
            const box = element.getBoundingClientRect();
            const rect = [box.top, box.left, box.width, box.height];
            if (lastRect) return rect.every((value, index) => value === lastRect[index]);
            lastRect = rect;
        }
    }

    async function pointerStates(node, requireEnabled) {
        const stable = await elementIsStable(node);
        if (stable === 'notconnected') return 'notconnected';
        if (!stable) return 'stable';
        const visible = retarget(node, 'none');
        if (!visible || !visible.isConnected) return 'notconnected';
        if (!isElementVisible(visible)) return 'visible';
        if (requireEnabled) {
            const element = retarget(node, 'follow-label');
            if (!element || !element.isConnected) return 'notconnected';
            if (isAriaDisabled(element)) return 'enabled';
            if (isElementInert(element)) return 'non-inert';
        }
        return 'ok';
    }

    // As `_clickablePoint` over BiDi: the middle of the first client rect that
    // keeps an area once clipped to what a person sees, the viewport and every
    // box that clips it, as `visiblePart` measures.
    function clickablePoint(el) {
        if (!el || !el.isConnected) return { ok: false, reason: 'detached from the document', x: 0, y: 0, outside: false };
        const rects = [...el.getClientRects()];
        if (!rects.length) return { ok: false, reason: 'not visible', x: 0, y: 0, outside: false };
        for (const rect of rects) {
            const { left, top, right, bottom } = visiblePart(el, rect).part;
            if (right > left && bottom > top && (right - left) * (bottom - top) > 0.99) {
                return { ok: true, reason: '', x: Math.round((left + right) / 2), y: Math.round((top + bottom) / 2), outside: false };
            }
        }
        const hidden = hiddenReason(visiblePart(el, rects[0]));
        return { ok: false, reason: hidden.reason, x: Math.round(rects[0].left), y: Math.round(rects[0].top), outside: hidden.outside };
    }

    function expectHitTarget(hitPoint, targetElement) {
        const roots = [];
        let parentElement = targetElement;
        while (parentElement) {
            const root = enclosingShadowRootOrDocument(parentElement);
            if (!root) break;
            roots.push(root);
            if (root.nodeType === 9) break;
            parentElement = root.host;
        }
        let hitElement;
        for (let index = roots.length - 1; index >= 0; index--) {
            const root = roots[index];
            const elements = root.elementsFromPoint(hitPoint.x, hitPoint.y);
            const singleElement = root.elementFromPoint(hitPoint.x, hitPoint.y);
            if (singleElement && elements[0] && parentElementOrShadowHost(singleElement) === elements[0]) {
                if (getComputedStyle(singleElement).display === 'contents') elements.unshift(singleElement);
            }
            if (elements[0] && elements[1] === singleElement && roots.slice(index).some((candidate) => candidate.host === elements[0])) elements.shift();
            const innerElement = elements[0];
            if (!innerElement) break;
            hitElement = innerElement;
            if (index && innerElement !== roots[index - 1].host) break;
        }
        const hitParents = [];
        while (hitElement && hitElement !== targetElement) {
            hitParents.push(hitElement);
            hitElement = hitElement.assignedSlot || parentElementOrShadowHost(hitElement);
        }
        if (hitElement === targetElement) return 'done';
        let description = describe(hitParents[0] || document.documentElement);
        for (let element = targetElement; element; element = parentElementOrShadowHost(element)) {
            const index = hitParents.indexOf(element);
            if (index !== -1) {
                if (index > 1) description += ' from ' + describe(hitParents[index - 1]) + ' subtree';
                break;
            }
        }
        return description + ' intercepts pointer events';
    }

    // As `setupHitTargetInterceptor`: the hit at the aimed point checked first,
    // then the action's first trusted event checked at its own point, and the
    // gesture blocked when it lands off the target. A drop is checked only at
    // the point: the dragged element often stays under the cursor.
    const GUARDED = {
        hover: new Set(['mousemove']),
        tap: new Set(['pointerdown', 'pointerup', 'touchstart', 'touchend', 'touchcancel']),
        mouse: new Set(['mousedown', 'mouseup', 'pointerdown', 'pointerup', 'click', 'auxclick', 'dblclick', 'contextmenu']),
    };

    // onday's own allowance, for typing only: a click on the label bound to a
    // field is a click on the field. Playwright has no clicking action for typing.
    function hitsField(point, element, followLabel) {
        const result = expectHitTarget(point, element);
        if (result === 'done' || !followLabel) return result;
        const hit = deepHit(document, point.x, point.y);
        const label = hit && hit.closest ? hit.closest('label') : null;
        return label && label.control === element ? 'done' : result;
    }

    function guardHits(node, kind, x, y, followLabel) {
        const element = retarget(node, 'button-link');
        if (!element || !element.isConnected) return 'detached from the document';
        const preliminary = hitsField({ x, y }, element, followLabel);
        if (preliminary !== 'done') return preliminary;
        window.__ondayHitGuard = null;
        if (kind === 'drag') return 'done';
        if (!window.__ondayHitGuardInstalled) {
            const forward = (event) => { if (window.__ondayHitGuard) window.__ondayHitGuard.listener(event); };
            for (const type of new Set([...GUARDED.hover, ...GUARDED.tap, ...GUARDED.mouse])) {
                window.addEventListener(type, forward, { capture: true, passive: false });
            }
            window.__ondayHitGuardInstalled = true;
        }
        const events = GUARDED[kind];
        const guard = { result: undefined, listener: null };
        guard.listener = (event) => {
            if (!events.has(event.type) || !event.isTrusted) return;
            // A touch event holds its point in `touches`, which a lifted finger leaves empty.
            const point = event.touches ? event.touches[0] : event;
            if (guard.result === undefined && point) guard.result = hitsField({ x: point.clientX, y: point.clientY }, element, followLabel);
            if (guard.result !== undefined && guard.result !== 'done') {
                event.preventDefault();
                event.stopPropagation();
                event.stopImmediatePropagation();
            }
        };
        window.__ondayHitGuard = guard;
        return 'done';
    }

    // What the guard found, and the guard lifted. No event at all counts as a
    // hit, as in Playwright: a disabled control or an overlaying frame fires none.
    function endHitGuard() {
        const guard = window.__ondayHitGuard;
        window.__ondayHitGuard = null;
        return guard && guard.result !== undefined ? guard.result : 'done';
    }

    // ── drag and drop ─────────────────────────────────────────────────────
    // Only Chromium's BiDi carries an HTML5 drag from WebDriver input to its drop,
    // and no driver carries one across frames; elsewhere these fire the drag
    // events in the pages instead, with the data copied between frames.
    function dragSource(el) {
        return el.closest('[draggable="true"]');
    }

    // A native drag counts only once it is delivered. The trusted drop counts as
    // well as the dragend: a page that re-renders its source on drop detaches it,
    // and a detached source's dragend never reaches the window. Where the driver
    // cannot carry the drag (`carried` false), the browser's dragstart is
    // cancelled before the page sees it: Firefox starts one and ends it at once,
    // with no drop.
    function watchDrag(carried) {
        unwatchDrag();
        const state = { started: false, ended: false, seen: null, cancel: null };
        state.seen = (event) => {
            if (!event.isTrusted) return;
            if (event.type === 'dragstart') state.started = true;
            else state.ended = true;
        };
        for (const type of ['dragstart', 'drop', 'dragend']) window.addEventListener(type, state.seen, { capture: true });
        if (!carried) {
            state.cancel = (event) => {
                if (!event.isTrusted) return;
                event.preventDefault();
                event.stopImmediatePropagation();
            };
            window.addEventListener('dragstart', state.cancel, { capture: true });
        }
        window.__ondayNativeDrag = state;
    }

    function unwatchDrag() {
        const previous = window.__ondayNativeDrag;
        if (!previous) return;
        for (const type of ['dragstart', 'drop', 'dragend']) window.removeEventListener(type, previous.seen, { capture: true });
        if (previous.cancel) window.removeEventListener('dragstart', previous.cancel, { capture: true });
        window.__ondayNativeDrag = null;
    }

    // Whether a trusted drag started, and whether it ended within `waitMs`.
    function nativeDrag(waitMs) {
        return new Promise((resolve) => {
            const started = Date.now();
            const check = () => {
                const state = window.__ondayNativeDrag || { started: false, ended: false };
                if (state.ended || Date.now() - started >= waitMs) resolve({ started: state.started, ended: state.ended });
                else setTimeout(check, 25);
            };
            check();
        });
    }

    function dragInit(dataTransfer, x, y, cancelable) {
        return { bubbles: true, cancelable, composed: true, clientX: x, clientY: y, dataTransfer };
    }

    function startDrag(el, x, y) {
        const source = dragSource(el);
        const dataTransfer = new DataTransfer();
        if (!source.dispatchEvent(new DragEvent('dragstart', dragInit(dataTransfer, x, y, true)))) {
            return { started: false, items: [], effectAllowed: 'none' };
        }
        source.dispatchEvent(new DragEvent('drag', dragInit(dataTransfer, x, y, true)));
        window.__ondayDrag = { source, dataTransfer };
        const items = Array.from(dataTransfer.types).map(type => [type, dataTransfer.getData(type)]);
        return { started: true, items, effectAllowed: dataTransfer.effectAllowed };
    }

    // The drop effect, or 'none' with the element under the point that refused it.
    function dropAt(el, x, y, items, effectAllowed) {
        const target = deepHit(document, x, y) || el;
        const dataTransfer = new DataTransfer();
        for (const [type, value] of items) dataTransfer.setData(type, value);
        dataTransfer.effectAllowed = effectAllowed;
        target.dispatchEvent(new DragEvent('dragenter', dragInit(dataTransfer, x, y, true)));
        if (target.dispatchEvent(new DragEvent('dragover', dragInit(dataTransfer, x, y, true)))) {
            target.dispatchEvent(new DragEvent('dragleave', dragInit(dataTransfer, x, y, false)));
            return { effect: 'none', refusedBy: describe(target) };
        }
        target.dispatchEvent(new DragEvent('drop', dragInit(dataTransfer, x, y, true)));
        return { effect: dataTransfer.dropEffect === 'none' ? 'move' : dataTransfer.dropEffect, refusedBy: null };
    }

    function endDrag(x, y, dropEffect) {
        const drag = window.__ondayDrag;
        if (!drag) throw new Error('no drag in progress in this document');
        delete window.__ondayDrag;
        drag.dataTransfer.dropEffect = dropEffect;
        drag.source.dispatchEvent(new DragEvent('dragend', dragInit(drag.dataTransfer, x, y, false)));
    }

    // ── form helpers ──────────────────────────────────────────────────────
    function clearForTyping(el) {
        el.focus();
        const tag = el.tagName;
        if (tag === 'INPUT' || tag === 'TEXTAREA') {
            const proto = tag === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
            const setter = Object.getOwnPropertyDescriptor(proto, 'value').set;
            setter.call(el, '');
            el.dispatchEvent(new Event('input', { bubbles: true }));
            return 'input';
        }
        if (el.isContentEditable) {
            const range = document.createRange();
            range.selectNodeContents(el);
            const sel = window.getSelection();
            sel.removeAllRanges();
            sel.addRange(range);
            return 'editable';
        }
        return 'other';
    }

    // Inputs whose UI does not accept typed characters take their value directly.
    const DIRECT_TYPES = new Set(['date', 'time', 'datetime-local', 'month', 'week', 'color', 'range']);

    // Inputs that take no typed text: their own pickers and segment order, or no text value at all.
    const NON_TEXT_TYPES = new Set([...DIRECT_TYPES, 'file', 'checkbox', 'radio', 'button', 'submit', 'reset', 'image', 'hidden']);

    // What typing into `el` would edit, its current text, and whether it holds focus.
    function typingState(el) {
        const tag = el.tagName;
        const type = tag === 'INPUT' ? (el.type || 'text').toLowerCase() : null;
        let kind = 'other';
        let text = '';
        if (tag === 'INPUT') {
            kind = NON_TEXT_TYPES.has(type) ? 'native' : 'input';
            text = el.value;
        } else if (tag === 'TEXTAREA') {
            kind = 'textarea';
            text = el.value;
        } else if (el.isContentEditable) {
            kind = 'editable';
            // An emptied editable keeps a placeholder <br>, which reads as one newline.
            text = el.innerText.replace(/\n$/, '');
        }
        // What is on top where a click aims.
        const aim = hitPoint(el);
        const onTop = deepHit(document, aim.x, aim.y);
        return {
            kind,
            type,
            text,
            focused: document.activeElement === el,
            onTop: describe(onTop),
            active: describe(document.activeElement),
        };
    }

    // The typing state once the page has had a frame to answer a click: a field
    // that hands focus on from its own focus handler does so in a task of its own.
    // A frame and then a timer, which runs after any zero timer the click's
    // focus handlers queued: a focus move in either comes before the read.
    async function settledTypingState(el) {
        await nextFrame();
        await new Promise((resolve) => setTimeout(resolve, 0));
        return typingState(el);
    }

    function fillDirect(el, value) {
        if (el.tagName !== 'INPUT' || !DIRECT_TYPES.has((el.type || '').toLowerCase())) return false;
        el.focus();
        const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
        setter.call(el, value);
        if (value && el.value !== value) throw new Error('malformed value ' + JSON.stringify(value) + ' for ' + describe(el));
        el.dispatchEvent(new Event('input', { bubbles: true }));
        el.dispatchEvent(new Event('change', { bubbles: true }));
        return true;
    }

    function selectOptions(el, values) {
        if (el.tagName !== 'SELECT') throw new Error('not a <select>: ' + describe(el));
        const chosen = [];
        for (const option of el.options) {
            const hit = values.some(v => option.value === v || normalize(option.label) === v || normalize(option.textContent) === v);
            if (hit && (el.multiple || chosen.length === 0)) {
                option.selected = true;
                chosen.push(option.value);
            } else {
                option.selected = false;
            }
        }
        if (values.length && !chosen.length) throw new Error('no option of ' + describe(el) + ' matches ' + JSON.stringify(values));
        el.dispatchEvent(new Event('input', { bubbles: true }));
        el.dispatchEvent(new Event('change', { bubbles: true }));
        return chosen;
    }

    function info(el) {
        const r = el.getBoundingClientRect();
        return {
            tag: el.tagName.toLowerCase(),
            text: normalize(elementText(el) || ''),
            value: 'value' in el && typeof el.value === 'string' ? el.value : null,
            checked: checkedTarget(el).checked,
            radio: checkedTarget(el).radio,
            visible: isVisible(el),
            enabled: !isDisabled(el),
            editable: !isDisabled(el) && !el.readOnly && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.isContentEditable),
            rect: [r.x, r.y, r.width, r.height],
            description: describe(el),
        };
    }

    // ── in-page capture, for drivers that send no live console or network events ─
    // `console` is false where the driver sends console events but no network ones.
    function installCapture({ console: withConsole }) {
        if (window.__ondayCapture) return false;
        window.__ondayCapture = true;
        window.__ondayCapturedFromStart = document.readyState === 'loading' && document.scripts.length === 0;
        const restore = (key) => {
            try {
                const parsed = JSON.parse(sessionStorage.getItem(key) || '[]');
                return Array.isArray(parsed) ? parsed : [];
            } catch (e) { return []; }
        };
        const CAP = 1000;
        const buffers = { console: restore('__ondayConsole'), network: restore('__ondayNetwork') };
        const record = (kind, entry) => {
            const buffer = buffers[kind];
            buffer.push(entry);
            if (buffer.length > CAP) buffer.splice(0, buffer.length - CAP);
            try { sessionStorage.setItem(kind === 'console' ? '__ondayConsole' : '__ondayNetwork', JSON.stringify(buffer)); } catch (e) { /* quota or privacy mode */ }
        };
        window.__ondayBuffers = buffers;
        // A leaving document fails its requests between `beforeunload` and
        // `pagehide`, in WebKit with the message any failure gets. Marked only at
        // `pagehide`, so a navigation the page cancels marks nothing.
        let leavingSince = null;
        window.addEventListener('beforeunload', () => { leavingSince = Date.now(); }, true);
        window.addEventListener('pagehide', () => {
            if (leavingSince === null) return;
            for (const entry of buffers.console) if (entry.time >= leavingSince) entry.leaving = true;
            for (const entry of buffers.network) {
                if (entry.error !== null && entry.time + entry.durationMs >= leavingSince) entry.leaving = true;
            }
            window.__ondayPersist();
        }, true);
        window.__ondayPersist = () => {
            try {
                sessionStorage.setItem('__ondayConsole', JSON.stringify(buffers.console));
                sessionStorage.setItem('__ondayNetwork', JSON.stringify(buffers.network));
            } catch (e) { /* quota or privacy mode */ }
        };
        // By a key of their own, as two requests can share a URL.
        const inFlight = new Map();
        window.__ondayOpenRequests = inFlight;
        const fmt = (a) => {
            if (a === null || a === undefined) return String(a);
            if (typeof a === 'object') { try { return JSON.stringify(a); } catch (e) { return String(a); } }
            return String(a);
        };
        if (withConsole) {
            for (const level of ['log', 'info', 'warn', 'error', 'debug']) {
                const original = console[level];
                console[level] = function (...args) {
                    record('console', { level: level === 'log' ? 'info' : level, text: args.map(fmt).join(' '), time: Date.now() });
                    return original.apply(console, args);
                };
            }
            window.addEventListener('error', (e) => record('console', { level: 'error', text: 'Uncaught ' + e.message + ' at ' + e.filename + ':' + e.lineno, time: Date.now(), uncaught: true }));
            window.addEventListener('unhandledrejection', (e) => record('console', { level: 'error', text: 'Unhandled rejection: ' + fmt(e.reason), time: Date.now(), uncaught: true }));
        }
        const originalFetch = window.fetch;
        window.fetch = function (input, init) {
            const method = ((init && init.method) || (typeof input === 'object' && input.method) || 'GET').toUpperCase();
            const url = typeof input === 'string' ? input : (input && input.url) || String(input);
            const started = Date.now();
            const key = {};
            inFlight.set(key, url);
            return originalFetch.apply(window, arguments).then((res) => {
                inFlight.delete(key);
                const headers = [...res.headers].map(([name, value]) => ({ name, value }));
                record('network', { method, url: res.url || url, status: res.status, error: null, initiator: 'fetch', durationMs: Date.now() - started, time: started, headers });
                return res;
            }, (err) => {
                inFlight.delete(key);
                record('network', { method, url, status: null, error: String(err), initiator: 'fetch', durationMs: Date.now() - started, time: started });
                throw err;
            });
        };
        const open = XMLHttpRequest.prototype.open;
        const send = XMLHttpRequest.prototype.send;
        XMLHttpRequest.prototype.open = function (method, url) {
            this.__onday = { method: String(method).toUpperCase(), url: String(url) };
            return open.apply(this, arguments);
        };
        XMLHttpRequest.prototype.send = function () {
            const meta = this.__onday;
            if (meta) {
                const started = Date.now();
                const key = {};
                inFlight.set(key, meta.url);
                this.addEventListener('loadend', () => inFlight.delete(key), { once: true });
                this.addEventListener('loadend', () => record('network', {
                    initiator: 'xmlhttprequest',
                    method: meta.method, url: this.responseURL || meta.url, status: this.status || null,
                    error: this.status ? null : 'request failed', durationMs: Date.now() - started, time: started,
                    headers: this.getAllResponseHeaders().split('\r\n').flatMap((line) => {
                        const colon = line.indexOf(':');
                        return colon > 0 ? [{ name: line.slice(0, colon).trim(), value: line.slice(colon + 1).trim() }] : [];
                    }),
                }));
            }
            return send.apply(this, arguments);
        };
        return true;
    }

    function drainCapture() {
        const buffers = window.__ondayBuffers;
        if (!buffers) return { console: [], network: [] };
        const out = { console: buffers.console.splice(0), network: buffers.network.splice(0) };
        window.__ondayPersist();
        return out;
    }

    window.__onday = {
        version: VERSION,
        refs,
        refOf,
        nextRef: () => nextRef,
        resolve,
        documentState,
        hiddenMatch,
        nearest,
        snapshot,
        byRef,
        refFor,
        probe,
        hitPoint,
        frameOffset,
        frameHit,
        revealFrame,
        scrollIntoViewIfNeeded,
        scrollAligned,
        pointerStates,
        clickablePoint,
        classicOrigin,
        guardHits,
        endHitGuard,
        dragSource,
        watchDrag,
        unwatchDrag,
        nativeDrag,
        startDrag,
        dropAt,
        endDrag,
        clearForTyping,
        fillDirect,
        typingState,
        settledTypingState,
        selectOptions,
        info,
        describe,
        isVisible,
        accName,
        getRole,
        installCapture,
        drainCapture,
    };
})();
