// Opens the window's page in Edge, the engine Tern runs on, with sample data instead of the app
// behind it, and walks every screen at real widths in both themes. Fails on script errors, sideways
// overflow, cut-off or overlapping controls, names cut with no way to read them, orphan lines,
// an ellipsis in the text, buttons without a name and spacing off the scale.
//
//	node scripts/check-ui.mjs [folder for screenshots]
import { createServer } from "node:http";
import { mkdirSync, readFileSync } from "node:fs";
import { extname, join, normalize } from "node:path";
import { chromium } from "playwright-core";

const root = join(import.meta.dirname, "..");
const conf = JSON.parse(readFileSync(join(root, "crates/tern-app/tauri.conf.json"), "utf8")).app;
const shots = process.argv[2];
if (shots) mkdirSync(shots, { recursive: true });

// the window can't be made smaller than the first one
const { minWidth, minHeight, width, height } = conf.windows[0];
const SIZES = [[minWidth, minHeight], [899, 600], [width, height], [1280, 800], [1440, 900], [1920, 1080]];
const TYPES = { ".html": "text/html", ".css": "text/css", ".js": "text/javascript" };

const server = createServer((req, res) => {
	const path = normalize(new URL(req.url, "http://x").pathname).replace(/^[\\/]+/, "") || "index.html";
	if (path === "favicon.ico") return res.writeHead(204).end();
	try {
		const body = readFileSync(join(root, "ui", path));
		res.writeHead(200, { "content-type": TYPES[extname(path)] ?? "text/plain", "content-security-policy": conf.security.csp });
		res.end(body);
	} catch {
		res.writeHead(404).end();
	}
});
await new Promise((up) => server.listen(0, "127.0.0.1", up));
const url = `http://127.0.0.1:${server.address().port}/`;

// Runs in the page before app.js and answers for the app.
function standIn() {
	const at = 1796000000;
	const long = "A very long file name that nobody would type but everybody downloads sooner or later, final version (2).pdf";
	let id = 0;
	const file = (name, size, dir = "/") => ({ fs_id: ++id, path: `${dir === "/" ? "" : dir}/${name}`, name, is_dir: false, size, modified: at + id * 5000, has_thumb: false });
	const folder = (name, dir = "/") => ({ ...file(name, 0, dir), is_dir: true });
	const drive = {
		"/": [folder("Documents"), folder("Empty"), folder("Photos"), file(long, 48_200_000), file("holiday.mp4", 1_310_000_000), file("notes.txt", 1_200), file("photo.jpg", 3_400_000), file("song.mp3", 8_100_000)],
		"/Documents": [folder("A folder with quite a long name inside another one", "/Documents")],
		"/Empty": [],
		"/Photos": [],
	};
	const job = (state, name, more = {}) => ({
		id: ++id, direction: "upload", name, destination: "/", state, done: 400_000_000, total: 1_310_000_000, filesDone: 3, filesTotal: 12,
		skipped: 0, skippedBytes: 0, failed: 0, error: null, retrying: false, clashes: 0, clashName: null, ...more,
	});
	const world = (window.world = {
		settings: { downloadDir: null, filesAtOnce: 2, uploadMbps: 0, keepInTray: true, notify: true, theme: "system" },
		status: { signedIn: true, offline: false, used: 400e9, total: 1100e9 },
		jobs: [],
		allJobs: [
			job("done", "report.pdf", { direction: "download", filesTotal: 1 }),
			job("failed", "holiday.mp4", { error: "TeraBox is not answering. Check your internet connection, then press Retry." }),
			job("paused", "Photos"), job("queued", "song.mp3", { done: 0 }), job("preparing", "Documents", { done: 0, total: 0 }),
			job("running", long), job("asking", "notes.txt", { clashes: 1, clashName: "notes.txt" }),
		],
		update: null,
		hooks: {},
		unknown: [],
	});
	const answers = {
		settings: () => world.settings,
		save_settings: ({ settings }) => void (world.settings = settings),
		status: () => (world.status === "wait" ? new Promise(() => {}) : world.status),
		platform: () => ({ accent: "#0067c0", mica: false, version: "0.0.0" }),
		transfers: () => world.jobs,
		list: ({ dir }) => (drive[dir] ? drive[dir] : Promise.reject("TeraBox could not find this folder.")),
		search: () => drive["/"].slice(3),
		trash: () => world.slow ? new Promise(() => {}) : [{ ...file(long, 5), days_left: 1 }, { ...file("old.zip", 5, "/Documents/A folder with quite a long name inside another one"), days_left: 9 }],
		check: () => ["Sign-in page", "Session", "File list", "Upload server"].map((name, i) => ({ name, ok: i < 3, detail: i < 3 ? "Answered in 120 ms" : "No answer after 30 seconds. The upload server may be busy." })),
		check_update: () => world.update,
	};
	const invoke = async (command, args) => {
		if (!answers[command]) {
			world.unknown.push(command);
			throw `no answer for ${command}`;
		}
		return answers[command](args ?? {});
	};
	const nothing = async () => {};
	window.__TAURI__ = {
		core: { invoke },
		event: { listen: async (name, fn) => void (world.hooks[name] = fn) },
		window: { getCurrentWindow: () => ({ minimize: nothing, toggleMaximize: nothing, close: nothing }) },
		webview: { getCurrentWebview: () => ({ onDragDropEvent: async (fn) => void (world.hooks.drop = fn) }) },
	};
	world.send = (name, payload) => world.hooks[name]({ payload });
}

