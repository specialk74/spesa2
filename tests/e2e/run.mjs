#!/usr/bin/env node
// End-to-end tests of the interface: the real server and the real WASM in a
// headless Chrome, with the touch screen of a phone, on a test database (no real
// data). Run by the CI after the build, and by hand:
//
//   cargo leptos build --release
//   node tests/e2e/run.mjs [--server target/release/spesa] [--site target/site]
//
// Chrome: $CHROME, otherwise the usual places (google-chrome, chromium, macOS app).
// Node 22.13+ (built-in WebSocket and node:sqlite), no npm packages.
//
// Each test starts from the same database (fixture below) and a fresh page.

import { spawn, execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createServer } from 'node:net';
import { DatabaseSync } from 'node:sqlite';

// ---------------------------------------------------------------------------
// Arguments, tools

const arg = (name, def) => {
    const i = process.argv.indexOf(name);
    return i > 0 ? process.argv[i + 1] : def;
};
const SERVER = arg('--server', 'target/release/spesa');
const SITE = arg('--site', 'target/site');
const ONLY = arg('--only', ''); // run only the tests whose name contains this

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function findChrome() {
    const candidates = [
        process.env.CHROME,
        '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
        'google-chrome', 'google-chrome-stable', 'chromium', 'chromium-browser',
    ].filter(Boolean);
    for (const c of candidates) {
        if (c.startsWith('/')) { if (existsSync(c)) return c; continue; }
        try { return execFileSync('which', [c]).toString().trim(); } catch { /* next */ }
    }
    throw new Error('Chrome not found: set $CHROME');
}

const freePort = () => new Promise((resolve) => {
    const s = createServer();
    s.listen(0, '127.0.0.1', () => { const { port } = s.address(); s.close(() => resolve(port)); });
});

async function waitFor(what, fn, timeout = 5000, every = 50) {
    const end = Date.now() + timeout;
    let last;
    while (Date.now() < end) {
        try { last = await fn(); if (last) return last; } catch (e) { last = e; }
        await sleep(every);
    }
    throw new Error(`timeout (${timeout} ms) waiting for: ${what} (last: ${last})`);
}

// ---------------------------------------------------------------------------
// Test database

const DAY = 86400;
const NOW = Math.floor(Date.now() / 1000);

// On the list: four products in three areas (Detersivi | Pane | Verdure), given by
// the server from the old numbers.
// In the catalog: three bought often, and "Caffè", bought every week and last
// bought 9 days ago, so it is in "Da ricomprare".
const PRODUCTS = [
    [1, 'Ammorbidente', 33, 10, 1],
    [2, 'Pane', 35, 20, 1],
    [3, 'Spinaci', 61, 15, 1],
    [4, 'Pomodorini', 63, 12, 1],
    [5, 'Latte', 52, 30, 0],
    [6, 'Mozzarella', 66, 25, 0],
    [7, 'Uova', 51, 8, 0],
    [8, 'Caffè', 46, 5, 0],
];

// The server may still be writing after the previous test (slow CI machines): wait
// for its lock like the server does (busy_timeout), instead of failing at once.
const openDb = (file) => new DatabaseSync(file, { timeout: 10000 });

function resetDb(file) {
    const db = openDb(file);
    db.exec(`
        CREATE TABLE IF NOT EXISTS spesa (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT UNIQUE NOT NULL,
            quantity INT NOT NULL, category INT NOT NULL, count INT NOT NULL, toTake BOOLEAN NOT NULL);
        CREATE TABLE IF NOT EXISTS history (id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT UNIQUE,
            spesa_id INTEGER NOT NULL, taken_at INTEGER);
        CREATE TABLE IF NOT EXISTS postponed (spesa_id INTEGER PRIMARY KEY, until INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS on_hold (spesa_id INTEGER PRIMARY KEY, since INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS shopping_sessions (id INTEGER PRIMARY KEY AUTOINCREMENT, closed_at INTEGER NOT NULL);
        DELETE FROM spesa; DELETE FROM history; DELETE FROM postponed; DELETE FROM on_hold;
        DELETE FROM shopping_sessions;`);
    // areas and shops: made by the server at startup, back to the initial ones here
    if (db.prepare("SELECT 1 FROM sqlite_master WHERE name='areas'").get())
        db.exec('DELETE FROM shops; DELETE FROM shop_areas; DELETE FROM areas WHERE category IS NULL;');
    const add = db.prepare('INSERT INTO spesa (id, name, quantity, category, count, toTake) VALUES (?, ?, 0, ?, ?, ?)');
    for (const p of PRODUCTS) add.run(...p);
    const buy = db.prepare('INSERT INTO history (spesa_id, taken_at) VALUES (?, ?)');
    for (const weeksAgo of [5, 4, 3, 2]) buy.run(8, NOW - 9 * DAY - weeksAgo * 7 * DAY);
    buy.run(8, NOW - 9 * DAY);
    db.close();
}

