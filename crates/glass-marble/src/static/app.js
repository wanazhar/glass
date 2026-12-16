/* global MarbleLogic */
(() => {
    'use strict';
    const L = MarbleLogic;
    const t = text => text;
    const $ = id => document.getElementById(id);
    const enc = encodeURIComponent;
    const s = {
        data: { tasks: [], conversations: [], approvals: [], memory: {}, routines: {}, control: {} },
        people: [], shared: [], threads: [], entries: [], status: { stream: false, requestFailed: false, engine: false },
        health: {}, route: L.route(location.hash), generation: 0, refreshId: 0, sequence: 0,
        defaultChat: undefined, missing: false, transcriptError: '', live: new Map(), drafts: new Map(),
        errors: new Map(), open: new Set(), loaded: false, busy: false, tools: null, crates: null, approvalChats: new Map(), humanInputs: [],
    };
    const events = ['hello', 'turn_start', 'waiting', 'text', 'text_reset', 'reasoning', 'tool', 'tool_start', 'tool_end', 'tool_progress',
        'tool_cancel', 'usage', 'steered', 'queued', 'notice', 'error', 'settled', 'cancel_requested',
        'approval', 'approval_pending', 'approval_resolved', 'state', 'control_denied', 'control', 'memory',
        'memory_suggestion', 'routine', 'retention', 'steer_queued', 'steer_rejected', 'conversation', 'prism', 'everyone', 'handoff', 'council', 'runtime',
        'human_action', 'human_action_resolved', 'human_input', 'human_input_closed', 'signInHandoff.created', 'signInHandoff.resolved',
        'connector.oauth.started', 'connector.oauth.resolved', 'channel.draft.created', 'channel.draft.updated', 'channel.draft.discarded',
        'channel.draft.sent', 'channel.draft.failed'];
    function el(tag, cls, ...children) {
        const node = document.createElement(tag);
        if (cls) node.className = cls;
        node.append(...children.filter(x => x !== null && x !== undefined));
        return node;
    }
    function button(label, action, cls = '') {
        const b = el('button', cls, label); b.type = 'button'; b.addEventListener('click', action); return b;
    }
    function link(label, href, cls = '') { const a = el('a', cls, label); a.href = href; return a; }
    function svgNode(tag, attrs) {
        const node = document.createElementNS('http://www.w3.org/2000/svg', tag);
        for (const [key, value] of Object.entries(attrs)) node.setAttribute(key, value);
        return node;
    }
    function icon(name) {
        const paths = { everyone: 'M3 16v-2a4 4 0 0 1 4-4h3a4 4 0 0 1 4 4v2M15 4a3 3 0 0 1 0 6m1 1a4 4 0 0 1 3 4M11 5a3 3 0 1 1-6 0 3 3 0 0 1 6 0Z', marbles: 'M8 6a4 4 0 1 1-8 0 4 4 0 0 1 8 0Zm12 0a4 4 0 1 1-8 0 4 4 0 0 1 8 0ZM8 16a4 4 0 1 1-8 0 4 4 0 0 1 8 0Zm12 0a4 4 0 1 1-8 0 4 4 0 0 1 8 0Z', activity: 'M1 11h4l3-8 5 15 3-7h5', settings: 'M4 5h16M4 11h16M4 17h16M8 2v6m8 0v6m-6 0v6', arrow: 'm8 4-6 6 6 6m-6-6h17', chevron: 'm8 5 5 5-5 5', tool: 'm5 2 5 5-3 3-5-5v5l4 4 4-1 7 7 3-3-7-7 1-4-4-4Z', more: 'M4 10h1m5 0h1m5 0h1' };
        paths.close = 'M5 5l12 12M17 5 5 17';
        const svg = svgNode('svg', { viewBox: '0 0 22 22', class: 'icon', 'aria-hidden': 'true' });
        svg.append(svgNode('path', { d: paths[name] || paths.tool })); return svg;
    }
    function glyph(person = {}) {
        const svg = svgNode('svg', { viewBox: '0 0 28 28', class: 'glyph', 'aria-hidden': 'true' });
        const shapes = { circle: ['circle', { cx: 14, cy: 14, r: 12 }], hex: ['polygon', { points: '7,2 21,2 28,14 21,26 7,26 0,14' }], shield: ['path', { d: 'M2 3h24v10c0 8-12 13-12 13S2 21 2 13Z' }], drop: ['path', { d: 'M14 1C11 7 3 12 3 18a11 9 0 0 0 22 0C25 12 17 7 14 1Z' }], star: ['polygon', { points: '14,1 18,9 27,11 21,18 22,27 14,23 6,27 7,18 1,11 10,9' }], square: ['rect', { x: 2, y: 2, width: 24, height: 24, rx: 6 }] };
        const [tag, attrs] = shapes[person.glyph] || shapes.circle;
        const hue = Number.isFinite(Number(person.hue)) ? Number(person.hue) : 210;
        svg.append(svgNode(tag, { ...attrs, fill: `hsl(${hue} 38% 69%)` }));
        for (const cx of [10, 18]) svg.append(svgNode('circle', { cx, cy: 14, r: 1.35, fill: '#252a33' }));
        return svg;
    }
    const person = id => s.people.find(p => p.id === id);
    const personality = p => p.role && !p.isDefault ? p.role : p.persona?.split('\n')[0] || t('Your everyday Marble');
    const current = () => person(s.route.id || 'marble');
    const chatRoute = id => '#/m/' + enc(id);
    const tasks = () => s.data.tasks || [];
    const approvals = () => s.data.approvals || [];
    const suggestions = () => s.data.memory?.suggestions || [];
    const personForChat = id => s.people.find(p => !p.isDefault && p.conversationId === id) || person('marble');
    function defaultChats() {
        const owned = new Set(s.people.filter(p => !p.isDefault).map(p => p.conversationId));
        return (s.data.conversations || []).filter(c => c.id !== 'everyone' && !c.id.startsWith('everyone-session-') && !c.id.startsWith('ticket-session-') && !owned.has(c.id)).sort((a, b) => b.updatedAt - a.updatedAt);
    }
    function conversation() { return current()?.isDefault ? s.defaultChat : current()?.conversationId; }
    function running() { const id = conversation(); return tasks().find(task => id && task.conversationId === id && task.status === 'running'); }
    function humanError(error) {
        return String(error.message || error).replace(/\bprism\b/ig, t('Marble')).replace(/\bdispatch\b/ig, t('send')).replace(/\bswarm\b/ig, t('group')).replace(/\blane\b/ig, t('chat')).replace(/\broster\b/ig, t('Marbles'));
    }
    async function api(path, body, options = {}) {
        let response;
        try { response = await fetch(path, { credentials: 'same-origin', ...options, ...(body === undefined ? {} : { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }) }); }
        catch (error) { s.status = L.reduceStatus(s.status, { type: 'request', ok: false }); renderStatus(); throw error; }
        s.status = L.reduceStatus(s.status, { type: 'request', ok: true }); renderStatus();
        if (response.status === 401) {
            if (!$('unlock').open) $('unlock').showModal();
            throw Object.assign(new Error(t('Unlock this host to continue.')), { status: 401 });
        }
        const value = await response.json();
        if (path === '/healthz') { s.health = value; s.status = L.reduceStatus(s.status, { type: 'health', health: value }); renderStatus(); return value; }
        if (!response.ok) throw Object.assign(new Error(value.message || value.error || t('Request failed')), { status: response.status });
        return value;
    }
    async function action(key, path, body = {}, after) {
        if (document.activeElement.tagName === 'BUTTON') document.activeElement.blur();
        s.errors.delete(key); showError(key, '');
        try { const result = await api(path, body); if (after) after(result); await refresh(); return true; }
        catch (error) { s.errors.set(key, humanError(error)); showError(key, humanError(error)); return false; }
    }
    function errorNode(key) { const n = el('p', 'error', s.errors.get(key) || ''); n.dataset.error = key; n.setAttribute('role', 'alert'); return n; }
    function showError(key, message) { document.querySelectorAll('[data-error]').forEach(n => { if (n.dataset.error === key) n.textContent = message; }); }
    function statusText(p) {
        const relevant = tasks().filter(task => p.isDefault ? !s.people.some(m => !m.isDefault && m.conversationId === task.conversationId) : task.conversationId === p.conversationId);
        const waiting = approvals().map(approval => ({ ...approval, owner: approvalOwner(approval)?.id }));
        return L.marbleStatus(p, relevant, waiting);
    }
    function renderStatus() { document.querySelectorAll('[data-connection]').forEach(n => { n.textContent = L.statusLabel(s.status); n.parentNode.dataset.connected = String(L.statusLabel(s.status) === 'Connected'); }); }
    function connection(cls = '') {
        const text = el('span'); text.dataset.connection = ''; text.textContent = L.statusLabel(s.status);
        const n = el('div', 'connection ' + cls, el('span', 'dot'), text); n.dataset.connected = String(L.statusLabel(s.status) === 'Connected'); n.setAttribute('role', 'status'); return n;
    }
    function nav(label, screen, count) {
        const active = screen === 'marbles' ? ['marbles', 'chat', 'info', 'new'].includes(s.route.screen) : screen === s.route.screen;
        const a = link(null, '#/' + screen, 'nav-item' + (active ? ' active' : ''));
        if (active) a.setAttribute('aria-current', 'page');
        a.append(icon(screen), el('span', '', label)); if (count) a.append(el('span', 'badge', String(count))); return a;
    }
    function renderRail() {
        const count = approvals().length + suggestions().length;
        $('rail').replaceChildren(el('div', 'brand', glyph(), t('Marble')), nav(t('Everyone'), 'everyone'));
        $('rail').append(el('div', 'rail-heading', el('span', '', t('Marbles')), link(t('New Marble'), '#/new', 'button')));
        for (const p of s.people) {
            const a = link(null, chatRoute(p.id), 'nav-item' + (s.route.id === p.id ? ' active' : ''));
            a.append(glyph(p), el('div', 'row-copy', el('strong', '', p.name), el('span', '', personality(p)), el('span', '', statusText(p))));
            if (s.route.id === p.id) a.setAttribute('aria-current', 'page'); $('rail').append(a);
        }
        $('rail').append(el('div', 'rail-bottom', nav(t('Activity'), 'activity', count), nav(t('Settings'), 'settings'), connection()));
        $('tabs').replaceChildren(nav(t('Everyone'), 'everyone'), nav(t('Marbles'), 'marbles'), nav(t('Activity'), 'activity', count), nav(t('Settings'), 'settings'));
    }
    function overflow() {
        const details = el('details', 'menu'); const summary = el('summary', '', icon('more')); summary.setAttribute('aria-label', t('Everyone options'));
        details.append(summary, el('div', 'menu-content', button(t('Clear'), () => {
            details.open = false;
            if (confirm(t('Clear Everyone? This deletes the shared timeline, not the individual chats.'))) action('conversation', '/api/everyone/clear');
        }, 'danger'))); return details;
    }
    const threadUrl = id => '#/everyone/' + enc(id);
    const threadTitle = thread => thread.title || thread.parentPreview || t('Thread');
    function threadAction(thread, verb) {
        if (verb === 'delete' && !confirm(t('Delete this thread and its history?'))) return;
        action('conversation', '/api/threads/' + enc(thread.id) + '/' + verb, {}, () => {
            if (s.route.id === thread.id) location.hash = '#/everyone';
        });
    }
    function createEveryoneThread() {
        const title = prompt(t('Thread title'));
        if (title?.trim()) action('conversation', '/api/threads', {
            conversation_id: 'everyone', title: title.trim()
        }, result => { location.hash = threadUrl(result.thread.id); });
    }
    function renderEveryoneLobby() {
        const active = s.threads.filter(thread => !thread.archived);
        const archived = s.threads.filter(thread => thread.archived);
        const row = (thread, actions) => el('div', 'record',
            link(threadTitle(thread), threadUrl(thread.id)),
            el('div', 'actions', ...actions.map(([verb, label]) =>
                button(t(label), () => threadAction(thread, verb)))));
        const page = el('div', 'timeline');
        if (!active.length) page.append(el('div', 'empty', icon('everyone'),
            el('h2', '', t('No threads yet')), el('p', '', t('Start a thread to talk with Everyone.'))));
        for (const thread of active) page.append(row(thread, [['archive', 'Archive'], ['delete', 'Delete']]));
        const old = link(t('Earlier messages'), threadUrl('history'), 'button');
        const archive = el('details', '', el('summary', '', t('Archived')));
        for (const thread of archived) archive.append(row(thread, [['restore', 'Restore']]));
        page.append(old, archive, errorNode('conversation'));
        $('main').replaceChildren(page);
    }
    function earlierChats() {
        const details = el('details', 'menu', el('summary', '', t('Earlier chats')));
        const items = el('div', 'menu-content');
        const search = el('input'); search.type = 'search'; search.placeholder = t('Search chats'); search.setAttribute('aria-label', t('Search chats'));
        const results = el('div'); let searchId = 0;
        const choose = id => { s.defaultChat = id; s.missing = false; s.transcriptError = ''; s.entries = []; s.generation++; details.open = false; render(); refresh(); };
        const rows = (chats) => { results.replaceChildren(); for (const chat of chats) {
            const row = el('div', 'record', button(chat.title || t('Untitled chat'), () => choose(chat.id), 'quiet'));
            row.append(el('div', 'actions', button(t('Rename'), () => { const title = prompt(t('Chat name'), chat.title); if (title?.trim()) action('conversation', '/api/conversations/' + enc(chat.id) + '/rename', { title: title.trim() }); }), button(t('Delete'), () => {
                if (confirm(t('Delete this chat and its history?'))) action('conversation', '/api/conversations/' + enc(chat.id) + '/delete', {}, () => { if (s.defaultChat === chat.id) choose(null); });
            }, 'danger'))); results.append(row);
        } };
        rows(defaultChats());
        search.addEventListener('input', async () => {
            const request = ++searchId;
            try { const result = await api('/api/transcript/search?q=' + enc(search.value)); if (request !== searchId) return;
                const ids = new Set((result.hits || []).map(e => e.conversationId));
                rows(defaultChats().filter(c => c.title.toLowerCase().includes(search.value.toLowerCase()) || ids.has(c.id)));
            } catch (error) { if (request === searchId) results.replaceChildren(el('p', 'error', humanError(error))); }
        });
        items.append(search, results, link(t('Export this chat'), '/api/export?conversationId=' + enc(conversation() || ''), 'button'));
        details.append(items); return details;
    }
    function header() {
        const screen = s.route.screen; const p = current();
        const chat = screen === 'chat' || screen === 'info';
        const thread = screen === 'everyone' && s.threads.find(item => item.id === s.route.id);
        const title = chat ? p?.name || t('Missing Marble') : thread ? threadTitle(thread) : ({ everyone: t('Everyone'), marbles: t('Marbles'), activity: t('Activity'), settings: t('Settings'), new: t('New Marble') }[screen] || t('Not found'));
        const titleBlock = el('div', 'heading', el('h1', '', title));
        if (chat && p) titleBlock.append(el('p', 'muted', statusText(p)));
        if (screen !== 'everyone') titleBlock.append(connection('mobile-status'));
        const actions = el('div', 'header-actions');
        if (screen === 'everyone') {
            actions.append(connection('mobile-status'));
            if (!s.route.id) actions.append(button(t('New thread'), createEveryoneThread));
            else {
                actions.append(link(t('Threads'), '#/everyone', 'button'));
                if (thread && !thread.archived) actions.append(button(t('Archive'), () => threadAction(thread, 'archive')));
                if (thread) actions.append(button(t('Delete'), () => threadAction(thread, 'delete')));
                if (s.route.id === 'history') actions.append(overflow());
            }
        }
        if (chat && p) {
            if (p.isDefault) actions.append(earlierChats(), button(t('New chat'), () => { s.defaultChat = null; s.generation++; s.entries = []; s.missing = false; s.transcriptError = ''; s.errors.delete('conversation'); render(); }));
            const infoToggle = link(t('Info'), chatRoute(p.id) + (screen === 'info' ? '' : '/info'), 'button');
            infoToggle.setAttribute('aria-expanded', String(screen === 'info')); actions.append(infoToggle);
        }
        if (screen === 'marbles') actions.append(link(t('New Marble'), '#/new', 'button'));
        $('topbar').replaceChildren();
        if (chat || screen === 'new') {
            const back = link(icon('arrow'), screen === 'info' ? chatRoute(p?.id || 'marble') : '#/marbles', 'button quiet back'); back.setAttribute('aria-label', t('Back')); $('topbar').append(back);
        }
        if (chat && p) $('topbar').append(glyph(p));
        $('topbar').append(titleBlock, actions);
    }
    function prose(text, fallback) {
        const container = el('div', 'prose');
        const appendInline = (parent, content) => content.forEach(part => parent.append(part.tag === 'text' ? document.createTextNode(part.text) : el(part.tag, '', part.text)));
        for (const block of L.markdown(L.messagePart(text, fallback))) {
            const node = el(block.tag);
            if (block.tag === 'pre') node.append(el('code', '', block.text));
            else if (block.items) for (const item of block.items) { const li = el('li'); appendInline(li, item); node.append(li); }
            else appendInline(node, block.content);
            container.append(node);
        }
        return container;
    }
    function disclosure(label, child, key) {
        const d = el('details', 'thought', el('summary', '', label), child); d.open = s.open.has(key);
        d.addEventListener('toggle', () => d.open ? s.open.add(key) : s.open.delete(key)); return d;
    }
    function toolStep(tool) {
        const name = tool.tool || tool.name || t('Tool');
        const label = name === 'bash' ? t('Running command') : t('Using ') + name;
        return el('div', 'tool-step', icon('tool'), el('span', '', label, tool.text || tool.summary ? ' · ' + String(tool.text || tool.summary).slice(0, 240) : ''));
    }
    function councilCard(entry, key) {
        const council = entry.payload?.council || {};
        const phase = council.phase || entry.status || t('convened');
        const card = el('div', 'request-card council-card', el('h3', '', t('Council'), el('span', 'phase', phase)));
        card.append(el('p', 'council-question', council.question || entry.text));
        const spent = council.spent || {}; const budget = council.budget || {};
        card.append(el('p', 'muted small', t('Budget: ') + String(spent.turns || 0) + '/' + String(budget.maxTurns || 0) + t(' turns · ') + String(spent.totalTokens || 0) + '/' + String(budget.maxTokens || 0) + t(' tokens')));
        const proposals = council.proposals || [];
        if (proposals.length) {
            const list = el('div', 'council-proposals');
            proposals.forEach((proposal, index) => {
                const detail = disclosure((person(proposal.marble)?.name || proposal.marble || t('Member')) + (proposal.revised ? t(' · revised') : ''), el('div', '', prose(proposal.text), ...(proposal.evidenceRefs?.length ? [el('p', 'muted small', t('Evidence: ') + proposal.evidenceRefs.join(', '))] : [])), key + '-proposal-' + index);
                list.append(el('div', 'council-proposal', el('p', 'muted small', t('Proposal ') + index), detail));
            });
            card.append(disclosure(t('Proposals (') + proposals.length + ')', list, key + '-proposals'));
        }
        const votes = council.votes || [];
        if (votes.length) {
            const tally = proposals.map((_, index) => votes.filter(vote => vote.option === index).length);
            card.append(el('p', 'muted small', t('Votes: ') + tally.map((count, index) => index + ': ' + count).join(' · ')));
            const rationale = el('div');
            votes.forEach(vote => rationale.append(el('p', 'small muted', (person(vote.marble)?.name || vote.marble) + t(' → proposal ') + vote.option + ' · ' + Math.round((vote.confidence || 0) * 100) + '% — ' + (vote.rationale || ''))));
            card.append(disclosure(t('Vote rationale'), rationale, key + '-votes'));
        }
        if ((council.critiques || []).length) {
            const critiques = el('div');
            council.critiques.forEach(critique => critiques.append(el('p', 'small muted', (person(critique.marble)?.name || critique.marble) + t(' on proposal ') + critique.targetProposal + ' · ' + critique.severity + ' — ' + critique.text)));
            card.append(disclosure(t('Critiques (') + council.critiques.length + ')', critiques, key + '-critiques'));
        }
        if (council.decision?.text) {
            card.append(el('h4', '', council.decision.overruled ? t('Owner decision') : t('Decision')), prose(council.decision.text));
            for (const dissent of council.decision.dissent || []) card.append(el('p', 'small muted', t('Dissent — ') + (person(dissent.marble)?.name || dissent.marble) + ': ' + dissent.text));
        }
        const actions = el('div', 'actions');
        if (!['done', 'cancelled'].includes(phase)) actions.append(button(t('Cancel council'), () => action(key, '/api/councils/' + enc(council.id) + '/cancel')));
        if (phase !== 'cancelled') actions.append(button(t('Overrule'), () => {
            const decision = window.prompt(t('Decision the council should record'));
            if (decision?.trim()) action(key, '/api/councils/' + enc(council.id) + '/overrule', { decision });
        }));
        if (actions.childNodes.length) card.append(actions);
        card.append(errorNode(key));
        return card;
    }
    const payloadText = (payload, keys) => {
        for (const key of keys) {
            const value = payload?.[key];
            if (typeof value === 'string' && value) return value;
        }
        return '';
    };
    const humanActionStatus = status => ({
        pending: t('Pending'), approved: t('Approved'), answered: t('Answered'), denied: t('Denied'), declined: t('Declined'),
        cancelled: t('Cancelled'), expired: t('Expired'), completed: t('Completed'),
    })[status] || status || t('Pending');
    function markActionForm(form, key = '') {
        if (key) form.dataset.actionKey = key;
        const dirty = () => { form.dataset.dirty = 'true'; };
        form.addEventListener('input', dirty);
        form.addEventListener('change', dirty);
        return form;
    }
    async function quietAction(key, path, body = {}, reload = true) {
        s.errors.delete(key); showError(key, '');
        try {
            const result = await api(path, body);
            if (reload) {
                document.querySelectorAll('form[data-action-key]').forEach(form => {
                    if (form.dataset.actionKey !== key) return;
                    delete form.dataset.dirty;
                    if (form.contains(document.activeElement)) document.activeElement.blur();
                });
                await refresh();
            }
            return result;
        } catch (error) {
            const message = humanError(error);
            s.errors.set(key, message); showError(key, message);
            return null;
        }
    }
    function approvalCredentialsComplete(inputs) {
        return inputs.some(item => item.input.value.length > 0);
    }
    function approvalDecisionForm(approval, key) {
        const form = markActionForm(el('form', 'human-action-form'), key);
        const args = approval.arguments || {};
        const target = args.path || args.command || args.url || approval.tool;
        const signIn = approval.signIn || approval.sign_in;
        const credentialInputs = [];
        form.append(el('p', 'small muted', approval.tool + (target && target !== approval.tool ? ' · ' + target : '')));
        if (approval.detail) form.append(el('p', '', approval.detail));
        if (approval.reason) form.append(el('p', 'small muted', approval.reason));
        if (approval.conflict) form.append(el('p', 'small muted', approval.conflict));
        if (signIn?.kind === 'browser' && signIn.mode === 'credentials') {
            if (signIn.origin) form.append(el('p', 'small muted', signIn.origin));
            for (const item of signIn.fields || []) {
                const input = el('input');
                input.type = item.secret ? 'password' : 'text';
                input.autocomplete = 'off';
                input.dataset.credentialField = item.id;
                form.append(el('label', 'field', el('span', '', item.label || item.id), input));
                credentialInputs.push({ id: item.id, input });
            }
            if (credentialInputs.length) form.append(el('p', 'small muted', t('Enter the missing values. They go only to this sign-in request.')));
        }
        const detailText = JSON.stringify(args, null, 2);
        if (detailText && detailText !== '{}') form.append(disclosure(t('Request details'), el('pre', 'small', detailText), key + '-details'));
        const gatherCredentials = () => {
            const credentials = {};
            for (const item of credentialInputs) if (item.input.value) credentials[item.id] = item.input.value;
            return Object.keys(credentials).length ? credentials : undefined;
        };
        const decide = (allow, mode) => {
            const body = {};
            if (allow) {
                if (mode === 'session') { body.remember = 'session'; body.expiresInMs = 2 * 60 * 60 * 1000; }
                if (mode === 'always') body.remember = true;
                const credentials = gatherCredentials();
                if (credentials) body.credentials = credentials;
            }
            quietAction(key, '/api/approvals/' + enc(approval.requestId) + '/' + (allow ? 'allow' : 'deny'), body);
        };
        const allowOnce = button(t('Allow once'), () => decide(true, 'once'), 'primary');
        const session = button(t('This session'), () => decide(true, 'session'));
        const always = button(t('Always allow'), () => decide(true, 'always'));
        const deny = button(t('Deny'), () => decide(false, 'once'), 'danger');
        const update = () => {
            const missing = credentialInputs.length && !approvalCredentialsComplete(credentialInputs);
            for (const choice of [allowOnce, session, always]) choice.disabled = !!missing;
        };
        form.addEventListener('input', update);
        form.addEventListener('submit', event => { event.preventDefault(); if (!allowOnce.disabled) decide(true, 'once'); });
        const choices = [deny];
        if (approval.rememberable) choices.push(session, always);
        choices.push(allowOnce);
        form.append(el('div', 'actions', ...choices), errorNode(key));
        update();
        return form;
    }
    function desktopOwnerPanel(key) {
        const frame = el('div', 'desktop-frame');
        frame.tabIndex = 0;
        frame.setAttribute('role', 'application');
        frame.setAttribute('aria-label', t('Host screen'));
        const image = el('img');
        image.alt = t('Host screen');
        image.draggable = false;
        image.src = '/api/desktop/stream';
        frame.append(image);
        const sendInput = input => quietAction(key + '-input', '/api/desktop/input', input, false);
        const point = event => {
            const box = frame.getBoundingClientRect();
            return {
                x: Math.min(1, Math.max(0, (event.clientX - box.left) / Math.max(1, box.width))),
                y: Math.min(1, Math.max(0, (event.clientY - box.top) / Math.max(1, box.height))),
            };
        };
        let dragStart = null;
        let dragging = false;
        frame.addEventListener('pointerdown', event => {
            if (event.button !== 0) return;
            event.preventDefault();
            frame.focus();
            dragStart = { ...point(event), clientX: event.clientX, clientY: event.clientY };
            dragging = false;
            try { frame.setPointerCapture(event.pointerId); } catch (_) {}
        });
        frame.addEventListener('pointermove', event => {
            if (!dragStart) return;
            const distance = Math.hypot(event.clientX - dragStart.clientX, event.clientY - dragStart.clientY);
            if (distance > 7) dragging = true;
        });
        let skipClick = false;
        frame.addEventListener('pointerup', event => {
            if (!dragStart || event.button !== 0) return;
            event.preventDefault();
            const start = dragStart;
            const end = point(event);
            dragStart = null;
            skipClick = dragging;
            if (dragging) sendInput({ action: 'pointer-drag', x: start.x, y: start.y, toX: end.x, toY: end.y });
            dragging = false;
        });
        frame.addEventListener('pointercancel', () => { dragStart = null; dragging = false; skipClick = false; });
        frame.addEventListener('click', event => {
            if (skipClick) { skipClick = false; return; }
            frame.focus();
            const at = point(event);
            const action = event.detail >= 3 ? 'pointer-triple-click' : event.detail === 2 ? 'pointer-double-click' : 'pointer-click';
            sendInput({ action, x: at.x, y: at.y, button: 'left' });
        });
        frame.addEventListener('contextmenu', event => {
            event.preventDefault(); frame.focus();
            const at = point(event);
            sendInput({ action: 'pointer-click', x: at.x, y: at.y, button: 'right' });
        });
        frame.addEventListener('wheel', event => {
            event.preventDefault();
            const at = point(event);
            const deltaY = Math.max(-800, Math.min(800, event.deltaY));
            const deltaX = Math.max(-800, Math.min(800, event.deltaX));
            sendInput({ action: 'scroll', x: at.x, y: at.y, deltaX, deltaY });
        }, { passive: false });
        const keyNames = { Enter: 'enter', Backspace: 'backspace', Tab: 'tab', Escape: 'escape', Delete: 'delete', ArrowUp: 'up', ArrowDown: 'down', ArrowLeft: 'left', ArrowRight: 'right', Home: 'home', End: 'end', PageUp: 'pageup', PageDown: 'pagedown', F1: 'f1', F2: 'f2', F3: 'f3', F4: 'f4', F5: 'f5', F6: 'f6', F7: 'f7', F8: 'f8', F9: 'f9', F10: 'f10', F11: 'f11', F12: 'f12', ' ': 'space' };
        const canonicalKey = key => {
            if (key && key.length === 1 && /^[a-z0-9]$/i.test(key)) return key.toLowerCase();
            return keyNames[key] || '';
        };
        frame.addEventListener('keydown', event => {
            const shiftedSpecial = event.shiftKey && !(event.key && event.key.length === 1);
            const modified = event.ctrlKey || event.metaKey || event.altKey || shiftedSpecial;
            if (modified) {
                const key = canonicalKey(event.key);
                const finalIsModifier = ['shift', 'control', 'ctrl', 'alt', 'meta'].includes(String(event.key).toLowerCase());
                if (!key || finalIsModifier) return;
                const keys = [];
                if (event.ctrlKey) keys.push('controll');
                if (event.altKey) keys.push('altl');
                if (event.shiftKey) keys.push('shiftl');
                if (event.metaKey) keys.push('superl');
                keys.push(key);
                if (keys.length >= 2 && keys.length <= 4) {
                    event.preventDefault();
                    sendInput({ action: 'key-chord', keys });
                }
                return;
            }
            if (event.key && event.key.length === 1) {
                event.preventDefault();
                sendInput({ action: 'text', text: event.key });
            } else if (keyNames[event.key]) {
                event.preventDefault();
                sendInput({ action: 'key-tap', key: keyNames[event.key] });
            }
        });
        const text = el('textarea');
        text.rows = 2;
        text.autocomplete = 'off';
        text.placeholder = t('Text to type on the host screen');
        const typeForm = markActionForm(el('form', 'desktop-type', text, button(t('Type'), () => text.closest('form')?.requestSubmit())), key + '-input');
        typeForm.addEventListener('submit', async event => {
            event.preventDefault();
            const value = text.value.replace(/\r\n?/g, '\n');
            if (!value) return;
            if ([...value].some(character => /\p{Cc}/u.test(character) && !['\n', '\t'].includes(character))) {
                const message = t('That text includes a character the host cannot type.');
                s.errors.set(key + '-input', message); showError(key + '-input', message);
                return;
            }
            text.value = '';
            const encoder = new TextEncoder();
            let piece = '';
            let sent = true;
            for (const character of value) {
                if (encoder.encode(piece + character).length > 500) {
                    sent = !!await sendInput({ action: 'text', text: piece });
                    if (!sent) break;
                    piece = character;
                } else piece += character;
            }
            if (sent && piece) sent = !!await sendInput({ action: 'text', text: piece });
            delete typeForm.dataset.dirty;
        });
        const actions = el('div', 'actions',
            button(t('Take over'), () => quietAction(key + '-take', '/api/desktop/control', { action: 'take' }, false)),
            button(t('Hand back'), () => quietAction(key + '-give', '/api/desktop/control', { action: 'give_back' }, false)));
        return el('div', 'desktop-owner', frame, actions, typeForm, errorNode(key + '-input'), errorNode(key + '-take'), errorNode(key + '-give'));
    }
    const desktopDisclosure = key => disclosure(t('Open host screen'), desktopOwnerPanel(key), key + '-desktop');
    function humanInputForEntry(entry) {
        const ticket = payloadText(entry.payload, ['ticket', 'humanInputRequestId', 'humanInputId', 'requestId', 'id']);
        return (s.humanInputs || []).find(prompt => prompt.ticket === ticket);
    }
    function questionEditor(prompt, key) {
        const questions = Array.isArray(prompt.questions) ? prompt.questions : [];
        const form = markActionForm(el('form', 'human-action-form'), key);
        const typed = [];
        questions.forEach((question, index) => {
            const group = el('fieldset', 'choice-group', el('legend', '', question.header || t('Question ') + (index + 1)), el('p', '', question.question || ''));
            const name = key + '-question-' + index;
            const boxes = [];
            for (const option of question.options || []) {
                const input = el('input');
                input.type = question.multiSelect ? 'checkbox' : 'radio';
                input.name = name;
                input.value = option.label || '';
                input.dataset.question = String(index);
                boxes.push(input);
                const label = el('label', 'choice', input, el('span', '', el('strong', '', option.label || ''), ...(option.description ? [el('span', 'small muted', option.description)] : []), ...(option.recommended ? [el('span', 'small muted', t('Recommended'))] : [])));
                group.append(label);
            }
            const answer = el('input');
            answer.type = question.secret ? 'password' : 'text';
            answer.autocomplete = 'off';
            answer.placeholder = (question.options || []).length ? t('Something else') : t('Your answer');
            answer.addEventListener('input', () => {
                if (!question.multiSelect && answer.value) boxes.forEach(box => { box.checked = false; });
            });
            typed[index] = answer;
            group.append(answer);
            form.append(group);
        });
        const collect = () => questions.map((question, index) => {
            const chosen = Array.from(form.querySelectorAll('[data-question="' + index + '"]:checked')).map(input => input.value);
            const value = typed[index]?.value || '';
            if (value.trim()) {
                if (question.multiSelect) chosen.push(value);
                else return [value];
            }
            return chosen;
        });
        const send = button(t('Send'), () => form.requestSubmit(), 'primary');
        const skip = button(t('Skip'), () => quietAction(key, '/api/human-input', { ticket: prompt.ticket, cancel: true }));
        form.addEventListener('submit', event => {
            event.preventDefault();
            const answers = collect();
            if (!answers.length || answers.some(chosen => !chosen.length)) {
                s.errors.set(key, t('Answer every question.')); showError(key, t('Answer every question.'));
                return;
            }
            quietAction(key, '/api/human-input', { ticket: prompt.ticket, answers });
        });
        form.append(el('div', 'actions', skip, send), errorNode(key));
        return form;
    }
    function secretEditor(prompt, key) {
        const input = el('input');
        input.type = 'password'; input.autocomplete = 'off'; input.required = true;
        const form = markActionForm(el('form', 'human-action-form',
            el('p', '', prompt.purpose || t('A secret is needed to continue.')),
            ...(prompt.destination ? [el('p', 'small muted', t('Sent only to ') + prompt.destination)] : []),
            ...(prompt.operation ? [el('p', 'small muted', t('For ') + prompt.operation)] : []),
            el('p', 'small muted', t('The secret is passed straight to this request. It is not saved or shown in the chat.')),
            el('label', 'field', el('span', '', t('Secret')), input),
            el('div', 'actions',
                button(t('Don’t send'), () => quietAction(key, '/api/human-input', { ticket: prompt.ticket, cancel: true })),
                button(t('Send'), () => form.requestSubmit(), 'primary')),
            errorNode(key)), key);
        form.addEventListener('submit', event => {
            event.preventDefault();
            const secret = input.value;
            const bytes = new TextEncoder().encode(secret).length;
            if (!secret.trim() || bytes > Number(prompt.maxBytes || 4096)) {
                const message = t('Enter a secret within the requested size.');
                s.errors.set(key, message); showError(key, message);
                return;
            }
            input.value = '';
            quietAction(key, '/api/human-input', { ticket: prompt.ticket, secret });
        });
        return form;
    }
    function humanApprovalEditor(prompt, key) {
        return markActionForm(el('form', 'human-action-form',
            ...(prompt.review ? [el('p', '', prompt.review)] : []),
            ...(prompt.reason ? [el('p', 'small muted', prompt.reason)] : []),
            el('div', 'actions',
                button(t('Deny'), () => quietAction(key, '/api/human-input', { ticket: prompt.ticket, allow: false }), 'danger'),
                button(t('Allow'), () => quietAction(key, '/api/human-input', { ticket: prompt.ticket, allow: true }), 'primary')),
            errorNode(key)), key);
    }
    function humanInputEditor(entry, key) {
        const prompt = humanInputForEntry(entry);
        if (!prompt) return el('p', 'small muted', t('Waiting for the request details…'));
        if (prompt.kind === 'question') return questionEditor(prompt, key);
        if (prompt.kind === 'approval') return humanApprovalEditor(prompt, key);
        return secretEditor(prompt, key);
    }
    function memoryItem(id) {
        const facts = (s.data.memory?.facts || []).map(item => ({ ...item, kindLabel: t('Memory') }));
        const skills = (s.data.memory?.skills || []).map(item => ({ ...item, text: item.name || item.text, kindLabel: t('Saved method') }));
        return [...facts, ...skills].find(item => item.id === id);
    }
    function memoryConsentEditor(entry, key) {
        const payload = entry.payload || {};
        const id = payloadText(payload, ['memoryConsentId', 'consentId', 'pruningId', 'id']);
        if (payload.decision === 'pruneMemory') {
            const itemIds = Array.isArray(payload.itemIds) ? payload.itemIds : [];
            const boxes = [];
            const form = markActionForm(el('form', 'human-action-form'), key);
            for (const itemId of itemIds) {
                const item = memoryItem(itemId);
                const input = el('input'); input.type = 'checkbox'; input.checked = true; input.value = itemId;
                boxes.push(input);
                form.append(el('label', 'choice', input, el('span', '', el('strong', '', item?.kindLabel || t('Memory')), el('span', '', item?.text || itemId))));
            }
            const submit = selected => quietAction(key, '/api/knowledge/' + enc(id) + '/confirm-pruning', { selected });
            form.append(el('div', 'actions',
                button(t('Keep everything'), () => submit([])),
                button(t('Forget selected'), () => submit(boxes.filter(box => box.checked).map(box => box.value)), 'danger')),
                errorNode(key));
            return form;
        }
        const owner = payload.owner || '';
        const thread = payload.threadId || '';
        const facts = (s.data.memory?.facts || []).filter(fact => fact.owner === owner && !(fact.permittedThreads || []).includes(thread));
        const select = el('select');
        for (const fact of facts) {
            const option = el('option', '', fact.text || fact.id);
            option.value = fact.id;
            select.append(option);
        }
        const form = markActionForm(el('form', 'human-action-form',
            facts.length ? el('label', 'field', el('span', '', t('Memory to share in this thread')), select) : el('p', 'small muted', t('No private memory is available to share.')),
            el('div', 'actions',
                button(t('Don’t share'), () => quietAction(key, '/api/knowledge/' + enc(id) + '/resolve-consent', { factId: null })),
                button(t('Share'), () => quietAction(key, '/api/knowledge/' + enc(id) + '/resolve-consent', { factId: select.value }), 'primary')),
            errorNode(key)), key);
        if (!facts.length) form.querySelector('.primary').disabled = true;
        return form;
    }
    function draftForEntry(entry) {
        const id = payloadText(entry.payload, ['draftId', 'channelDraftId', 'draft', 'channelDraft']);
        return (s.data.channelDrafts || []).find(draft => draft.id === id);
    }
    function sendConfirmationEditor(entry, key) {
        const draft = draftForEntry(entry);
        if (!draft) return el('p', 'small muted', t('The draft is no longer available.'));
        const channel = (s.data.channels || []).find(item => item.id === draft.channelId);
        const container = el('div', 'human-action-detail',
            el('dl', 'connection-values',
                el('div', 'connection-row', el('dt', '', t('To')), el('dd', '', draft.target || '')),
                ...(draft.subject ? [el('div', 'connection-row', el('dt', '', t('Subject')), el('dd', '', draft.subject))] : []),
                ...(channel?.name ? [el('div', 'connection-row', el('dt', '', t('Channel')), el('dd', '', channel.name))] : [])),
            el('pre', 'draft-body', draft.body || ''));
        if (!['draft', 'failed'].includes(draft.status)) {
            container.append(el('p', 'small muted', t('Draft status: ') + (draft.status || t('unknown'))));
            return container;
        }
        if (draft.error) container.append(el('p', 'error', draft.error));
        container.append(
            el('div', 'actions',
                button(t('Discard'), () => quietAction(key, '/api/channels/drafts/' + enc(draft.id) + '/discard'), 'danger'),
                button(t('Approve and send'), () => quietAction(key, '/api/channels/drafts/' + enc(draft.id) + '/approve'), 'primary')),
            errorNode(key));
        return container;
    }
    function signInHandoffEditor(entry, key) {
        const id = payloadText(entry.payload, ['signInHandoffId', 'handoffId', 'handoff', 'id']);
        const handoff = (s.data.signInHandoffs || []).find(item => item.id === id);
        const open = !handoff || ['pending', 'active'].includes(handoff.status);
        if (!open) return el('p', 'small muted', t('This sign-in is already settled.'));
        return el('div', 'human-action-detail',
            desktopDisclosure(key),
            el('div', 'actions',
                button(t('Cancel'), () => quietAction(key, '/api/sign-in-handoffs/' + enc(id) + '/cancel'), 'danger'),
                button(t('I finished'), () => quietAction(key, '/api/sign-in-handoffs/' + enc(id) + '/complete'), 'primary')),
            errorNode(key));
    }
    function connectorOAuthEditor(entry, key) {
        const oauthId = payloadText(entry.payload, ['oauthId', 'connectorOAuthId']);
        const connectorId = payloadText(entry.payload, ['connectorId', 'connector']);
        const connector = (s.data.connectors || []).find(item => item.id === connectorId);
        const flow = (s.data.oauthFlows || []).find(item => item.id === oauthId);
        const pending = flow?.status === 'pending';
        if (connector?.auth?.status === 'connected') return el('p', 'small muted', t('This connector is connected.'));
        const container = el('div', 'human-action-detail');
        if (pending) container.append(desktopDisclosure(key));
        const actions = el('div', 'actions');
        if (connectorId && !pending) actions.append(button(t('Start sign-in'), () => quietAction(key, '/api/connectors/' + enc(connectorId) + '/oauth/start'), 'primary'));
        if (pending) actions.append(button(t('Check'), () => refresh()));
        if (connectorId && oauthId && pending) actions.append(button(t('Cancel'), () => quietAction(key, '/api/connectors/' + enc(connectorId) + '/oauth/cancel', { oauthId }), 'danger'));
        container.append(actions, errorNode(key));
        return container;
    }
    function approvalDecisionBlock(approval, key) {
        const block = el('div', 'human-action-detail', approvalDecisionForm(approval, key));
        if (approval.signIn || approval.sign_in) block.append(desktopDisclosure(key + '-approval'));
        return block;
    }
    function approvalForEntry(entry) {
        const ids = ['requestId', 'approvalId', 'request', 'callId', 'toolCallId', 'id'].map(key => entry.payload?.[key]).filter(Boolean);
        return approvals().find(approval => ids.includes(approval.requestId) || ids.includes(approval.callId));
    }
    function humanActionCard(entry, key) {
        const status = entry.status || 'pending';
        const card = el('article', 'request-card human-action-card');
        const title = el('h3', '', entry.title || entry.text || t('Needs you'));
        const chip = el('span', 'action-status status-' + status, humanActionStatus(status));
        card.append(el('div', 'human-action-head', title, chip));
        if (entry.body) card.append(el('p', 'human-action-body', entry.body));
        if (status === 'pending') {
            let detail = null;
            if (entry.kind === 'question' || entry.kind === 'secret' || (entry.kind === 'approval' && payloadText(entry.payload, ['ticket']))) detail = humanInputEditor(entry, key);
            else if (entry.kind === 'approval') {
                const approval = approvalForEntry(entry);
                detail = approval ? approvalDecisionBlock(approval, key) : el('p', 'small muted', t('Waiting for the approval details…'));
            } else if (entry.kind === 'memoryConsent') detail = memoryConsentEditor(entry, key);
            else if (entry.kind === 'sendConfirmation') detail = sendConfirmationEditor(entry, key);
            else if (entry.kind === 'signInHandoff') detail = signInHandoffEditor(entry, key);
            else if (entry.kind === 'connectorOAuth') detail = connectorOAuthEditor(entry, key);
            else if (entry.kind === 'desktopControl') detail = el('div', 'human-action-detail', desktopDisclosure(key));
            if (detail) card.append(detail);
        } else {
            const resolved = entry.resolvedAt ? new Date(entry.resolvedAt).toLocaleString() : '';
            card.append(el('p', 'small muted', humanActionStatus(status) + (resolved ? ' · ' + resolved : '')));
        }
        card.append(errorNode(key));
        return card;
    }
    function entryNode(entry, fallback, key) {
        if (['question', 'approval', 'secret', 'memoryConsent', 'signInHandoff', 'desktopControl', 'connectorOAuth', 'sendConfirmation'].includes(entry.kind) && (entry.status !== undefined || entry.payload !== undefined)) return humanActionCard(entry, key);
        if (entry.kind === 'failure') {
            const task = tasks().find(task => task.id === entry.taskId);
            return el('div', 'system-line', entry.text, ...(task ? [retry(task)] : []));
        }
        if (entry.kind === 'handoff') return el('p', 'handoff', L.handoffLine(entry));
        if (entry.kind === 'council') return councilCard(entry, key);
        if (entry.kind === 'system') return el('div', 'system-line', entry.text);
        if (entry.kind === 'reasoning') return disclosure(t('Thought'), prose(entry.text), key);
        if (entry.kind === 'tool') return toolStep({ tool: entry.text });
        const own = entry.kind === 'user';
        const p = person(entry.speaker) || fallback || person('marble');
        const body = el('div', 'message-body');
        if (!own) {
            const name = el('span', '', entry.speakerName || p?.name || t('Marble'));
            name.style.color = `hsl(${Number(p?.hue || 210)} 38% 52%)`;
            const time = el('time', '', entry.at ? new Date(entry.at).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' }) : '');
            body.append(el('div', 'speaker', name, time));
        }
        body.append(own ? prose(entry.text) : prose(entry, entry.text));
        if (own && entry.routing?.names?.length) {
            const label = entry.routing.mode === 'all' ? t('Asked everyone: ') : t('Routed to ');
            body.append(el('p', 'muted small', label + entry.routing.names.join(', ')));
        }
        if (!own && s.data.voice?.enabled && entry.text) body.append(button(t('Read aloud'), () => readAloud(entry.text), 'quiet small'));
        return own ? el('article', 'message user', body) : el('article', 'message', glyph(p), body);
    }
    function retry(task) { return button(t('Retry'), () => action(s.route.screen === 'activity' ? 'activity' : 'conversation', '/api/turns/retry', { taskId: task.id }, result => { if (current()?.isDefault && result.conversationId) s.defaultChat = result.conversationId; })); }
    function readAloud(text) {
        if (!('speechSynthesis' in window)) { s.errors.set('conversation', t('Read aloud is not available in this browser.')); showError('conversation', s.errors.get('conversation')); return; }
        const utterance = new SpeechSynthesisUtterance(text); utterance.rate = Math.min(1, Math.max(0.1, Number(s.data.voice?.rate) || 0.5));
        utterance.voice = speechSynthesis.getVoices().find(voice => voice.name === s.data.voice?.voice) || null;
        speechSynthesis.cancel(); speechSynthesis.speak(utterance);
    }
    function approvalOwner(approval) {
        const chat = s.approvalChats.get(approval.requestId); if (chat) return personForChat(chat);
        for (const live of s.live.values()) if (live.tools.some(tool => tool.callId === approval.callId)) return personForChat(live.conversationId);
        const busy = tasks().filter(task => task.status === 'running');
        return busy.length === 1 ? personForChat(busy[0].conversationId) : null;
    }
    function approvalCard(approval) {
        const owner = approvalOwner(approval);
        const key = 'approval-' + approval.requestId;
        return el('div', 'request-card', el('h3', '', (owner?.name || t('A Marble')) + t(' needs permission')), approvalDecisionBlock(approval, key));
    }
    function suggestionCard(item) {
        const owner = personForChat(item.conversationId); const key = 'suggestion-' + item.id;
        return el('div', 'request-card', el('h3', '', t('Save to ') + (owner?.name || t('Marble')) + t("'s memory?")), prose(item.text),
            el('div', 'actions', button(t('Save'), () => action(key, '/api/memory/' + enc(item.id) + '/accept')), button(t('Dismiss'), () => action(key, '/api/memory/' + enc(item.id) + '/dismiss'))), errorNode(key));
    }
    function requestCards(all = false) {
        const id = conversation(); const fragment = document.createDocumentFragment();
        const inline = new Set();
        for (const entry of s.entries) {
            if (entry.kind !== 'approval') continue;
            for (const key of ['requestId', 'approvalId', 'request', 'callId', 'toolCallId', 'id']) {
                if (entry.payload?.[key]) inline.add(entry.payload[key]);
            }
        }
        for (const approval of approvals()) {
            if (inline.has(approval.requestId) || inline.has(approval.callId)) continue;
            const owner = approvalOwner(approval);
            if (all || (owner && owner.id === current()?.id) || (!owner && !!running())) fragment.append(approvalCard(approval));
        }
        for (const item of suggestions()) if (all || item.conversationId === id) fragment.append(suggestionCard(item));
        return fragment;
    }
    function renderTimeline(shared = false) {
        const previous = document.documentElement.scrollHeight - window.scrollY - window.innerHeight;
        const timeline = el('div', 'timeline');
        if (!shared && (s.missing || s.transcriptError)) {
            const n = el('div', 'empty', el('h2', '', s.missing ? t('This chat no longer exists') : t('Could not load this chat')), el('p', '', s.transcriptError), el('div', 'actions', link(t('Back to Marbles'), '#/marbles', 'button')));
            if (!s.missing) n.append(button(t('Try again'), refresh)); $('main').replaceChildren(n); return;
        }
        const entries = shared ? s.shared : s.entries;
        if (entries.length) timeline.append(el('p', 'day', new Date(entries[0].at).toLocaleDateString([], { month: 'long', day: 'numeric' })));
        entries.forEach((entry, i) => {
            if (!shared && entry.kind === 'assistant') s.live.get(entry.taskId)?.tools.forEach(tool => timeline.append(toolStep(tool)));
            timeline.append(entryNode(entry, shared ? null : current(), `${entry.taskId}-${entry.kind}-${i}`));
        });
        if (!shared) {
            const settled = new Set(entries.filter(e => e.kind === 'assistant').map(e => e.taskId));
            for (const [id, live] of s.live) {
                if (live.conversationId !== conversation() || settled.has(id)) continue;
                if (live.reasoning) timeline.append(disclosure(t('Thought'), prose(live.reasoning), id + '-live'));
                live.tools.forEach(tool => timeline.append(toolStep(tool)));
                if (live.text) timeline.append(entryNode({ kind: 'assistant', text: live.text }, current(), id));
            }
            for (const task of tasks().filter(task => task.conversationId === conversation() && ['failed', 'cancelled', 'interrupted'].includes(task.status))) {
                timeline.append(el('div', 'system-line', task.status === 'cancelled' ? t('Cancelled') : task.status === 'interrupted' ? t('Interrupted') : t("Couldn't finish"), el('div', 'actions', retry(task))));
            }
            timeline.append(requestCards());
        }
        if (!entries.length && !timeline.children.length) {
            timeline.append(el('div', 'empty', shared ? icon('everyone') : glyph(current()), el('h2', '', shared ? t('Everyone') : t('Start a chat')), el('p', '', shared ? t('Your messages and the Marbles’ replies appear here.') : t('Send a message to ') + (current()?.name || t('Marble')) + '.')));
        }
        timeline.append(errorNode('conversation'));
        $('main').replaceChildren(timeline);
        if (previous < 140) requestAnimationFrame(() => window.scrollTo(0, document.documentElement.scrollHeight));
    }
    function renderPeople() {
        const page = el('div', 'page', el('div', 'people-list'));
        for (const p of s.people) {
            const row = link(null, chatRoute(p.id), 'person-row');
            row.append(glyph(p), el('div', 'row-copy', el('strong', '', p.name), el('span', 'muted', personality(p))), el('span', 'status-text', statusText(p)), icon('chevron')); page.firstChild.append(row);
        }
        $('main').replaceChildren(page);
    }
    function composer() {
        const shared = s.route.screen === 'everyone';
        if (shared && (!s.route.id || s.threads.find(thread => thread.id === s.route.id)?.archived)) {
            $('composer-area').replaceChildren(); return;
        }
        if (!(shared || ['chat', 'info'].includes(s.route.screen)) || !current() && !shared || s.missing || s.transcriptError || s.route.screen === 'info' && innerWidth < 1200) { $('composer-area').replaceChildren(); return; }
        const key = shared ? 'everyone-' + s.route.id : 'chat-' + s.route.id;
        if ($('composer-area').dataset.key === key && $('message')) { updateComposer(); return; }
        $('composer-area').dataset.key = key;
        const input = el('textarea'); input.id = 'message'; input.rows = 1; input.value = s.drafts.get(key) || '';
        input.setAttribute('aria-label', shared ? t('Message everyone') : t('Message ') + current().name);
        const hint = el('p', 'compose-hint'); hint.id = 'compose-hint';
        const mentions = el('div', 'mentions'); mentions.id = 'mentions'; mentions.hidden = true; mentions.setAttribute('role', 'listbox');
        let choices = []; let selected = 0; let match = null;
        const choose = p => {
            if (!match) return;
            const before = input.value.slice(0, input.selectionStart); const rest = input.value.slice(input.selectionStart);
            input.value = before.slice(0, match.index) + '@' + p.name + ' ' + rest;
            const cursor = match.index + p.name.length + 2; input.focus(); input.setSelectionRange(cursor, cursor); mentions.hidden = true; changed(false);
        };
        const drawChoices = () => {
            mentions.replaceChildren(); choices.forEach((p, i) => {
                const option = button(p.name, () => choose(p), 'quiet'); option.setAttribute('role', 'option'); option.setAttribute('aria-selected', String(i === selected)); option.id = 'mention-' + i; mentions.append(option);
            }); input.setAttribute('aria-expanded', String(!mentions.hidden)); if (choices.length) input.setAttribute('aria-activedescendant', 'mention-' + selected);
        };
        function changed(complete = true) {
            s.drafts.set(key, input.value); input.style.height = '36px'; input.style.height = Math.min(154, input.scrollHeight) + 'px'; input.style.overflowY = input.scrollHeight > 154 ? 'auto' : 'hidden'; updateComposer();
            if (!shared || !complete) return;
            match = /@[\p{L}\p{N}_-]*$/u.exec(input.value.slice(0, input.selectionStart));
            choices = match ? [...s.people.filter(p => !p.isDefault), { name: 'everyone' }].filter(p => p.name.toLowerCase().startsWith(match[0].slice(1).toLowerCase())) : [];
            selected = 0; mentions.hidden = !choices.length; drawChoices();
        }
        input.addEventListener('input', () => changed());
        input.addEventListener('keydown', event => {
            if (event.isComposing) return;
            if (!mentions.hidden && ['ArrowDown', 'ArrowUp', 'Enter', 'Tab', 'Escape'].includes(event.key)) {
                event.preventDefault(); if (event.key === 'Escape') mentions.hidden = true;
                else if (event.key === 'Enter' || event.key === 'Tab') choose(choices[selected]);
                else { selected = (selected + (event.key === 'ArrowDown' ? 1 : -1) + choices.length) % choices.length; drawChoices(); } return;
            }
            if (event.key === 'Enter' && !event.shiftKey) { event.preventDefault(); send(); }
        });
        const sendButton = button(t('Send'), () => { if (running() && !shared && !input.value.trim()) stop(running()); else send(); }, 'primary'); sendButton.id = 'send';
        $('composer-area').replaceChildren(el('div', 'compose-wrap', mentions, hint, el('div', 'composer', input, sendButton), errorNode('send')));
        if (shared) { input.setAttribute('role', 'combobox'); input.setAttribute('aria-controls', 'mentions'); input.setAttribute('aria-autocomplete', 'list'); }
        updateComposer();
    }
    function updateComposer() {
        if (!$('message')) return;
        const shared = s.route.screen === 'everyone'; const active = !shared && running();
        $('message').placeholder = shared ? t('Message everyone. Use @name to ask one Marble.') : active ? t('Add to the current reply…') : t('Message ') + (current()?.name || t('Marble')) + '…';
        $('compose-hint').textContent = shared && $('message').value.trim() ? L.answerHint($('message').value, s.people) : active ? t('Adds to the current reply.') : '';
        $('compose-hint').hidden = !$('compose-hint').textContent;
        $('send').textContent = active ? $('message').value.trim() ? t('Add') : t('Stop') : t('Send'); $('send').disabled = s.busy;
    }
    function stop(task) { if (task) action('conversation', '/api/tasks/' + enc(task.id) + '/cancel'); }
    async function send() {
        if (s.busy) return;
        const input = $('message'); const text = input?.value.trim(); if (!text) return;
        const shared = s.route.screen === 'everyone'; const active = !shared && running(); const p = current(); const generation = s.generation;
        const path = shared ? '/api/everyone' : active ? '/api/turns/steer' : '/api/turns';
        const body = shared ? { text, ...(s.route.id !== 'history' ? { thread_id: s.route.id } : {}) } : active ? { text, taskId: active.id, conversationId: active.conversationId } : { text, ...(conversation() ? { conversationId: conversation() } : {}), ...(!p.isDefault ? { marbleId: p.id } : {}) };
        const newDefault = !shared && !active && p.isDefault && !conversation();
        const knownChats = new Set(defaultChats().map(chat => chat.id));
        s.busy = true; updateComposer();
        await action('send', path, body, result => {
            s.drafts.delete(shared ? 'everyone-' + s.route.id : 'chat-' + p.id);
            if (generation !== s.generation) return;
            input.value = ''; input.style.height = '36px'; if (!shared && p.isDefault && result.conversationId) s.defaultChat = result.conversationId;
            if (newDefault && !result.conversationId) s.pendingDefault = { knownChats, text };
        });
        s.busy = false; updateComposer();
    }
    function section(title, ...nodes) { return el('section', '', el('h2', '', title), ...nodes); }
    function field(label, value = '', type = 'text') {
        const input = el(type === 'textarea' ? 'textarea' : 'input'); if (type !== 'textarea') input.type = type;
        if (type === 'checkbox') input.checked = !!value; else input.value = value ?? '';
        const wrapper = el('label', 'field' + (type === 'checkbox' ? ' check-field' : ''), el('span', '', label), input); return { node: wrapper, input };
    }
    function selectField(label, options, value) {
        const select = el('select'); for (const [key, title] of options) { const option = el('option', '', title); option.value = key; select.append(option); } select.value = value || options[0]?.[0];
        return { node: el('label', 'field', el('span', '', label), select), input: select };
    }
    function form(key, fields, save) {
        const f = el('form', '', ...fields.map(x => x.node), button(t('Save'), () => f.requestSubmit(), 'primary'), errorNode(key));
        f.dataset.key = key;
        const dirty = () => { f.dataset.dirty = 'true'; };
        f.addEventListener('input', dirty); f.addEventListener('change', dirty);
        f.addEventListener('click', event => { if (event.target.closest('.look-options')) dirty(); });
        f.addEventListener('submit', async event => {
            event.preventDefault(); document.activeElement.blur();
            const submit = f.querySelector('.primary'); submit.disabled = true;
            try { if (await save()) { delete f.dataset.dirty; render(); } } finally { submit.disabled = false; }
        }); return f;
    }
    function personalityField(value = '') {
        const item = field(t('Personality'), value, 'textarea');
        const counter = el('small', 'muted'); item.node.append(counter);
        const update = () => {
            const count = L.characterCount(item.input.value);
            counter.textContent = count + t(' / 2000');
            item.input.setCustomValidity(count > 2000 ? t('A personality is at most 2000 characters.') : '');
        };
        item.input.addEventListener('input', update); update(); return item;
    }
    function lookEditor(p) {
        const draft = { ...p }; const container = el('fieldset', 'look-editor');
        container.append(el('legend', '', t('Look')));
        const preview = el('div', 'look-preview'); const shapes = el('div', 'look-options'); const hues = el('div', 'look-options');
        shapes.setAttribute('aria-label', t('Shape')); hues.setAttribute('aria-label', t('Hue'));
        const redraw = () => {
            preview.replaceChildren(glyph(draft), el('span', '', draft.name || t('Your Marble')));
            shapes.querySelectorAll('button').forEach(b => b.setAttribute('aria-pressed', String(b.dataset.shape === draft.glyph)));
            hues.querySelectorAll('button').forEach(b => b.setAttribute('aria-pressed', String(Number(b.dataset.hue) === draft.hue)));
        };
        for (const shape of s.shapes || ['circle', 'hex', 'shield', 'drop', 'star', 'square']) {
            const b = button(glyph({ ...draft, glyph: shape }), () => { draft.glyph = shape; redraw(); });
            b.dataset.shape = shape; b.setAttribute('aria-label', shape); shapes.append(b);
        }
        for (const hue of [...new Set([...L.hues, Number(draft.hue)])]) {
            const b = button(glyph({ glyph: 'circle', hue }), () => { draft.hue = hue; redraw(); });
            b.dataset.hue = hue; b.setAttribute('aria-label', t('Hue ') + hue); hues.append(b);
        }
        container.append(preview, el('small', 'muted', t('Shape')), shapes, el('small', 'muted', t('Hue')), hues); redraw();
        return { node: container, draft, setName: name => { draft.name = name; redraw(); } };
    }
    function infoPage(p) {
        const key = 'info'; const page = el('div', 'page info-page'); if (!p) return page;
        const name = field(t('Name'), p.name); name.input.required = true; name.input.maxLength = 40;
        const role = field(t('Role'), p.role); const persona = personalityField(p.persona);
        const look = lookEditor(p); name.input.addEventListener('input', () => look.setName(name.input.value));
        const folder = field(t('Workspace folder'), p.workspace); folder.input.placeholder = t('Use the host workspace');
        const fields = p.isDefault ? [persona] : [name, look, role, persona, folder];
        const identity = form(key, fields, () => action(key, '/api/prism/marbles/' + enc(p.id) + '/update', p.isDefault ? { persona: persona.input.value } : { name: name.input.value.trim(), role: role.input.value, persona: persona.input.value, glyph: look.draft.glyph, hue: look.draft.hue, workspace: folder.input.value }));
        identity.classList.add('identity-form'); identity.dataset.form = 'identity';
        if (p.isDefault) page.append(el('div', 'look-preview', glyph(p), el('span', '', p.name)), el('p', 'muted small', t('The default Marble keeps its name and look.')));
        page.append(section(t('About'), identity));
        const memory = section(t('Memory')); const facts = (s.data.memory?.facts || []).filter(fact => !fact.owner || fact.owner === p.id);
        if (!facts.length) memory.append(el('p', 'muted small', t('No memories yet. Add something worth keeping.')));
        for (const fact of facts) {
            const record = el('div', 'record', el('small', 'muted', fact.owner ? t('Only ') + p.name : t('Shared')), prose(fact.text));
            record.dataset.fact = fact.id;
            record.append(el('div', 'actions', button(t('Edit'), () => {
                const text = field(t('Memory'), fact.text, 'textarea');
                const editor = form(key, [text], () => action(key, '/api/memory/' + enc(fact.id) + '/update', { text: text.input.value, kind: fact.kind }));
                editor.append(button(t('Cancel'), () => { delete editor.dataset.dirty; document.activeElement.blur(); render(); }));
                record.replaceChildren(el('small', 'muted', fact.owner ? t('Only ') + p.name : t('Shared')), editor); text.input.focus();
            }), button(t('Forget'), () => action(key, '/api/memory/' + enc(fact.id) + '/forget')))); memory.append(record);
        }
        const fact = field(t('Add a fact'), '', 'textarea'); fact.input.required = true;
        const shared = field(t('Shared with all Marbles'), false, 'checkbox');
        const memoryForm = form('memory-add', [fact, shared], () => action('memory-add', '/api/memory', { text: fact.input.value.trim(), owner: shared.input.checked ? '' : p.id }));
        memoryForm.classList.add('memory-add'); memoryForm.dataset.form = 'memory'; memory.append(memoryForm); page.append(memory);
        const capabilities = section(t('What ') + p.name + t(' can do'), el('p', 'small', t('Workspace: ') + (p.workspace || t('Host workspace'))), el('p', 'small', t('Model: ') + (s.data.model || t('Engine default'))), el('p', 'muted small', t('Per-Marble models are coming')));
        if (s.tools) {
            for (const [title, items] of [[t('Coding tools'), s.tools.core?.observed || []], [t('Workspace tools'), s.tools.governed || []]]) {
                const group = el('details', '', el('summary', '', title + ' · ' + items.length)); const list = el('ul', 'tools-list');
                if (!items.length) list.append(el('li', '', t('No tools observed yet.')));
                for (const tool of items) list.append(el('li', '', tool.description || tool.name));
                group.append(list); capabilities.append(group);
            }
        } else capabilities.append(el('p', 'muted small', s.toolsError || t('Loading tools…')), button(t('Try again'), () => { s.toolsError = ''; refresh(); }));
        page.append(capabilities);
        if (!p.isDefault) page.append(section(t('Remove Marble'), el('p', 'muted small', t('Removing a Marble deletes its chat too.')), button(t('Remove ') + p.name, () => {
            if (confirm(t('Remove ') + p.name + t('? Its chat is deleted too.'))) action('remove', '/api/prism/marbles/' + enc(p.id) + '/remove', {}, () => { location.hash = '#/marbles'; });
        }, 'danger'), errorNode('remove')));
        return page;
    }
    function newPage() {
        const key = 'new'; const page = el('div', 'page new-page');
        const name = field(t('Name')); name.input.required = true; name.input.maxLength = 40; name.input.placeholder = t('For example, Ada');
        const persona = personalityField(); persona.input.placeholder = t('What should this Marble be like?');
        const look = lookEditor({ name: '', glyph: s.shapes?.[0] || 'circle', hue: L.nextHue(s.people) });
        name.input.addEventListener('input', () => look.setName(name.input.value));
        const workspace = field(t('Workspace folder (optional)')); workspace.input.placeholder = t('Use the host workspace');
        const count = s.people.filter(p => !p.isDefault).length;
        if (count >= Math.max(0, (s.limit || 8) - 2)) page.append(el('p', 'muted small', count + t(' of ') + (s.limit || 8) + t(' Marbles')));
        const create = form(key, [name, persona, look, workspace], () => action(key, '/api/prism/marbles', { name: name.input.value.trim(), persona: persona.input.value, glyph: look.draft.glyph, hue: look.draft.hue, workspace: workspace.input.value }, result => { location.hash = chatRoute(result.marble.id) + '/info'; }));
        create.classList.add('identity-form'); create.dataset.form = 'create'; create.querySelector('.primary').textContent = t('Create Marble');
        page.append(create); return page;
    }
    function taskPerson(task) { return person(task.marbleId) || personForChat(task.conversationId); }
    function activityPage() {
        const key = 'activity'; const page = el('div', 'page activity-page', errorNode(key));
        if (s.data.control.paused) page.append(el('div', 'paused-banner', el('p', '', t('New messages are paused. Resume when you are ready.')), button(t('Resume'), () => action(key, '/api/control/resume'))));
        const attention = section(t('Needs you'), requestCards(true)); if (!approvals().length && !suggestions().length) attention.append(el('p', 'muted', t('Nothing needs you right now. New requests will appear here.'))); page.append(attention);
        const runningNow = section(t('Running now'));
        const runningHeading = el('div', 'section-heading', runningNow.firstElementChild, el('div', 'actions', ...(!s.data.control.paused ? [button(t('Pause new messages'), () => action(key, '/api/control/pause'))] : []), button(t('Stop everything'), () => { if (confirm(t('Stop everything? Running turns stop and queued messages are cancelled.'))) action(key, '/api/control/stop'); }, 'danger')));
        runningNow.append(runningHeading);
        const active = tasks().filter(task => ['running', 'queued'].includes(task.status));
        if (!active.length && !s.data.control.queue?.length) runningNow.append(el('p', 'muted', t('No turns are running. Send a message to a Marble to start.')));
        for (const task of active) runningNow.append(el('div', 'record', el('strong', '', (taskPerson(task)?.name || t('Marble')) + ' · ' + (task.status === 'queued' ? t('Queued') : t('Working'))), el('p', '', task.prompt), button(task.status === 'queued' ? t('Cancel') : t('Stop'), () => action(key, '/api/tasks/' + enc(task.id) + '/cancel'))));
        for (const item of s.data.control.queue || []) if (!active.some(task => task.id === item.id)) runningNow.append(el('div', 'record', el('strong', '', (person(item.marbleId)?.name || personForChat(item.conversationId)?.name || t('Marble')) + t(s.data.control.paused ? ' · Waiting for resume' : ' · Queued')), el('p', '', item.text), button(t('Cancel'), () => action(key, '/api/tasks/' + enc(item.id) + '/cancel')))); page.append(runningNow);
        const scheduled = section(t('Scheduled'));
        if (!s.data.routines?.routines?.length) scheduled.append(el('p', 'muted', t('No routines yet. Choose Add routine to schedule a message.')));
        for (const item of s.data.routines?.routines || []) {
            scheduled.append(el('div', 'record routine', el('h3', '', item.title || item.prompt), el('p', '', item.prompt), el('p', 'small muted', L.scheduleLabel(item.schedule)), el('p', 'small muted', item.enabled ? t('Next run: ') + L.relativeRun(item.nextRunAt) : t('Paused. Resume to schedule the next run.')), ...(item.missedRuns > 0 ? [el('p', 'small muted', t('Missed runs: ') + item.missedRuns)] : []), el('div', 'actions', ...[[t('Run now'), 'run'], [item.enabled ? t('Pause') : t('Resume'), item.enabled ? 'disable' : 'enable'], [t('Remove'), 'remove']].map(([label, suffix]) => button(label, () => action(key, '/api/routines/' + enc(item.id) + '/' + suffix))), button(item.catchUp ? t('Turn catch-up off') : t('Turn catch-up on'), () => action(key, '/api/routines/' + enc(item.id) + '/catch-up', { enabled: !item.catchUp })))));
        }
        const title = field(t('Title')); const prompt = field(t('Prompt'), '', 'textarea'); prompt.input.required = true;
        const schedule = selectField(t('Schedule'), [['every:1h', t('Every hour')], ['every:1d', t('Every 24 hours')], ['daily:09:00', t('Daily at 9:00')], ['custom', t('Custom')]], 'every:1h');
        const custom = field(t('Custom schedule'), 'every:2h'); custom.node.hidden = true;
        schedule.input.addEventListener('change', () => { custom.node.hidden = schedule.input.value !== 'custom'; custom.input.required = !custom.node.hidden; });
        const add = form('routine-add', [title, prompt, schedule, custom], () => action('routine-add', '/api/routines', { title: title.input.value, prompt: prompt.input.value, schedule: schedule.input.value === 'custom' ? custom.input.value : schedule.input.value }, () => { s.addRoutineOpen = false; }));
        add.dataset.form = 'routine'; add.querySelector('.primary').textContent = t('Add routine');
        const toggle = button(t('Add routine'), () => { s.addRoutineOpen = !s.addRoutineOpen; render(); if (s.addRoutineOpen) $('main').querySelector('[data-form="routine"] input')?.focus(); });
        toggle.setAttribute('aria-expanded', String(!!s.addRoutineOpen)); toggle.setAttribute('aria-controls', 'routine-editor'); scheduled.append(toggle);
        if (s.addRoutineOpen) {
            add.append(button(t('Cancel'), () => { s.addRoutineOpen = false; render(); }));
            scheduled.append(el('div', 'routine-editor', el('p', 'small muted', t('Custom: every:15m, every:2h, every:1d or daily:09:30. Times use the saved timezone; intervals are at least one minute.')), add)); scheduled.lastElementChild.id = 'routine-editor';
        }
        scheduled.append(button(t('Use this device’s timezone'), () => action(key, '/api/routines/offset', { offsetMinutes: -new Date().getTimezoneOffset() })));
        scheduled.append(el('p', 'small muted', t('Schedule UTC offset (minutes): ') + (s.data.routines.offsetMinutes || 0)));
        const quiet = quietFields(s.data.routines.quietHours || {});
        scheduled.append(disclosure(t('Quiet hours for scheduled messages'), form('routine-quiet', quiet.fields, () => action('routine-quiet', '/api/routines/quiet', quiet.read())), 'routine-quiet')); page.append(scheduled);
        const recent = section(t('Recent'));
        if (!L.recentTasks(tasks()).length) recent.append(el('p', 'muted', t('No finished turns yet. Your recent work will appear here.')));
        for (const task of L.recentTasks(tasks())) recent.append(el('div', 'record', el('strong', '', taskPerson(task)?.name || t('Marble')), el('p', '', task.prompt), el('p', 'small muted', task.status), el('div', 'actions', button(t('Open chat'), () => { const p = taskPerson(task); if (p?.isDefault) s.defaultChat = task.conversationId; location.hash = chatRoute(p?.id || 'marble'); }), ...(['failed', 'cancelled', 'interrupted'].includes(task.status) ? [retry(task)] : []))));
        page.append(recent); return page;
    }
    function quietFields(value) {
        const enabled = field(t('Quiet hours enabled'), value.enabled, 'checkbox');
        const start = field(t('Start time'), L.minuteTime(value.startMinute ?? 1320), 'time');
        const end = field(t('End time'), L.minuteTime(value.endMinute ?? 420), 'time');
        const offset = field(t('UTC offset (minutes)'), value.offsetMinutes ?? 0, 'number'); offset.input.min = -840; offset.input.max = 840;
        start.input.required = true; end.input.required = true; offset.input.required = true;
        return { fields: [enabled, start, end, offset], read: () => ({ enabled: enabled.input.checked, startMinute: L.timeMinute(start.input.value), endMinute: L.timeMinute(end.input.value), offsetMinutes: Number(offset.input.value) }) };
    }
    function settingsPage() {
        const key = 'settings'; const page = el('div', 'page settings-page', errorNode(key));
        const connectionValues = [[t('Host version'), s.health.version || t('Not available yet')], [t('Stream'), s.status.stream ? t('Open') : t('Reconnecting…')], [t('Engine'), s.health.runtime?.health === 'ok' ? t('Healthy') : s.health.runtime?.health ? t('Stopped') : t('Waiting for the host')], [t('Uptime'), Math.floor((s.data.presence?.uptimeSeconds || 0) / 60) + t(' minutes')]];
        const connectionSection = section(t('Connection'), el('dl', 'connection-values', ...connectionValues.map(([label, value]) => el('div', 'connection-row', el('dt', '', label), el('dd', '', value)))), el('p', 'error', s.health.runtime?.lastError || s.health.lastPersistError || ''));
        if (s.health.authRequired) connectionSection.append(button(t('Sign out'), async () => { await action(key, '/api/logout'); $('unlock').showModal(); s.stream?.close(); })); page.append(connectionSection);
        const posture = el('fieldset', 'posture-list', el('legend', 'visually-hidden', t('Permissions posture')));
        for (const [value, title, description] of [
            ['observe', t('Read only'), t('Read the workspace. No changes or approval prompts.')],
            ['workspace', t('Work in the workspace'), t('Ask before governed calls, unless a grant applies.')],
            ['unattended', t('Work unattended'), t('Approve governed calls without asking.')],
        ]) {
            const input = el('input'); input.type = 'radio'; input.name = 'posture'; input.value = value; input.id = 'posture-' + value;
            input.checked = value === (s.pendingProfile || s.data.control.profile); input.disabled = !!s.permissionSaving;
            input.addEventListener('change', async () => {
                if (!input.checked || s.permissionSaving) return;
                s.permissionSaving = true; s.pendingProfile = value; s.permissionNotice = ''; s.errors.delete('permissions'); render();
                const saved = await action('permissions', '/api/control/profile', { profile: value }, () => { s.data.control.profile = value; });
                s.permissionSaving = false; s.pendingProfile = null; s.permissionNotice = saved ? t('Saved') : ''; render();
                if (s.route.screen === 'settings' && document.activeElement === document.body) $('posture-' + (s.data.control.profile || value))?.focus({ preventScroll: true });
            });
            posture.append(el('label', 'posture-choice', input, el('span', '', el('strong', '', title), el('span', 'posture-description', description))));
        }
        const confirmation = el('p', 'small muted', s.permissionSaving ? t('Saving…') : s.permissionNotice || ''); confirmation.setAttribute('role', 'status');
        const permissions = section(t('Permissions'), posture, confirmation, errorNode('permissions'), el('p', 'small muted', t('Denied paths always apply. Engine-native tools run outside these approvals.')), el('h3', '', t('Standing grants')));
        if (!s.data.control.grants?.length) permissions.append(el('p', 'muted small', t('No standing grants. Choose “Always allow here” on a request to add one.')));
        for (const grant of s.data.control.grants || []) permissions.append(el('div', 'record', el('p', '', grant.tool + ' · ' + (grant.pathPrefix || t('Workspace'))), button(t('Revoke'), () => action(key, '/api/control/grants/' + enc(grant.id) + '/revoke'))));
        const denied = s.data.control.deniedPaths || []; permissions.append(el('h3', '', t('Denied paths')), el('p', 'muted small', denied.length ? denied.join(', ') : t('No denied paths are configured. Review permissions before starting work.')));
        const historyBody = el('div'); for (const decision of (s.data.control.ledger || []).slice(-30).reverse()) historyBody.append(el('p', 'small muted', [decision.at ? new Date(decision.at).toLocaleString() : '', decision.tool, decision.path, decision.decision, decision.reason].filter(Boolean).join(' · ')));
        if (!historyBody.childNodes.length) historyBody.append(el('p', 'muted small', t('No decisions recorded yet. Governed requests will appear here.')));
        permissions.append(disclosure(t('Decision history'), historyBody, 'decisions')); page.append(permissions);
        const model = field(t('Model for new chats'), s.data.model); model.input.placeholder = t('Engine default'); page.append(section(t('Model'), el('p', 'muted small', t('Applies to new chats. Leave empty to use the engine default.')), form('model', [model], () => action('model', '/api/model', { model: model.input.value }))));
        const notify = s.data.notifications || {}; const webhook = field(t('Webhook URL'), notify.webhookUrl, 'url'); const token = field(t('Webhook token'), '', 'password');
        token.input.placeholder = notify.webhookTokenSet ? t('Saved token kept if blank') : t('Optional bearer token');
        const clearToken = field(t('Remove saved webhook token'), false, 'checkbox');
        const eventLabels = { approval: t('Approval requests'), settled: t('Finished turns'), failed: t('Failures'), routine: t('Routine updates'), memory: t('Memory suggestions') };
        const eventFields = (notify.availableEvents || Object.keys(eventLabels)).map(event => ({ event, ...field(eventLabels[event] || event, (notify.events || []).includes(event), 'checkbox') }));
        const quiet = quietFields(notify.quietHours || {});
        const reAlert = field(t('Re-alert after (seconds; 0 turns it off)'), notify.reAlertSeconds ?? 300, 'number'); reAlert.input.min = 0; reAlert.input.max = 86400;
        const apns = notify.apns || {}; const keyFile = field(t('Apple push key file'), apns.keyFile); const team = field(t('Apple team ID'), apns.teamId); const keyId = field(t('Apple key ID'), apns.keyId); const topic = field(t('Apple topic'), apns.topic);
        const environment = selectField(t('Apple push environment'), [['sandbox', t('Sandbox')], ['production', t('Production')]], apns.environment || 'production');
        const retries = field(t('Delivery retries (0–5)'), notify.retries ?? 2, 'number'); retries.input.min = 0; retries.input.max = 5;
        const dedupe = field(t('Suppress duplicates for (seconds)'), notify.dedupeSeconds ?? 120, 'number'); dedupe.input.min = 0; dedupe.input.max = 86400;
        const advanced = disclosure(t('Apple push and delivery options'), el('div', '', ...[keyFile, team, keyId, topic, environment, retries, dedupe].map(f => f.node)), 'push-options');
        const notificationForm = form('notifications', [webhook, token, ...(notify.webhookTokenSet ? [clearToken] : []), ...eventFields, ...quiet.fields, reAlert, { node: advanced }], () => action('notifications', '/api/notifications', { ...L.notificationWebhookReplacement(notify.webhookUrl, webhook.input.value), ...(clearToken.input.checked || token.input.value ? { webhookToken: clearToken.input.checked ? '' : token.input.value } : {}), events: eventFields.filter(f => f.input.checked).map(f => f.event), quietHours: quiet.read(), reAlertSeconds: Number(reAlert.input.value), retries: Number(retries.input.value), dedupeSeconds: Number(dedupe.input.value), apns: keyFile.input.value ? { keyFile: keyFile.input.value, teamId: team.input.value, keyId: keyId.input.value, topic: topic.input.value, environment: environment.input.value } : null }));
        notificationForm.dataset.form = 'notifications';
        const notificationSection = section(t('Notifications'), el('p', 'muted small', t('Save a webhook URL or configure Apple push to receive updates. Saved webhook URLs are write-only: the shown address is only a masked reminder, so enter a replacement to change it or clear the field to remove it. Approvals and failures ignore quiet hours. Tests use saved settings.')), notificationForm);
        const reports = el('div', 'notification-reports'); reports.dataset.notificationReports = ''; reports.setAttribute('role', 'status');
        const showReports = () => { reports.replaceChildren(); if (!s.notificationTest) return; const lines = L.deliveryLines(s.notificationTest); for (const line of lines) reports.append(el('p', line.ok ? 'small' : 'small error', line.text)); if (!lines.length) reports.append(el('p', 'muted small', t('No channels are configured. Save a webhook URL or Apple push settings, then test again.'))); };
        showReports();
        notificationSection.append(button(t('Test notifications'), async () => {
            try { s.notificationTest = await api('/api/notifications/test', {}); render(); } catch (error) { showError('notifications', humanError(error)); }
        }));
        notificationSection.append(reports, button(t('Recent deliveries'), async () => { try { const report = await api('/api/notifications'); s.deliveries = report.recent || []; render(); } catch (error) { showError('notifications', humanError(error)); } }));
        const deliveryRows = () => s.deliveries?.length ? s.deliveries.slice(-20).reverse().map(item => el('p', 'small muted', [item.channel, item.ok ? t('Delivered') : t('Not delivered'), item.detail || item.error].filter(Boolean).join(' · '))) : [el('p', 'muted small', s.deliveries ? t('No deliveries recorded yet. Send a test notification to check your channels.') : t('No deliveries loaded. Choose Recent deliveries to check saved results.'))];
        const deliveries = el('div', '', ...deliveryRows()); notificationSection.append(deliveries, el('h3', '', t('Devices')));
        if (!s.data.devices?.length) notificationSection.append(el('p', 'muted small', t('No devices registered. Connect the iOS app to receive push notifications.')));
        for (const device of s.data.devices || []) notificationSection.append(el('div', 'record', el('p', 'small muted', device.platform + ' · ' + device.tokenPrefix), button(t('Remove device'), () => action(key, '/api/devices/' + enc(device.tokenPrefix) + '/remove')))); page.append(notificationSection);
        const voice = field(t('Read replies aloud'), s.data.voice?.enabled, 'checkbox');
        const rate = field(t('Speaking rate (0.1–1)'), s.data.voice?.rate ?? 0.5, 'number'); rate.input.min = 0.1; rate.input.max = 1; rate.input.step = 0.05;
        const voiceName = field(t('Voice name (optional)'), s.data.voice?.voice); page.append(section(t('Voice'), el('p', 'muted small', t('Speech stays on this device. Available voices depend on your browser.')), form('voice', [voice, rate, voiceName], () => action('voice', '/api/voice', { enabled: voice.input.checked, rate: Number(rate.input.value), voice: voiceName.input.value }))));
        const exportSection = section(t('Export'), el('p', 'muted small', t('Download a JSON copy of chats, memory, routines and settings.')), link(t('Export everything'), '/api/export', 'button'), button(t('Show workspace map'), async () => { try { s.workspaceMap = await api('/api/crates'); render(); } catch (error) { showError(key, humanError(error)); } }));
        if (s.workspaceMap) exportSection.append(disclosure(t('Workspace map'), prose(JSON.stringify(s.workspaceMap, null, 2)), 'workspace-map')); page.append(exportSection);
        page.append(section(t('Everyone'), button(t('Clear Everyone'), () => { if (confirm(t('Clear Everyone? Individual chats are kept.'))) action(key, '/api/everyone/clear'); }, 'danger'))); return page;
    }
    function replacePage(page) {
        const focused = document.activeElement; const start = focused.selectionStart; const end = focused.selectionEnd;
        for (const old of $('main').querySelectorAll('form[data-key]')) if (old.dataset.dirty || old.contains(focused)) {
            const replacement = [...page.querySelectorAll('form[data-key]')].find(form => form.dataset.key === old.dataset.key);
            if (replacement) replacement.replaceWith(old);
        }
        $('main').replaceChildren(page);
        if (page.contains(focused)) { focused.focus({ preventScroll: true }); if (typeof start === 'number') focused.setSelectionRange(start, end); }
    }
    function render() {
        renderRail();
        if (!$('topbar').querySelector('input:focus') && !$('topbar').querySelector('details[open]')) header();
        const info = s.route.screen === 'info'; const wideInfo = info && innerWidth >= 1200; const sheetInfo = info && innerWidth >= 900 && innerWidth < 1200;
        document.body.classList.toggle('info-layout', wideInfo); document.body.classList.toggle('info-sheet', sheetInfo); $('info-panel').hidden = !(wideInfo || sheetInfo);
        const editing = $('main').querySelector('form[data-dirty="true"]') || $('main').contains(document.activeElement) && document.activeElement.closest('form');
        if (!editing || ['activity', 'settings'].includes(s.route.screen)) {
            if (s.route.screen === 'everyone' && !s.route.id) renderEveryoneLobby();
            else if (s.route.screen === 'everyone') renderTimeline(true);
            else if (s.route.screen === 'chat' || wideInfo || sheetInfo) { if (current()) renderTimeline(); else $('main').replaceChildren(el('div', 'empty', t('This Marble no longer exists'), link(t('Back to Marbles'), '#/marbles', 'button'))); }
            else if (s.route.screen === 'marbles') renderPeople();
            else if (info) $('main').replaceChildren(infoPage(current()));
            else if (s.route.screen === 'new') $('main').replaceChildren(newPage());
            else if (s.route.screen === 'activity') replacePage(activityPage());
            else if (s.route.screen === 'settings') replacePage(settingsPage());
            else $('main').replaceChildren(el('div', 'empty', t('Page not found')));
        }
        if ((wideInfo || sheetInfo) && ($('info-panel').dataset.marbleId !== s.route.id || !$('info-panel').contains(document.activeElement) && !$('info-panel').querySelector('form[data-dirty="true"]'))) {
            const close = link(icon('close'), chatRoute(s.route.id), 'button info-close'); close.setAttribute('aria-label', t('Close info'));
            $('info-panel').replaceChildren(...(wideInfo ? [close] : []), infoPage(current()));
            $('info-panel').dataset.marbleId = s.route.id;
        }
        composer();
    }
    async function refresh() {
        const generation = s.generation; const request = ++s.refreshId;
        try {
            const sharedPath = s.route.screen === 'everyone' && s.route.id && s.route.id !== 'history'
                ? '/api/threads/' + enc(s.route.id) : '/api/everyone?main=1';
            const [data, people, shared, threads, humanInputs] = await Promise.all([
                api('/api/state?lean=1'), api('/api/prism'),
                api(sharedPath).catch(error => { if (error.status === 404) return {}; throw error; }),
                api('/api/threads?conversation_id=everyone'), api('/api/human-input').catch(() => null),
                api('/healthz')
            ]);
            if (generation !== s.generation || request !== s.refreshId) return;
            s.data = data; s.people = people.marbles || []; s.limit = people.limit; s.shapes = people.glyphs; s.shared = shared.entries || []; s.threads = threads.threads || [];
            if (humanInputs) s.humanInputs = humanInputs.requests || [];
            s.loaded = true;
            if (s.route.screen === 'info' && !s.tools) {
                try { s.tools = await api('/api/tools'); } catch (error) { s.toolsError = humanError(error); }
                if (generation !== s.generation || request !== s.refreshId) return;
            }
            if (s.pendingDefault) {
                const task = tasks().find(task => task.prompt === s.pendingDefault.text && task.conversationId && !s.pendingDefault.knownChats.has(task.conversationId));
                if (task) { s.defaultChat = task.conversationId; s.pendingDefault = null; }
            }
            if (s.defaultChat === undefined) s.defaultChat = defaultChats()[0]?.id || null;
            if (s.live.size > 128) s.live.delete(s.live.keys().next().value);
            if (['chat', 'info'].includes(s.route.screen) && conversation()) {
                const id = conversation();
                try {
                    const page = await api('/api/transcript?conversationId=' + enc(id));
                    if (generation !== s.generation || request !== s.refreshId || id !== conversation()) return;
                    const prior = new Set(s.entries.filter(entry => entry.kind === 'assistant').map(entry => entry.taskId));
                    if (s.entries.length && s.data.voice?.enabled) {
                        const newest = (page.entries || []).filter(entry => entry.kind === 'assistant' && !prior.has(entry.taskId)).at(-1);
                        if (newest) readAloud(newest.text);
                    }
                    s.entries = page.entries || []; s.missing = false; s.transcriptError = '';
                } catch (error) {
                    if (generation !== s.generation || request !== s.refreshId || id !== conversation()) return;
                    s.missing = error.status === 404; s.transcriptError = s.missing ? '' : humanError(error);
                    if (s.missing) { s.data.conversations = s.data.conversations.filter(chat => chat.id !== id); }
                }
            }
            render();
        } catch (error) { if (generation !== s.generation) return; if (error.status !== 401) { s.errors.set('conversation', humanError(error)); render(); } }
    }
    let refreshTimer;
    const refreshSoon = () => { clearTimeout(refreshTimer); refreshTimer = setTimeout(refresh, 90); };
    let frame;
    const drawSoon = () => { if (!frame) frame = requestAnimationFrame(() => { frame = 0; render(); }); };
    function onEvent(event) {
        let payload; try { payload = JSON.parse(event.data); } catch (_) { return; }
        if (event.type === 'hello') {
            if (Number.isSafeInteger(payload.cursor) && payload.cursor >= 0 && payload.cursor < s.sequence) {
                s.sequence = 0; s.live.clear(); s.approvalChats.clear(); refreshSoon();
            }
            return;
        }
        const sequence = Number(payload.sequence || event.lastEventId);
        if (sequence && sequence <= s.sequence) return;
        s.sequence = Math.max(s.sequence, sequence || 0);
        const kind = payload.kind || event.type; const data = payload.data || {}; const taskId = payload.taskId;
        if (['approval', 'approval_pending'].includes(kind) && data.requestId && payload.conversationId) s.approvalChats.set(data.requestId, payload.conversationId);
        if (kind === 'approval_resolved') s.approvalChats.delete(data.requestId);
        if (taskId && ['text', 'text_reset', 'reasoning', 'tool', 'tool_start', 'tool_end', 'tool_progress', 'tool_cancel'].includes(kind)) {
            const live = s.live.get(taskId) || { conversationId: payload.conversationId, text: '', reasoning: '', tools: [] };
            if (kind === 'text_reset') live.text = '';
            else if (kind === 'text' || kind === 'reasoning') live[kind] += L.messagePart(data, data.text || data.delta);
            else {
                const id = data.callId || data.call_id;
                const existing = live.tools.find(tool => id && tool.callId === id);
                const tool = { ...existing, ...data, text: String(data.text || existing?.text || '').slice(0, 4000), callId: id }; if (existing) Object.assign(existing, tool); else live.tools.push(tool);
            }
            s.live.set(taskId, live); drawSoon();
        } else if (kind === 'steer_rejected' || kind === 'error') {
            if (payload.conversationId === conversation()) { s.errors.set('conversation', humanError({ message: data.reason || data.message || t('Could not complete the request') })); drawSoon(); } refreshSoon();
        } else refreshSoon();
    }
    function connect() {
        s.stream?.close(); const stream = new EventSource('/api/events?since=' + s.sequence); s.stream = stream;
        stream.addEventListener('open', () => { s.status = L.reduceStatus(s.status, { type: 'open' }); renderStatus(); });
        stream.addEventListener('error', event => {
            if (event.data) return;
            s.status = L.reduceStatus(s.status, { type: 'close' }); renderStatus();
            if (stream.readyState === EventSource.CLOSED && !$('unlock').open) setTimeout(connect, 2000);
        });
        events.forEach(kind => stream.addEventListener(kind, onEvent));
    }
    window.addEventListener('hashchange', () => {
        s.route = L.route(location.hash); s.generation++; s.entries = []; s.missing = false; s.transcriptError = ''; s.errors.delete('conversation');
        s.addRoutineOpen = false;
        $('main').replaceChildren(); $('composer-area').replaceChildren(); render(); refresh(); window.scrollTo(0, 0); $('main').focus();
    });
    window.addEventListener('resize', () => { if (s.route.screen === 'info') render(); });
    $('unlock').addEventListener('cancel', event => event.preventDefault());
    $('unlock-form').addEventListener('submit', async event => {
        event.preventDefault(); $('unlock-error').textContent = '';
        try { await api('/api/login', { token: $('token').value }); $('token').value = ''; $('unlock').close(); connect(); await refresh(); }
        catch (error) { $('unlock-error').textContent = humanError(error); }
    });
    if (!location.hash) history.replaceState(null, '', '#/everyone');
    render(); refresh(); connect(); setInterval(refresh, 5000);
})();