// Runs in the page; one line per problem.
function problems() {
	const out = [];
	const shown = (n) => n.checkVisibility({ visibilityProperty: true }) && n.getBoundingClientRect().width > 0;
	const say = (n) => (n.getAttribute("aria-label") || n.textContent || n.id || n.className?.toString() || n.tagName).replace(/\s+/g, " ").trim().slice(0, 60);

	if (document.documentElement.scrollWidth > innerWidth) out.push("the page scrolls sideways");
	for (const n of document.querySelectorAll(".pane, .sidebar, .toolbar, .commandbar, .list, .jobs, .settings, .dialog, .dialog-body, .menu, .look-bar")) {
		if (shown(n) && n.scrollWidth > n.clientWidth + 1) out.push(`${n.className} is ${n.scrollWidth - n.clientWidth}px too wide inside`);
	}

	const buttons = [...document.querySelectorAll("button, input")].filter(shown);
	for (const b of buttons) {
		const r = b.getBoundingClientRect();
		if (r.left < -1 || r.right > innerWidth + 1) out.push(`"${say(b)}" is outside the window`);
		if (b.tagName === "BUTTON" && !(b.innerText.trim() || b.getAttribute("aria-label") || b.title || b.querySelector("span")?.textContent)) out.push(`a button has no name: ${b.id || b.className}`);
	}
	for (const bar of document.querySelectorAll(".toolbar, .commandbar, .job, .setting, .dialog-actions, .nav-buttons")) {
		const inside = [...bar.querySelectorAll("button, input, h2, .job-name, .count")].filter(shown);
		inside.forEach((a, i) => inside.slice(i + 1).forEach((b) => {
			if (a.contains(b) || b.contains(a)) return;
			const [x, y] = [a.getBoundingClientRect(), b.getBoundingClientRect()];
			if (x.left < y.right - 1 && y.left < x.right - 1 && x.top < y.bottom - 1 && y.top < x.bottom - 1) out.push(`"${say(a)}" and "${say(b)}" overlap`);
		}));
	}

	for (const n of document.querySelectorAll("button, span, strong, small, h2, p, .job-name, .job-detail")) {
		if (!shown(n) || n.closest("svg") || n.scrollWidth <= n.clientWidth + 1 || getComputedStyle(n).display === "inline") continue;
		if (getComputedStyle(n).textOverflow !== "ellipsis") out.push(`"${say(n)}" does not fit its box`);
		else if (!n.closest("[title], [data-tip]")) out.push(`"${say(n)}" is cut with no way to read the rest`);
	}

	const text = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
	while (text.nextNode()) if (/\.\.\.|…/.test(text.currentNode.data) && shown(text.currentNode.parentElement)) out.push(`an ellipsis in "${text.currentNode.data.trim()}"`);

	for (const n of document.querySelectorAll("p, small, h1, h2, .hint, .empty span")) {
		if (!shown(n)) continue;
		const lines = [];
		let bottom = -Infinity;
		const words = document.createTreeWalker(n, NodeFilter.SHOW_TEXT);
		while (words.nextNode()) {
			for (const m of words.currentNode.data.matchAll(/\S+/g)) {
				const range = document.createRange();
				range.setStart(words.currentNode, m.index);
				range.setEnd(words.currentNode, m.index + m[0].length);
				const r = range.getBoundingClientRect();
				if (r.top >= bottom - 2) lines.push([]);
				bottom = r.bottom;
				lines.at(-1).push(m[0]);
			}
		}
		const last = lines.at(-1) ?? [];
		if (lines.length > 1 && last.length <= 2 && last.join(" ").length <= 14) out.push(`"${last.join(" ")}" is alone on the last line of "${say(n)}"`);
	}
	return out;
}