function query(file, sql, ...params) {
    const db = openDb(file);
    try { return db.prepare(sql).all(...params); } finally { db.close(); }
}
const one = (file, sql, ...params) => Object.values(query(file, sql, ...params)[0] ?? {})[0];

// ---------------------------------------------------------------------------
// Chrome DevTools Protocol

class Page {
    constructor(ws) {
        this.ws = ws; this.id = 0; this.pending = new Map(); this.problems = [];
        ws.onmessage = (e) => {
            const m = JSON.parse(e.data);
            if (m.id && this.pending.has(m.id)) { this.pending.get(m.id)(m); this.pending.delete(m.id); }
            else if (m.method === 'Runtime.consoleAPICalled' && ['warning', 'error'].includes(m.params.type))
                this.problems.push(m.params.args.map((a) => a.value ?? a.description).join(' ').slice(0, 300));
            else if (m.method === 'Runtime.exceptionThrown')
                this.problems.push('exception: ' + (m.params.exceptionDetails.exception?.description ?? '').slice(0, 300));
        };
    }
    send(method, params = {}) {
        return new Promise((resolve, reject) => {
            const id = ++this.id;
            this.pending.set(id, (m) => (m.error ? reject(new Error(`${method}: ${m.error.message}`)) : resolve(m.result)));
            this.ws.send(JSON.stringify({ id, method, params }));
        });
    }
    async eval(expression) {
        const r = await this.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
        if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? 'eval failed');
        return r.result.value;
    }
    async open(url) {
        await this.send('Page.navigate', { url });
        // hydrated: the WASM has taken the page over (the navbar link works in the browser)
        await waitFor('page loaded and hydrated', () => this.eval(
            `document.readyState === 'complete' && !!document.querySelector('.navbar-brand') &&
             !!document.querySelector('form.row-item')`), 10000);
        await sleep(400);
    }
    /** Center of the row button whose text contains `text` (list or catalog, not "Tolti di recente"). */
    async rowCenter(text) {
        const r = await this.eval(`(() => {
            const b = [...document.querySelectorAll('form.row-item:not(.removed) .row-btn')]
                .find((b) => b.offsetHeight > 0 && b.textContent.includes(${JSON.stringify(text)}));
            if (!b) return null;
            const r = b.getBoundingClientRect();
            return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
        })()`);
        if (!r) throw new Error(`row "${text}" not found`);
        return r;
    }
    async touch(point, holdMs = 50, moveTo = null) {
        await this.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [point] });
        if (moveTo) { await sleep(40); await this.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [moveTo] }); }
        await sleep(holdMs);
        await this.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    }
    async tap(text) { await this.touch(await this.rowCenter(text)); }
    /** Finger down on the row, moved by (dx, dy) in small steps, then up. */
    async drag(text, dx, dy = 0) {
        const c = await this.rowCenter(text);
        await this.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [c] });
        for (let i = 1; i <= 8; i++) {
            await sleep(16);
            await this.send('Input.dispatchTouchEvent', { type: 'touchMove',
                touchPoints: [{ x: c.x + (dx * i) / 8, y: c.y + (dy * i) / 8 }] });
        }
        await sleep(30);
        await this.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    }
    async longPress(text) {
        await this.touch(await this.rowCenter(text), 750);
        await waitFor('rename field', () => this.eval(`!!document.querySelector('.name-edit')`));
    }
    async key(key, code = key) {
        const vk = { Enter: 13, Escape: 27 }[key] ?? 0;
        await this.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, windowsVirtualKeyCode: vk });
        await this.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk });
    }
    notice() { return this.eval(`document.querySelector('.undo-notice .undo-text')?.textContent ?? ''`); }
    rowVisible(text) {
        return this.eval(`[...document.querySelectorAll('form.row-item:not(.removed)')].some((r) =>
            r.offsetHeight > 0 && getComputedStyle(r).opacity === '1' && r.textContent.includes(${JSON.stringify(text)}))`);
    }
    rowTop(text) {
        return this.eval(`(() => { const r = [...document.querySelectorAll('form.row-item:not(.removed)')]
            .find((r) => r.textContent.includes(${JSON.stringify(text)}));
            return r ? Math.round(r.getBoundingClientRect().top) : null; })()`);
    }
}

// ---------------------------------------------------------------------------
// The tests: each gets the page (on a fresh database) and the database file

function assert(ok, message) { if (!ok) throw new Error(message); }