function offScale() {
	const scale = [0, 4, 8, 12, 16, 24, 32, 48, 64, 96];
	const out = [];
	const walk = (rules) => {
		for (const rule of rules) {
			if (rule.style) {
				for (const key of rule.style) {
					if (!/^(margin|padding)|gap$/.test(key)) continue;
					const value = rule.style.getPropertyValue(key);
					for (const [, px] of value.matchAll(/(-?[\d.]+)px/g)) if (!scale.includes(Math.abs(px))) out.push(`${rule.selectorText} { ${key}: ${value} } is off the spacing scale`);
				}
			}
			if (rule.cssRules) walk(rule.cssRules);
		}
	};
	for (const sheet of document.styleSheets) walk(sheet.cssRules);
	return out;
}

const press = (label) => `.dialog-actions button:text-is("${label}")`;
const row = (name) => `#list .row:has-text("${name}")`;
const nav = (name) => `[data-nav="${name}"]`;
const send = (page, name, payload) => page.evaluate(([n, p]) => window.world.send(n, p), [name, payload]);

// In order: each one starts where the one before it left the window.
const SCREENS = [
	["files", (p) => p.waitForSelector(row("notes.txt"))],
	["upload-menu", (p) => p.click("#upload")],
	["one-selected", async (p) => { await p.keyboard.press("Escape"); await p.click(row("photo.jpg")); }],
	["file-menu", (p) => p.click(row("photo.jpg"), { button: "right" })],
	["move-to", async (p) => { await p.keyboard.press("Escape"); await p.click(row("photo.jpg")); await p.click("#move-to"); await p.click('.picker-list button:has-text("Documents")'); await p.waitForSelector('.picker-list button:has-text("quite a long")'); }],
	["new-folder", async (p) => { await p.click(press("Cancel")); await p.click("#clear-selection"); await p.click("#new-folder"); }],
	["search", async (p) => { await p.click(press("Cancel")); await p.fill("#filter", "holiday"); await p.press("#filter", "Enter"); await p.waitForSelector(".app.searching"); }],
	["deep-folder", async (p) => { await p.click("#back"); await p.dblclick(row("Documents")); await p.waitForSelector(row("quite a long")); }],
	["broken-folder", async (p) => { await p.dblclick(row("quite a long")); await p.waitForSelector("#list .empty"); }],
	["empty-folder", async (p) => { await p.click("#crumbs button"); await p.dblclick(row("Empty")); await p.waitForSelector("#list .empty"); }],
	["drop", (p) => send(p, "drop", { type: "enter" })],
	["loading-rows", async (p) => {
		await send(p, "drop", { type: "leave" });
		await p.evaluate(() => { window.world.slow = true; });
		await p.click(nav("trash"));
		const width = await p.locator("#trash-list .skeleton .name i:last-child").first().evaluate((n) => n.getBoundingClientRect().width);
		if (width < 40) throw new Error(`the loading rows have no name bar (${width}px wide)`);
	}],
	["trash", async (p) => { await p.evaluate(() => { window.world.slow = false; }); await p.click("#trash-refresh"); await p.waitForSelector("#trash-list .row:not(.skeleton)"); }],
	["trash-selected", (p) => p.click("#trash-list .row")],
	["delete-forever", (p) => p.click("#delete-forever")],
	["no-transfers", async (p) => { await p.click(press("Cancel")); await p.click(nav("transfers")); }],
	["name-taken", async (p) => { await p.evaluate(() => window.world.send("transfers", window.world.allJobs)); await p.waitForSelector(press("Keep Both")); }],
	["transfers", (p) => p.click("#scrim", { position: { x: 5, y: 5 } })],
	["settings", (p) => p.click(nav("settings"))],
	["settings-menu", (p) => p.click("#set-theme")],
	["connection-check", async (p) => { await p.keyboard.press("Escape"); await p.click("#check"); await p.waitForSelector(".check-summary"); }],
	["sign-out", async (p) => { await p.click(press("Close")); await p.click("#sign-out"); }],
	["update", async (p) => { await p.click(press("Cancel")); await p.evaluate(() => { window.world.update = { version: "9.9.9" }; window.world.send("transfers", []); }); await p.click(nav("settings")); await p.click("#set-update"); await p.waitForSelector(press("Install")); }],
	["error-message", async (p) => { await p.click(press("Later")); await send(p, "drop", { type: "leave" }); await p.evaluate(() => dispatchEvent(new Event("offline"))); await p.waitForSelector(".toast"); }],
	["signed-out", (p) => send(p, "session", { signedIn: false, error: "TeraBox signed you out. Sign in again to continue." })],
];