const TESTS = {
    async 'lista: tocco, avviso e Annulla'(page, db) {
        const history = one(db, 'SELECT COUNT(*) FROM history');
        await page.tap('Ammorbidente');
        await waitFor('notice "Preso: Ammorbidente"', async () => (await page.notice()) === 'Preso: Ammorbidente');
        await waitFor('taken in the database', () => one(db, 'SELECT toTake FROM spesa WHERE id=1') === 0);
        await page.eval(`document.querySelector('.undo-btn').click()`);
        await waitFor('back on the list', () => one(db, 'SELECT toTake FROM spesa WHERE id=1') === 1);
        assert(one(db, 'SELECT COUNT(*) FROM history') === history, 'history not restored');
        await waitFor('row visible again', () => page.rowVisible('Ammorbidente'));
        assert((await page.notice()) === '', 'notice still shown after Annulla');
    },

    async 'lista: tocco senza vibrazione (iPhone)'(page, db) {
        // no browser on iOS has navigator.vibrate: calling it would throw
        await page.eval(`delete Navigator.prototype.vibrate`);
        assert(await page.eval(`!('vibrate' in navigator)`), 'vibrate still there');
        await page.tap('Pane');
        await waitFor('taken in the database', () => one(db, 'SELECT toTake FROM spesa WHERE id=2') === 0);
        await waitFor('notice "Preso: Pane"', async () => (await page.notice()) === 'Preso: Pane');
        await waitFor('row gone', async () => !(await page.rowVisible('Pane')));
    },

    async "lista: l'avviso sparisce da solo"(page, db) {
        await page.tap('Pane');
        await waitFor('notice', async () => (await page.notice()) !== '');
        await waitFor('notice gone after ~5 s', async () => (await page.notice()) === '', 7000);
        assert(one(db, 'SELECT toTake FROM spesa WHERE id=2') === 0, 'not taken');
    },

    async 'lista: scorrere non apre la modifica e non prende'(page, db) {
        const c = await page.rowCenter('Pane');
        await page.touch(c, 700, { x: c.x, y: c.y + 40 });
        await sleep(400);
        assert(!(await page.eval(`!!document.querySelector('.name-edit')`)), 'rename field opened');
        assert(one(db, 'SELECT toTake FROM spesa WHERE id=2') === 1, 'product taken');
    },

    async 'lista: pressione lunga e rinomina'(page, db) {
        await page.longPress('Pane');
        assert(one(db, 'SELECT toTake FROM spesa WHERE id=2') === 1, 'long press took the product');
        await page.eval(`document.querySelector('.name-edit').select()`);
        await page.send('Input.insertText', { text: 'Pane integrale' });
        await page.key('Enter');
        await waitFor('renamed', () => one(db, 'SELECT name FROM spesa WHERE id=2') === 'Pane integrale');
        assert(one(db, 'SELECT toTake FROM spesa WHERE id=2') === 1, 'Enter took the product');
        await waitFor('row shows the new name', () => page.rowVisible('Pane integrale'));
    },

    async 'lista: nome già usato ed Esc'(page, db) {
        await page.longPress('Pane');
        await page.eval(`(() => { const i = document.querySelector('.name-edit'); i.value = 'ammorbidente';
            i.dispatchEvent(new Event('input', { bubbles: true })); })()`);
        await page.eval(`document.querySelector('.name-edit').parentElement.querySelector('.btn-success').click()`);
        await waitFor('error "Esiste già"', () => page.eval(
            `(document.querySelector('.alert-danger')?.textContent ?? '').includes('Esiste già un prodotto chiamato "Ammorbidente"')`));
        assert(one(db, 'SELECT name FROM spesa WHERE id=2') === 'Pane', 'renamed anyway');
        await page.longPress('Spinaci');
        await page.send('Input.insertText', { text: 'XYZ' });
        await page.key('Escape');
        await waitFor('field closed', () => page.eval(`!document.querySelector('.name-edit')`));
        assert(one(db, 'SELECT name FROM spesa WHERE id=3') === 'Spinaci', 'Esc renamed');
    },

    async 'lista: la riga sotto aspetta la dissolvenza, senza scatti'(page) {
        const top = await page.rowTop('Ammorbidente');
        const nextTop = await page.rowTop('Pane');
        // sample every frame: opacity of the row taken, position of the one below
        await page.eval(`window.__s = []; (() => { const t0 = performance.now(); const f = () => {
            const rows = [...document.querySelectorAll('form.row-item:not(.removed)')];
            const a = rows.find((r) => r.textContent.includes('Ammorbidente'));
            const b = rows.find((r) => r.textContent.includes('Pane'));
            window.__s.push({ t: performance.now() - t0, op: a && a.offsetHeight ? +getComputedStyle(a).opacity : 0,
                y: b ? b.getBoundingClientRect().top : null });
            if (performance.now() - t0 < 1600) requestAnimationFrame(f); }; requestAnimationFrame(f); })()`);
        await page.tap('Ammorbidente');
        await sleep(1900);
        const s = await page.eval('window.__s');
        const faded = s.find((x) => x.op <= 0.01)?.t;
        const moved = s.find((x) => x.y !== null && x.y < nextTop - 1)?.t;
        assert(faded !== undefined && moved !== undefined && moved >= faded,
            `the row below moved at ${moved} ms, before the fade ended (${faded} ms)`);
        let step = 0;
        for (let i = 1; i < s.length; i++) step = Math.max(step, Math.abs(s[i].y - s[i - 1].y));
        assert(step < 12, `jump of ${step.toFixed(1)} px between two frames`);
        assert(Math.round(s.at(-1).y) === top, `the row below ended at ${s.at(-1).y}, not ${top}`);
    },

    async 'lista: doppio tocco preso una volta'(page, db) {
        const c = await page.rowCenter('Spinaci');
        await page.touch(c); await sleep(60); await page.touch(c);
        await waitFor('taken', () => one(db, 'SELECT toTake FROM spesa WHERE id=3') === 0);
        await sleep(800);
        assert(one(db, 'SELECT COUNT(*) FROM history WHERE spesa_id=3') === 1, 'taken twice');
    },

    async 'lista: la rinomina resta aperta se la lista cambia'(page) {
        await page.longPress('Pomodorini');
        await page.eval(`document.querySelector('.name-edit').select()`);
        await page.send('Input.insertText', { text: 'Pomodorini ciliegino' });
        await page.tap('Ammorbidente');
        await sleep(1500);
        const v = await page.eval(`document.querySelector('.name-edit')?.value ?? 'closed'`);
        assert(v === 'Pomodorini ciliegino', `rename field: ${v}`);
    },

    async 'lista: festa dopo l\'ultimo prodotto'(page) {
        for (const name of ['Ammorbidente', 'Pane', 'Spinaci']) { await page.tap(name); await sleep(900); }
        await page.tap('Pomodorini');
        await sleep(250);
        assert(!(await page.eval(`!!document.querySelector('.fx-done')`)), 'celebration while the row is still fading');
        await waitFor('"Spesa finita!"', () => page.eval(
            `(document.querySelector('.fx-done')?.textContent ?? '').includes('Spesa finita')`), 3000);
    },

    async 'lista: accantona, poi la spesa finita lo rimette in lista'(page, db) {
        await page.longPress('Pomodorini');
        await page.eval(`document.querySelector('.btn-hold').click()`);
        await waitFor('notice "Accantonato: Pomodorini"', async () => (await page.notice()) === 'Accantonato: Pomodorini');
        await waitFor('on hold in the database', () => one(db, 'SELECT COUNT(*) FROM on_hold WHERE spesa_id=4') === 1);
        await waitFor('in "Accantonati"', () => page.eval(
            `[...document.querySelectorAll('form.row-item.held')].some((r) => r.textContent.includes('Pomodorini'))`));
        assert(one(db, 'SELECT toTake FROM spesa WHERE id=4') === 1, 'on hold must stay on the list');
        for (const name of ['Ammorbidente', 'Pane']) { await page.tap(name); await sleep(900); }
        assert(one(db, 'SELECT COUNT(*) FROM shopping_sessions') === 0, 'shopping closed too early');
        await page.tap('Spinaci');
        await waitFor('"Spesa finita!"', () => page.eval(
            `(document.querySelector('.fx-done')?.textContent ?? '').includes('Spesa finita')`), 3000);
        assert(one(db, 'SELECT COUNT(*) FROM shopping_sessions') === 1, 'shopping not closed');
        assert(one(db, 'SELECT COUNT(*) FROM on_hold') === 0, 'still on hold after the shopping');
        await waitFor('Pomodorini back on the list', () => page.eval(
            `[...document.querySelectorAll('form.row-item:not(.removed):not(.held)')].some((r) =>
                r.offsetHeight > 0 && r.textContent.includes('Pomodorini'))`));
        assert(await page.eval(`document.querySelectorAll('form.row-item.held').length === 0`), '"Accantonati" not empty');
    },

    async 'lista: accantonato rimesso nella spesa, e Annulla'(page, db) {
        await page.longPress('Pane');
        await page.eval(`document.querySelector('.btn-hold').click()`);
        await waitFor('in "Accantonati"', () => page.eval(
            `[...document.querySelectorAll('form.row-item.held')].some((r) => r.textContent.includes('Pane'))`));
        const c = await page.eval(`(() => { const b = [...document.querySelectorAll('form.row-item.held .row-btn')]
            .find((b) => b.textContent.includes('Pane')); const r = b.getBoundingClientRect();
            return { x: r.x + r.width / 2, y: r.y + r.height / 2 }; })()`);
        await page.touch(c);
        await waitFor('notice "Di nuovo nella spesa: Pane"', async () => (await page.notice()) === 'Di nuovo nella spesa: Pane');
        await waitFor('not on hold', () => one(db, 'SELECT COUNT(*) FROM on_hold') === 0);
        await page.eval(`document.querySelector('.undo-btn').click()`);
        await waitFor('on hold again', () => one(db, 'SELECT COUNT(*) FROM on_hold WHERE spesa_id=2') === 1);
    },

    async 'lista: trascinare a destra accantona (non prende)'(page, db) {
        const history = one(db, 'SELECT COUNT(*) FROM history');
        await page.drag('Pane', 150);
        await waitFor('on hold', () => one(db, 'SELECT COUNT(*) FROM on_hold WHERE spesa_id=2') === 1);
        await waitFor('notice "Accantonato: Pane"', async () => (await page.notice()) === 'Accantonato: Pane');
        assert(one(db, 'SELECT toTake FROM spesa WHERE id=2') === 1, 'the swipe took the product');
        assert(one(db, 'SELECT COUNT(*) FROM history') === history, 'history changed');
        await waitFor('in "Accantonati"', () => page.eval(
            `[...document.querySelectorAll('form.row-item.held')].some((r) => r.textContent.includes('Pane'))`));
    },

    async 'lista: trascinamenti corti o a sinistra non fanno niente'(page, db) {
        await page.drag('Pane', 50);       // to the right, not far enough
        await page.drag('Spinaci', -150);  // to the left
        await page.drag('Pomodorini', 30, 120); // mostly down: a scroll
        await sleep(800);
        assert(one(db, 'SELECT COUNT(*) FROM on_hold') === 0, 'put on hold');
        assert(one(db, 'SELECT COUNT(*) FROM spesa WHERE toTake=1') === 4, 'a product was taken');
        await waitFor('names back in place', () => page.eval(
            `[...document.querySelectorAll('.row-btn')].every((b) => !b.style.transform)`));
        assert((await page.notice()) === '', 'notice shown');
    },

    async 'lista: nel negozio scelto segue la sua sequenza'(page, db) {
        const names = () => page.eval(`[...document.querySelectorAll('form.row-item:not(.removed):not(.held) .row-btn')]
            .filter((b) => b.offsetHeight).map((b) => b.textContent.trim()).join()`);
        const noShop = 'Ammorbidente,Pane,Pomodorini,Spinaci', byShop = 'Pomodorini,Spinaci,Ammorbidente,Pane';
        const choose = (text) => page.eval(`(() => { const s = document.querySelector('.shop-choice');
            s.value = [...s.options].find((o) => o.text.startsWith('${text}')).value;
            s.dispatchEvent(new Event('change', { bubbles: true })); })()`);
        const chosen = () => page.eval(`document.querySelector('.shop-choice').selectedOptions[0].text`);
        assert(await page.eval(`!document.querySelector('.shop-choice')`), 'choice without shops');
        query(db, "INSERT INTO shops (name) VALUES ('Lidl')");
        // only "Verdure" was moved: the other areas follow, as they were created
        query(db, `INSERT INTO shop_areas SELECT s.id, a.id, 0 FROM shops s, areas a WHERE a.name = 'Verdure'`);
        await waitFor('choice of the shop', () => page.eval(`!!document.querySelector('.shop-choice')`));
        assert((await names()) === noShop, 'order without a shop: ' + await names());
        await choose('Lidl');
        await waitFor('order of the shop', async () => (await names()) === byShop);
        // remembered on this phone
        await page.open(await page.eval('location.href'));
        await waitFor('same order after reloading', async () => (await names()) === byShop);
        assert((await chosen()) === 'Lidl', 'shown: ' + await chosen());
        await page.tap('Pomodorini'); // taking a product still works
        await waitFor('taken', () => one(db, 'SELECT toTake FROM spesa WHERE id=4') === 0);
        await waitFor('the others keep the order', async () => (await names()) === 'Spinaci,Ammorbidente,Pane');
        await choose('Nessun');
        await waitFor('first order again', async () => (await names()) === 'Ammorbidente,Pane,Spinaci');
        // the shop is deleted while chosen: the first order
        await choose('Lidl');
        await waitFor('order of the shop again', async () => (await names()).startsWith('Spinaci'));
        query(db, 'DELETE FROM shops');
        await waitFor('first order, no choice', async () => (await names()).startsWith('Ammorbidente')
            && await page.eval(`!document.querySelector('.shop-choice')`));
    },

    async 'lista: pressione lunga e cambio di area'(page, db) {
        const area = (id) => one(db, 'SELECT a.name FROM areas a JOIN product_areas p ON p.area_id=a.id WHERE p.spesa_id=?', id);
        assert(await page.eval(`!document.querySelector('.row-item input, .row-item select')`), 'a field in the rows');
        await page.longPress('Pomodorini');
        await page.eval(`(() => { const s = document.querySelector('.row-item .area-select');
            if (s.selectedOptions[0].text !== 'Verdure') throw new Error('shown: ' + s.selectedOptions[0].text);
            s.value = [...s.options].find((o) => o.text === 'Varie').value;
            s.dispatchEvent(new Event('change', { bubbles: true })); })()`);
        assert(area(4) === 'Verdure', 'saved before ✓');
        await page.eval(`document.querySelector('.row-item .btn-success').click()`);
        await waitFor('new area', () => area(4) === 'Varie');
        await waitFor('first in the list', () => page.eval(`document.querySelector('form.row-item .row-btn')?.textContent === 'Pomodorini'`));
        assert(one(db, 'SELECT name FROM spesa WHERE id=4') === 'Pomodorini', 'renamed');
    },

    async 'lista: prodotto nuovo, con e senza area'(page, db) {
        const area = (name) => one(db, 'SELECT a.name FROM areas a JOIN product_areas p ON p.area_id=a.id JOIN spesa s ON s.id=p.spesa_id WHERE s.name=?', name);
        const add = async (name) => {
            await page.eval(`document.querySelector('form.my-3 input').focus()`);
            await page.send('Input.insertText', { text: name });
            await page.eval(`document.querySelector('form.my-3 .btn-add').click()`);
        };
        await page.eval(`(() => { const s = document.querySelector('form.my-3 select');
            s.value = [...s.options].find((o) => o.text === 'Pasta').value;
            s.dispatchEvent(new Event('change', { bubbles: true })); })()`);
        await add('Riso');
        await waitFor('in the chosen area', () => area('Riso') === 'Pasta');
        assert(await page.eval(`document.querySelector('form.my-3 select').value === ''`), 'area not cleared');
        await add('Spago');
        await waitFor('without a choice: Varie', () => area('Spago') === 'Varie');
        await add('Latte'); // from the catalog: it keeps its area
        await waitFor('on the list', () => one(db, 'SELECT toTake FROM spesa WHERE id=5') === 1);
        assert(area('Latte') === 'Latte', 'area of Latte: ' + area('Latte'));
    },

    async 'catalogo: trascinare non rimette in lista'(page, db) {
        await page.drag('Latte', 150);
        await sleep(800);
        assert(one(db, 'SELECT toTake FROM spesa WHERE id=5') === 0, 'the swipe put it back on the list');
        await page.tap('Latte'); // a tap still does
        await waitFor('on the list', () => one(db, 'SELECT toTake FROM spesa WHERE id=5') === 1);
    },

    async 'catalogo: rimetti in lista e Annulla'(page, db) {
        const before = query(db, 'SELECT count, toTake FROM spesa WHERE id=5')[0];
        await page.tap('Latte');
        await waitFor('notice "In lista: Latte"', async () => (await page.notice()) === 'In lista: Latte');
        await waitFor('on the list', () => one(db, 'SELECT toTake FROM spesa WHERE id=5') === 1);
        await page.eval(`document.querySelector('.undo-btn').click()`);
        await waitFor('back as before', () => JSON.stringify(query(db, 'SELECT count, toTake FROM spesa WHERE id=5')[0])
            === JSON.stringify(before));
        await waitFor('row visible again', () => page.rowVisible('Latte'));
    },

    async 'catalogo: Tutti in lista e Annulla'(page, db) {
        // "Uova" due too (bought every 5 days, last 7 days ago): two suggestions
        for (const daysAgo of [22, 17, 12, 7]) query(db, 'INSERT INTO history (spesa_id, taken_at) VALUES (7, ?)', NOW - daysAgo * DAY);
        await page.open(await page.eval('location.href'));
        const before = JSON.stringify(query(db, 'SELECT id, count, toTake FROM spesa ORDER BY id'));
        await waitFor('button "Tutti in lista"', () => page.eval(`!!document.querySelector('.btn-add-all')`));
        await page.eval(`document.querySelector('.btn-add-all').click()`);
        await waitFor('notice "In lista: 2 prodotti"', async () => (await page.notice()) === 'In lista: 2 prodotti');
        await waitFor('both on the list', () => one(db, 'SELECT COUNT(*) FROM spesa WHERE id IN (7, 8) AND toTake=1') === 2);
        await waitFor('section gone', () => page.eval(`!document.querySelector('.row-item.suggested')`));
        await page.eval(`document.querySelector('.undo-btn').click()`);
        await waitFor('back as before', () => JSON.stringify(query(db, 'SELECT id, count, toTake FROM spesa ORDER BY id')) === before);
        await waitFor('suggestions visible again', () => page.eval(
            `[...document.querySelectorAll('.row-item.suggested')].filter((r) => r.offsetHeight).length === 2`));
    },

    async 'catalogo: Da ricomprare e suggerimenti'(page) {
        assert(await page.eval(`[...document.querySelectorAll('.row-item.suggested')].some((r) => r.textContent.includes('Caffè'))`),
            '"Caffè" not in "Da ricomprare"');
        await page.eval(`document.querySelector('form.my-3 input').focus()`);
        await page.send('Input.insertText', { text: 'lat' });
        await waitFor('suggestion "Latte"', () => page.eval(
            `[...document.querySelectorAll('.autocomplete-menu .dropdown-item')].some((e) => e.textContent.includes('Latte'))`));
    },

    async 'aree: negozi, sequenza e nuova area'(page, db) {
        const names = () => page.eval(`[...document.querySelectorAll('.row-item.area .row-btn')].map((b) => b.firstChild.textContent).join()`);
        const add = async (form, text) => {
            await page.eval(`document.querySelector('.${form} input').focus()`);
            await page.send('Input.insertText', { text });
            await page.eval(`document.querySelector('.${form} button').click()`);
        };
        const click = (area, button) => page.eval(`[...document.querySelectorAll('.row-item.area')]
            .find((r) => r.textContent.includes('${area}')).querySelector('${button}').click()`);
        assert((await names()).startsWith('Varie,Scuola,Vestiti'), 'initial areas: ' + await names());
        assert(await page.eval(`!document.querySelector('.area-up')`), 'arrows without a shop');

        await add('add-shop', 'Lidl');
        await waitFor('first shop', () => page.eval(`document.querySelector('.shop.btn-primary')?.textContent === 'Lidl'`));
        await add('add-shop', 'Coop');
        await waitFor('new shop chosen', () => page.eval(`document.querySelector('.shop.btn-primary')?.textContent === 'Coop'`));
        // two quick taps add up
        await click('Vestiti', '.area-up');
        await click('Vestiti', '.area-up');
        await waitFor('moved to the top', async () => (await names()).startsWith('Vestiti,Varie,Scuola'));
        // dragged by the handle, from place 14 to place 2
        const grip = (area) => page.eval(`(() => { const r = [...document.querySelectorAll('.row-item.area')]
            .find((r) => r.textContent.includes('${area}')).querySelector('.area-grip').getBoundingClientRect();
            return { x: r.x + r.width / 2, y: r.y + r.height / 2 }; })()`);
        const touch = (type, p) => page.send('Input.dispatchTouchEvent', { type, touchPoints: p ? [p] : [] });
        const drag = async (from, y, holdMs = 50) => {
            await touch('touchStart', from);
            for (let i = 1; i <= 10; i++) { await sleep(16); await touch('touchMove', { x: from.x, y: from.y + ((y - from.y) * i) / 10 }); }
            await sleep(holdMs);
            await touch('touchEnd');
        };
        await drag(await grip('Carni'), (await grip('Varie')).y - 8);
        await waitFor('moved to place 2', async () => (await names()).startsWith('Vestiti,Carni,Varie,Scuola'));
        const saved = () => query(db, `SELECT a.name FROM shop_areas s JOIN areas a ON a.id=s.area_id
            JOIN shops n ON n.id=s.shop_id WHERE n.name='Coop' ORDER BY s.position`).map((r) => r.name).join();
        await waitFor('saved', async () => saved().startsWith('Vestiti,Carni,Varie,Scuola') && saved() === await names());
        // held at the bottom of the screen: the page scrolls and it gets to the end
        await page.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 500, deviceScaleFactor: 2, mobile: true });
        try {
            await page.eval(`scrollTo({ top: 0, behavior: 'instant' })`);
            await drag(await grip('Vestiti'), 480, 1500);
            await waitFor('last', async () => saved().endsWith(',Vestiti') && saved() === await names());
        } finally {
            await page.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
        }
        assert(await page.eval(`[...document.querySelectorAll('.row-item.area')].every((r) => !r.style.transform)`), 'rows left moved');
        await page.eval(`[...document.querySelectorAll('.shop')].find((b) => b.textContent === 'Lidl').click()`);
        await waitFor('the other shop as before', async () => (await names()).startsWith('Varie,Scuola,Vestiti'));

        await add('add-area', 'Frutta');
        await waitFor('new area, last', async () => (await names()).endsWith(',Frutta'));
        await add('add-area', 'frutta');
        await waitFor('name already used', () => page.eval(
            `document.querySelector('.alert-danger')?.textContent.includes('Esiste già') ?? false`));
        assert(one(db, "SELECT COUNT(*) FROM areas WHERE name='Frutta'") === 1, 'area added twice');
    },

    async 'aree: spostare un prodotto in un\'altra area'(page, db) {
        const area = () => one(db, 'SELECT a.name FROM areas a JOIN product_areas p ON p.area_id=a.id WHERE p.spesa_id=4');
        assert(area() === 'Verdure', 'initial area: ' + area());
        const products = () => page.eval(`[...document.querySelectorAll('.area-product .product')].map((p) => p.textContent).join()`);
        await page.eval(`[...document.querySelectorAll('.area .row-btn')].find((b) => b.textContent.includes('Verdure')).click()`);
        await waitFor('its products', async () => (await products()) === 'Pomodorini,Spinaci');
        await page.eval(`(() => { const s = document.querySelector('.area-product select');
            s.value = [...s.options].find((o) => o.text === 'Freddi').value;
            s.dispatchEvent(new Event('change', { bubbles: true })); })()`);
        await waitFor('moved', () => area() === 'Freddi');
        await waitFor('gone from the area', async () => (await products()) === 'Spinaci');
        assert(one(db, 'SELECT category FROM spesa WHERE id=4') === 63, 'the number changed');
    },

    async 'navigazione: tante pagine di seguito e "indietro"'(page, db) {
        // the pages left, kept by the browser for "back", must not keep their connection:
        // it opens at most 6 to a site
        const base = await page.eval('location.origin');
        const open = (path) => Promise.race([page.open(base + path),
            sleep(6000).then(() => { throw new Error(path + ' never loads'); })]);
        for (let i = 0; i < 9; i++) await open(['/spesa2', '/aree', '/spesa'][i % 3]);
        await open('/spesa2');
        await open('/aree');
        await page.eval('history.back()');
        const listed = (name) => page.eval(`location.pathname === '/spesa2' &&
            [...document.querySelectorAll('form.row-item .row-btn')].some((b) => b.textContent.trim() === '${name}')`);
        await waitFor('back to the list', () => listed('Pomodorini'));
        query(db, "INSERT INTO spesa (name, quantity, category, count, toTake) VALUES ('Dopo indietro', 0, 0, 0, 1)");
        await waitFor('still updated by itself', () => listed('Dopo indietro'));
    },

    async 'navigazione nella pagina (WASM attivo)'(page) {
        await page.eval(`window.__same = 1; document.querySelector('.navbar-brand').click()`);
        await waitFor('on /spesa2 without reloading', () => page.eval(`location.pathname === '/spesa2' && window.__same === 1`));
    },
};