const found = new Map();
const note = (problem, where) => found.set(problem, [...(found.get(problem) ?? []), where]);

async function walk(browser, [w, h], scheme) {
	const where = (screen) => `${screen} at ${w}x${h} ${scheme}`;
	const context = await browser.newContext({ viewport: { width: w, height: h }, colorScheme: scheme, reducedMotion: "reduce" });
	const page = await context.newPage();
	page.setDefaultTimeout(8000);
	let screen = "start";
	page.on("pageerror", (e) => note(`script error: ${e.message}`, where(screen)));
	page.on("console", (m) => m.type() === "error" && note(`console error: ${m.text()}`, where(screen)));
	await page.addInitScript(standIn);
	const look = async () => {
		await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
		if (shots) await page.screenshot({ path: join(shots, `${w}-${scheme}-${screen}.png`) });
		for (const p of await page.evaluate(problems)) note(p, where(screen));
	};
	try {
		await page.goto(url);
		for (const [name, go] of SCREENS) {
			screen = name;
			await go(page);
			await look();
		}
		screen = "connecting";
		await page.addInitScript(() => { window.world.status = "wait"; });
		await page.reload();
		await page.waitForSelector(".boot-mark");
		await look();
		for (const p of await page.evaluate(offScale)) note(p, "style.css");
		for (const c of await page.evaluate(() => window.world.unknown)) note(`the stand-in has no answer for "${c}"`, where(screen));
	} catch (e) {
		note(`stopped: ${e.message.split("\n")[0]}`, where(screen));
	}
	await context.close();
}

const browser = await chromium.launch({ channel: "msedge" });
const queue = SIZES.flatMap((size) => ["light", "dark"].map((scheme) => [size, scheme]));
await Promise.all(Array.from({ length: 4 }, async () => {
	while (queue.length) await walk(browser, ...queue.shift());
}));
await browser.close();
server.close();

for (const [problem, where] of found) console.log(`${problem}\n    ${where[0]}${where.length > 1 ? ` and ${where.length - 1} more` : ""}`);
console.log(found.size ? `${found.size} problems` : `${SCREENS.length + 1} screens at ${SIZES.length} sizes in light and dark: ok`);
process.exit(found.size ? 1 : 0);