// which page each test starts from
const START = (name) => (name.startsWith('aree') ? '/aree' : name.startsWith('catalogo') || name.startsWith('navigazione') ? '/spesa' : '/spesa2');

// ---------------------------------------------------------------------------
// Run

const work = mkdtempSync(join(tmpdir(), 'spesa-e2e-'));
const db = join(work, 'database.db');
resetDb(db);
const children = [];
const stop = () => {
    for (const c of children) c.kill('SIGKILL');
    // Chrome may still be writing its profile: retry, and never fail the run for it
    try { rmSync(work, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch { /* temp dir */ }
};
process.on('exit', stop);
process.on('SIGINT', () => process.exit(130));

const port = await freePort();
const server = spawn(SERVER, ['--port', String(port), '--path', work, '--site', SITE], { stdio: ['ignore', 'pipe', 'pipe'] });
children.push(server);
let serverLog = '';
server.stdout.on('data', (d) => (serverLog += d));
server.stderr.on('data', (d) => (serverLog += d));
const base = `http://127.0.0.1:${port}`;
await waitFor('server', async () => (await fetch(base + '/spesa')).ok, 15000).catch((e) => {
    console.error(serverLog); throw e;
});

const debugPort = await freePort();
const chrome = spawn(findChrome(), [
    '--headless=new', '--no-sandbox', '--disable-gpu', `--remote-debugging-port=${debugPort}`,
    `--user-data-dir=${join(work, 'chrome')}`, 'about:blank',
], { stdio: 'ignore' });
children.push(chrome);
const target = await waitFor('Chrome', async () => {
    const list = await (await fetch(`http://127.0.0.1:${debugPort}/json`)).json();
    return list.find((t) => t.type === 'page');
}, 15000);
const ws = new WebSocket(target.webSocketDebuggerUrl);
await new Promise((resolve, reject) => { ws.onopen = resolve; ws.onerror = reject; });
const page = new Page(ws);
await page.send('Runtime.enable');
await page.send('Page.enable');
await page.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
await page.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });

let failed = 0;
const names = Object.keys(TESTS).filter((n) => n.includes(ONLY));
for (const name of names) {
    resetDb(db);
    await sleep(300); // let the server notice the new data
    page.problems = [];
    const t0 = Date.now();
    try {
        await page.open(base + START(name));
        await TESTS[name](page, db);
        if (page.problems.length) throw new Error('console: ' + page.problems.join(' | '));
        console.log(`ok    ${name} (${((Date.now() - t0) / 1000).toFixed(1)} s)`);
    } catch (e) {
        failed++;
        console.log(`FAIL  ${name}\n      ${e.message}`);
    }
}
console.log(`\n${names.length - failed} passati, ${failed} falliti`);
process.exit(failed ? 1 : 0);
