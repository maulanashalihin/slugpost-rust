// Markdown editor bundle entry. Ported 1:1 from slugpost v2 EditPost
// (CodeMirror 6 + markdown-it, same versions as v2's lockfile).
// Bundled by esbuild (tools/dev `just js`) into web/static/edit.js —
// a single file, so CodeMirror resolves to ONE module instance.
// Plain external file: no import map, no CSP hash dance.
import { basicSetup } from "codemirror";
import { Compartment, EditorState, Transaction } from "@codemirror/state";
import { EditorView, keymap } from "@codemirror/view";
import { indentWithTab, redo, redoDepth, undo, undoDepth } from "@codemirror/commands";
import { markdown } from "@codemirror/lang-markdown";
import { oneDark } from "@codemirror/theme-one-dark";
import MarkdownIt from "markdown-it";
import anchor from "markdown-it-anchor";
import taskLists from "markdown-it-task-lists";
import frontMatter from "markdown-it-front-matter";

interface Post {
	slug: string;
	title: string;
	content: string;
	format: string;
	domain?: string;
	public_url?: string;
	updated_at?: string;
}

function makeMarkdown(): MarkdownIt {
	const md = new MarkdownIt({ html: false, linkify: true, typographer: true, breaks: false });
	md.use(anchor, {
		slugify: (s: string) =>
			s
				.toLowerCase()
				.trim()
				.replace(/[^\w\s-]/g, "")
				.replace(/[\s_]+/g, "-")
				.replace(/^-+|-+$/g, ""),
		level: [1, 2, 3, 4, 5, 6],
	});
	md.use(taskLists, { enabled: true, label: true });
	md.use(frontMatter, () => {});
	return md;
}

function normalizeTs(s: string): string {
	let t = String(s).replace(" ", "T");
	if (t && t.charAt(t.length - 1) !== "Z" && t.indexOf("+") === -1) t += "Z";
	return t;
}

function injectHljs() {
	if (!document.getElementById("hljs-css-light")) {
		const link = document.createElement("link");
		link.id = "hljs-css-light";
		link.rel = "stylesheet";
		link.href = "https://cdn.jsdelivr.net/npm/highlight.js@11.9.0/styles/github.min.css";
		document.head.appendChild(link);
	}
	if (!document.getElementById("hljs-css-dark")) {
		fetch("https://cdn.jsdelivr.net/npm/highlight.js@11.9.0/styles/github-dark.min.css")
			.then((r) => r.text())
			.then((css) => {
				const style = document.createElement("style");
				style.id = "hljs-css-dark";
				style.textContent = ".dark " + css;
				document.head.appendChild(style);
			})
			.catch(() => {
				/* CDN fail is non-fatal */
			});
	}
}

// Alpine data function, called as x-data="mdEditor()".
// eslint-disable-next-line @typescript-eslint/no-explicit-any
(window as any).mdEditor = function () {
	const root = document.querySelector("[data-md-editor]");
	const post = JSON.parse((root && root.getAttribute("data-post")) || "{}") as Post;
	const editToken = (root && root.getAttribute("data-edit-token")) || "";
	const mainDomain = (root && root.getAttribute("data-main-domain")) || window.location.host;
	const backHref = (root && root.getAttribute("data-back-href")) || "/";
	const hasUser = (root && root.getAttribute("data-has-user")) === "true";
	const csrfToken = (document.querySelector('meta[name="csrf-token"]') as HTMLMetaElement | null)?.content || "";
	const PREFS_KEY = "mdeditor:prefs";
	const DRAFT_KEY = "mdeditor:draft:" + post.slug;
	const md = makeMarkdown();

	let view: EditorView | null = null;
	let previewTimer: ReturnType<typeof setTimeout> | null = null;
	let autosaveTimer: ReturnType<typeof setTimeout> | null = null;
	let draftTimer: ReturnType<typeof setTimeout> | null = null;
	let previewAbort: AbortController | null = null;
	let aiAbort: AbortController | null = null;
	let aiUndoTimer: ReturnType<typeof setTimeout> | null = null;
	let aiUndoSnapshot: string | null = null;
	let aiUndoFrom = 0;
	const wrapBox = new Compartment();
	const themeBox = new Compartment();

	const state = {
		post,
		editToken,
		mainDomain,
		backHref,
		hasUser,
		postUrl: post.public_url || "/" + post.slug,
		content: post.content || "",
		savedContent: post.content || "",
		lastSaved: post.updated_at || "",
		saving: false,
		error: null as string | null,
		notice: null as string | null,
		viewMode: "split",
		wordWrap: true,
		autosave: false,
		splitHtml: "",
		previewHtml: "",
		loadingPreview: false,
		cursor: { line: 1, col: 1 },
		draft: null as string | null,
		draftTime: "",
		isNarrow: window.matchMedia("(max-width: 1023px)").matches,
		editorReady: false,
		editorFailed: false,
		isDark: document.documentElement.classList.contains("dark"),
		canUndo: false,
		canRedo: false,
		aiProviders: [] as Array<{ id: string; name: string; models: string[]; default_model: string; is_default: boolean }>,
		aiProviderId: "",
		aiModel: "",
		aiOpen: false,
		aiGate: false,
		aiInstruction: "",
		aiScopeChars: 0,
		aiLoading: false,
		showAiUndo: false,
		lastPreviewed: "",
		lastPreviewAt: 0,
		hljsDone: false,
		chromaDone: false,
		get dirty(): boolean {
			return this.content !== this.savedContent;
		},
		get saveState(): string {
			return this.saving ? "saving" : this.dirty ? "unsaved" : "saved";
		},
		get effectiveMode(): string {
			return this.isNarrow && this.viewMode === "split" ? "edit" : this.viewMode;
		},
		get showEditor(): boolean {
			const m = this.effectiveMode;
			return m === "edit" || m === "split";
		},
		get showPreview(): boolean {
			const m = this.effectiveMode;
			return m === "preview" || m === "split";
		},
		get wordCount(): number {
			const t = this.content.trim();
			return t ? t.split(/\s+/).filter(Boolean).length : 0;
		},
		get charCount(): number {
			return this.content.length;
		},
		get readMins(): number {
			return Math.max(1, Math.ceil(this.wordCount / 200));
		},
		get lineCount(): number {
			return this.content.split("\n").length;
		},
		get sizeKb(): string {
			return (new TextEncoder().encode(this.content).length / 1024).toFixed(1);
		},
		get lastSavedTime(): string {
			try {
				return new Date(normalizeTs(this.lastSaved)).toLocaleTimeString("en-US", { hour: "2-digit", minute: "2-digit" });
			} catch {
				return "";
			}
		},
		get gutterStyle(): string {
			if (this.isDark) return "--cm-gutter-bg:#1e1e26;--cm-gutter-border:#2a2a35;--cm-gutter-fg:#4b5263;--cm-active-gutter:#252530;--cm-active-line:rgba(82,139,255,0.06);--cm-cursor:#528bff;";
			return "--cm-gutter-bg:#fafafa;--cm-gutter-border:#e5e7eb;--cm-gutter-fg:#9ca3b8;--cm-active-gutter:#f3f4f6;--cm-active-line:rgba(59,130,246,0.04);--cm-cursor:#3b82f6;";
		},
		setMode(m: string) {
			this.viewMode = m;
			this.savePrefs();
			if (m === "split") this.renderSplit();
			else if (m === "preview" && (!this.previewHtml || this.content !== this.lastPreviewed)) this.generatePreview(true);
		},
		toggleWrap() {
			this.wordWrap = !this.wordWrap;
			this.savePrefs();
			if (view) view.dispatch({ effects: wrapBox.reconfigure(this.wordWrap ? EditorView.lineWrapping : []) });
		},
		toggleAutosave() {
			this.autosave = !this.autosave;
			this.savePrefs();
		},
		refreshHistory() {
			if (!view) return;
			this.canUndo = undoDepth(view.state) > 0;
			this.canRedo = redoDepth(view.state) > 0;
		},
		sel() {
			if (!view) return null;
			const s = view.state.selection.main;
			return { view, sel: s, text: view.state.doc.sliceString(s.from, s.to) };
		},
		doUndo() {
			if (view) {
				undo(view);
				view.focus();
			}
		},
		doRedo() {
			if (view) {
				redo(view);
				view.focus();
			}
		},
		aiSelectedProvider() {
			const list = this.aiProviders as Array<{ id: string; name: string; models: string[]; default_model: string; is_default: boolean }>;
			return list.find((p) => p.id === this.aiProviderId) || list[0];
		},
		aiModels() {
			const p = this.aiSelectedProvider();
			return (p && p.models) || [];
		},
		aiProviderChanged() {
			const p = this.aiSelectedProvider();
			this.aiModel = (p && (p.default_model || (p.models && p.models[0]) || "")) || "";
		},
		loadAiProviders() {
			// Guests have no providers (the endpoint requires auth) —
			// skip the fetch instead of eating a 401 in the console.
			// Returned so openAi can await a still-pending first load
			// (the providers response merges live catalogs server-side).
			if (!this.hasUser) return Promise.resolve([]);
			return fetch("/api/ai/providers")
				.then((r) => (r.ok ? r.json() : { providers: [] }))
				.then((data) => {
					this.aiProviders = (data && data.providers) || [];
					if (this.aiProviders.length > 0 && !this.aiProviderId) {
						const def = this.aiProviders.find((p) => p.is_default) || this.aiProviders[0];
						this.aiProviderId = def.id;
						this.aiModel = def.default_model || (def.models && def.models[0]) || "";
					}
					return this.aiProviders;
				})
				.catch(() => this.aiProviders);
		},
		async openAi() {
			if (this.aiLoading) return;
			if (this.aiProviders.length === 0 && this.hasUser) {
				await this.loadAiProviders();
			}
			if (this.aiProviders.length === 0) {
				this.aiGate = true;
				return;
			}
			if (!this.aiProviderId) this.aiProviderChanged();
			this.aiInstruction = "";
			const s = view ? view.state.selection.main : null;
			this.aiScopeChars = s && !s.empty ? s.to - s.from : 0;
			this.aiOpen = true;
			// Focus the instruction field: without this, focus stays on
			// the toolbar button and typed text goes nowhere.
			setTimeout(() => {
				const el = document.getElementById("ai-instruction");
				if (el) el.focus();
			}, 50);
		},
		closeAi() {
			if (aiAbort) {
				aiAbort.abort();
				aiAbort = null;
			}
			this.aiLoading = false;
			this.aiOpen = false;
		},
		stopAi() {
			if (aiAbort) {
				aiAbort.abort();
				aiAbort = null;
			}
			this.aiLoading = false;
		},
		async submitAi() {
			const instruction = this.aiInstruction.trim();
			if (!instruction || this.aiLoading) return;
			const provider = this.aiSelectedProvider() as { id: string } | undefined;
			if (!provider) return;
			const model = this.aiModel || "";
			if (!model) {
				this.error = "No model selected. Pick a model for this provider first.";
				return;
			}
			if (!view) return;
			// Scope: an active selection edits just that range; otherwise
			// the whole document. The stream is live-applied as it
			// arrives (editor readonly meanwhile); the snapshot backs
			// the undo toast.
			const sel = view.state.selection.main;
			const snapshot = view.state.doc.toString();
			// Empty selection = whole document (range 0..length).
			const from = sel.empty ? 0 : sel.from;
			const to = sel.empty ? snapshot.length : sel.to;
			const targetText = snapshot.slice(from, to);
			this.error = "";
			this.aiOpen = false;
			this.aiLoading = true;
			{
				const ctrl = new AbortController();
				aiAbort = ctrl;
				let acc = "";
				let appliedLen = 0;
				let started = false;
				let curTo = to;
				let diverged = false;
				let rafPending = false;
				aiUndoSnapshot = snapshot;
				aiUndoFrom = from;
				view.contentDOM.contentEditable = "false";
				const renderLive = () => {
					if (rafPending) return;
					rafPending = true;
					requestAnimationFrame(() => {
						rafPending = false;
						if (!view) return;
						const appliedText = started ? acc.slice(0, appliedLen) : snapshot.slice(from, to);
						const expected = snapshot.slice(0, from) + appliedText + snapshot.slice(to);
						if (view.state.doc.toString() !== expected) {
							diverged = true;
							ctrl.abort();
							return;
						}
						view.dispatch({
							changes: { from, to: curTo, insert: acc },
							selection: { anchor: from + acc.length },
							annotations: Transaction.addToHistory.of(false),
						});
						appliedLen = acc.length;
						curTo = from + acc.length;
						started = true;
					});
				};
				let failed = false;
				let aborted = false;
				try {
					const res = await fetch("/api/ai/rewrite", {
						method: "POST",
						headers: { "Content-Type": "application/json", "x-csrf-token": csrfToken },
						body: JSON.stringify({
							provider_id: provider.id,
							model,
							mode: "improve",
							text: targetText,
							instruction,
							content_type: "markdown",
							intent: "edit",
						}),
						signal: ctrl.signal,
					});
					if (!res.ok || !res.body) throw new Error("request failed");
					const reader = res.body.getReader();
					const decoder = new TextDecoder();
					let buf = "";
					for (;;) {
						const { done, value } = await reader.read();
						if (done) break;
						buf += decoder.decode(value, { stream: true });
						let idx: number;
						while ((idx = buf.indexOf("\n\n")) >= 0) {
							const frame = buf.slice(0, idx);
							buf = buf.slice(idx + 2);
							for (const ln of frame.split("\n")) {
								const line = ln.endsWith("\r") ? ln.slice(0, -1) : ln;
								if (!line.startsWith("data: ")) continue;
								const payload = line.slice(6);
								if (payload === "[DONE]") continue;
								try {
									const ev = JSON.parse(payload);
									if (ev.delta) {
										acc += ev.delta as string; renderLive();
									} else if (ev.error) {
										this.error = String(ev.error);
										failed = true;
									}
								} catch {
									/* partial JSON across frames is re-split below */
								}
							}
						}
					}
					// trailing partial frame
					if (buf.trim().startsWith("data: ")) {
						try {
							const ev = JSON.parse(buf.trim().slice(6));
							if (ev.delta) {
								acc += ev.delta as string; renderLive();
							} else if (ev.error) {
								this.error = String(ev.error);
								failed = true;
							}
						} catch {
							/* ignore */
						}
					}
				} catch (e) {
					if ((e as Error).name === "AbortError") aborted = true;
					else {
						this.error = "AI request failed. Please try again.";
						failed = true;
					}
				}
				if (aiAbort === ctrl) aiAbort = null;
				this.aiLoading = false;
				// Live-apply kept whatever streamed in (partial shown
				// on Stop/error too); the undo toast restores the
				// snapshot. Flush any tail the last frame missed.
				if (view) view.contentDOM.contentEditable = "true";
				if (!diverged && view && acc.length > appliedLen) {
					const expectedFinal = started ? snapshot.slice(0, from) + acc.slice(0, appliedLen) + snapshot.slice(to) : snapshot;
					if (view.state.doc.toString() === expectedFinal) {
						view.dispatch({
							changes: { from, to: curTo, insert: acc },
							selection: { anchor: from + acc.length },
							annotations: Transaction.addToHistory.of(false),
						});
						appliedLen = acc.length;
						curTo = from + acc.length;
						started = true;
					} else {
						diverged = true;
					}
				}
				if (diverged) {
					this.error = "The document changed while AI was streaming, so live apply stopped. Your edits are kept.";
				}
				let applied = appliedLen > 0;
				if (!applied && !acc && !aborted && !failed && !diverged) {
					this.error = "AI returned no text. Please try again.";
				}
				if (applied) {
					this.showAiUndo = true;
					if (aiUndoTimer) clearTimeout(aiUndoTimer);
					aiUndoTimer = setTimeout(() => {
						this.showAiUndo = false;
					}, 6000);
					this.refreshHistory();
				}
				if (view) view.focus();
			}
		},
		undoAiEdit() {
			if (view && aiUndoSnapshot !== null) {
				view.dispatch({
					changes: { from: 0, to: view.state.doc.length, insert: aiUndoSnapshot },
					selection: { anchor: aiUndoFrom },
				});
				aiUndoSnapshot = null;
				view.focus();
			} else if (view) {
				undo(view);
				view.focus();
			}
			this.showAiUndo = false;
			if (aiUndoTimer) clearTimeout(aiUndoTimer);
		},
		wrap(before: string, after?: string) {
			const s = this.sel();
			if (!s) return;
			after = after === undefined ? before : after;
			s.view.dispatch({
				changes: { from: s.sel.from, to: s.sel.to, insert: before + s.text + after },
				selection: { anchor: s.sel.from + before.length, head: s.sel.from + before.length + s.text.length },
			});
			s.view.focus();
		},
		linePrefix(prefix: string) {
			const s = this.sel();
			if (!s) return;
			const line = s.view.state.doc.lineAt(s.sel.from);
			const text = s.view.state.doc.sliceString(line.from, line.to);
			if (text.startsWith(prefix)) {
				s.view.dispatch({ changes: { from: line.from, to: line.from + prefix.length, insert: "" } });
			} else {
				const stripped = text.replace(/^(#{1,6}\s*|>\s*|[-*]\s*|\d+\.\s*)/, "");
				s.view.dispatch({
					changes: { from: line.from, to: line.to, insert: prefix + stripped },
					selection: { anchor: line.from + prefix.length + stripped.length },
				});
			}
			s.view.focus();
		},
		block(before: string, after?: string) {
			const s = this.sel();
			if (!s) return;
			after = after || "";
			const insert = before + (s.text || "") + after;
			s.view.dispatch({
				changes: { from: s.sel.from, to: s.sel.to, insert },
				selection: { anchor: s.sel.from + before.length, head: s.sel.from + before.length + (s.text || "").length },
			});
			s.view.focus();
		},
		insertLink() {
			const s = this.sel();
			if (!s) return;
			const label = s.text || "link text";
			const url = prompt("Enter URL:", "https://");
			if (!url) return;
			s.view.dispatch({
				changes: { from: s.sel.from, to: s.sel.to, insert: `[${label}](${url})` },
				selection: { anchor: s.sel.from + 1, head: s.sel.from + 1 + label.length },
			});
			s.view.focus();
		},
		insertImage() {
			const url = prompt("Image URL:", "https://");
			if (!url || url === "https://") return;
			const s = this.sel();
			if (!s) {
				this.content += `\n![](${url})\n`;
				this.onInput();
				return;
			}
			const label = s.text || "alt text";
			s.view.dispatch({
				changes: { from: s.sel.from, to: s.sel.to, insert: `![${label}](${url})` },
				selection: { anchor: s.sel.from + 2, head: s.sel.from + 2 + label.length },
			});
			s.view.focus();
		},
		insertHr() {
			const s = this.sel();
			if (!s) return;
			const line = s.view.state.doc.lineAt(s.sel.from);
			const insert = (line.from === 0 ? "" : "\n") + "---\n";
			s.view.dispatch({ changes: { from: line.from, to: line.from, insert }, selection: { anchor: line.from + insert.length } });
			s.view.focus();
		},
		onInput() {
			this.flushDraftSoon();
			if (this.viewMode === "split") this.renderSplit();
			else if (this.viewMode === "preview") this.schedulePreview();
			if (this.autosave && this.dirty && !this.saving) {
				clearTimeout(autosaveTimer);
				autosaveTimer = setTimeout(() => this.save(true), 3000);
			}
		},
		save(isAuto: boolean) {
			if (this.saving || !this.dirty) return;
			this.saving = true;
			this.error = null;
			this.notice = null;
			fetch("/" + post.slug + "/edit/" + editToken, {
				method: "POST",
				headers: { "Content-Type": "application/json", "x-csrf-token": csrfToken },
				body: JSON.stringify({ content: this.content, format: "markdown" }),
			})
				.then((r) => r.json().then((d) => ({ ok: r.ok, data: d as { success?: boolean; error?: string } })))
				.then((res) => {
					this.saving = false;
					if (res.ok) {
						this.savedContent = this.content;
						this.lastSaved = new Date().toISOString();
						this.clearDraft();
						if (!isAuto) {
							this.notice = "Saved.";
							setTimeout(() => {
								if (this.notice === "Saved.") this.notice = null;
							}, 2500);
						}
					} else {
						this.error = res.data.error || "Failed to save.";
					}
				})
				.catch(() => {
					this.saving = false;
					this.error = "Network error. Please try again.";
				});
		},
		renderSplit() {
			if (!this.showEditor || !this.showPreview) return;
			try {
				this.splitHtml = md.render(this.content);
				if (!this.hljsDone) {
					this.hljsDone = true;
					injectHljs();
				}
			} catch {
				this.splitHtml = '<p class="text-red-500">Client render failed.</p>';
			}
		},
		schedulePreview() {
			if (!this.showPreview || this.content === this.lastPreviewed) return;
			clearTimeout(previewTimer);
			previewTimer = setTimeout(() => this.generatePreview(false), 800);
		},
		generatePreview(force: boolean) {
			if (!force && this.content === this.lastPreviewed) return;
			const now = Date.now();
			if (!force && now - this.lastPreviewAt < 2000) {
				clearTimeout(previewTimer);
				previewTimer = setTimeout(() => this.generatePreview(false), 2000 - (now - this.lastPreviewAt) + 50);
				return;
			}
			if (previewAbort) previewAbort.abort();
			previewAbort = new AbortController();
			this.loadingPreview = true;
			fetch("/api/preview", {
				method: "POST",
				headers: { "Content-Type": "application/json", "x-csrf-token": csrfToken },
				body: JSON.stringify({ content: this.content, format: "markdown" }),
				signal: previewAbort.signal,
			})
				.then((r) => r.json())
				.then((data: { html?: string; chroma_css?: string; chroma_css_dark?: string }) => {
					this.loadingPreview = false;
					previewAbort = null;
					this.previewHtml = data.html || '<p class="text-red-500">Failed to generate preview.</p>';
					this.lastPreviewed = this.content;
					this.lastPreviewAt = Date.now();
					if (!this.chromaDone && (data.chroma_css || data.chroma_css_dark)) {
						this.chromaDone = true;
						const style = document.createElement("style");
						style.id = "slugpost-chroma-css";
						style.textContent = (data.chroma_css || "") + (data.chroma_css_dark ? "\n.dark " + data.chroma_css_dark : "");
						document.head.appendChild(style);
					}
				})
				.catch((e: unknown) => {
					this.loadingPreview = false;
					previewAbort = null;
					if (e instanceof DOMException && e.name === "AbortError") return;
					this.previewHtml = '<p class="text-red-500">Network error generating preview.</p>';
				});
		},
		savePrefs() {
			try {
				localStorage.setItem(PREFS_KEY, JSON.stringify({ viewMode: this.viewMode, wordWrap: this.wordWrap, autosave: this.autosave }));
			} catch {
				/* ignore */
			}
		},
		loadPrefs() {
			try {
				const p = JSON.parse(localStorage.getItem(PREFS_KEY) || "null");
				if (!p) return;
				if (p.viewMode) this.viewMode = p.viewMode;
				if (typeof p.wordWrap === "boolean") this.wordWrap = p.wordWrap;
				if (typeof p.autosave === "boolean") this.autosave = p.autosave;
			} catch {
				/* ignore */
			}
		},
		flushDraftSoon() {
			clearTimeout(draftTimer);
			if (this.content === this.savedContent) return;
			draftTimer = setTimeout(() => this.flushDraft(), 1000);
		},
		flushDraft() {
			if (this.draft || this.content === this.savedContent) return;
			try {
				localStorage.setItem(DRAFT_KEY, JSON.stringify({ content: this.content, savedAt: new Date().toISOString() }));
			} catch {
				/* ignore */
			}
		},
		clearDraft() {
			try {
				localStorage.removeItem(DRAFT_KEY);
			} catch {
				/* ignore */
			}
		},
		checkDraft() {
			try {
				const raw = localStorage.getItem(DRAFT_KEY);
				if (!raw) return;
				const d = JSON.parse(raw);
				if (d.content && d.content !== post.content && d.content !== this.content) {
					this.draft = d.content;
					try {
						this.draftTime = new Date(d.savedAt).toLocaleTimeString("en-US", { hour: "2-digit", minute: "2-digit" });
					} catch {
						this.draftTime = "";
					}
				}
			} catch {
				/* ignore */
			}
		},
		restoreDraft() {
			if (!this.draft) return;
			this.content = this.draft;
			if (view) view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: this.content } });
			this.draft = null;
			this.clearDraft();
		},
		discardDraft() {
			this.draft = null;
			this.clearDraft();
		},

		init() {
			this.loadPrefs();
			this.checkDraft();
			this.loadAiProviders();
			const mq = window.matchMedia("(max-width: 1023px)");
			mq.addEventListener("change", (e: MediaQueryListEvent) => {
				this.isNarrow = e.matches;
			});
			const obs = new MutationObserver(() => {
				const dark = document.documentElement.classList.contains("dark");
				if (dark !== this.isDark) {
					this.isDark = dark;
					if (view) view.dispatch({ effects: themeBox.reconfigure(dark ? oneDark : []) });
				}
			});
			obs.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] });
			window.addEventListener("keydown", (e: KeyboardEvent) => {
				if (e.key === "Escape") {
					if (this.aiOpen) this.closeAi();
					else if (this.aiLoading) this.stopAi();
				}
				const mod = e.metaKey || e.ctrlKey;
				if (!mod) return;
				switch (e.key.toLowerCase()) {
					case "s":
						e.preventDefault();
						this.save(false);
						break;
					case "b":
						e.preventDefault();
						this.wrap("**");
						break;
					case "i":
						e.preventDefault();
						this.wrap("*");
						break;
					case "k":
						e.preventDefault();
						this.insertLink();
						break;
					case "e":
						e.preventDefault();
						this.setMode(this.viewMode === "edit" ? "split" : "edit");
						break;
					case "p":
						e.preventDefault();
						this.setMode("preview");
						this.generatePreview(true);
						break;
				}
			});
			window.addEventListener("beforeunload", (e: BeforeUnloadEvent) => {
				if (this.dirty) {
					this.flushDraft();
					e.preventDefault();
					e.returnValue = "";
				}
			});
			if (this.viewMode === "split") this.renderSplit();
			else if (this.viewMode === "preview") this.generatePreview(true);
			const host = document.getElementById("editor-host");
			if (!host) {
				this.editorFailed = true;
				return;
			}
			try {
				view = new EditorView({
					state: EditorState.create({
						doc: this.content,
						extensions: [
							basicSetup,
							keymap.of([indentWithTab]),
							markdown(),
							EditorView.theme({
								"&": { height: "100%", fontSize: "14px" },
								".cm-scroller": {
									fontFamily: "'JetBrains Mono', 'Fira Code', ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
									lineHeight: "1.7",
								},
								".cm-content": { padding: "16px 0" },
								".cm-gutters": {
									borderRight: "1px solid var(--cm-gutter-border, #e5e7eb)",
									backgroundColor: "var(--cm-gutter-bg, #fafafa)",
									color: "var(--cm-gutter-fg, #9ca3b8)",
								},
								".cm-activeLineGutter": { backgroundColor: "var(--cm-active-gutter, #f3f4f6)" },
								".cm-activeLine": { backgroundColor: "var(--cm-active-line, rgba(59, 130, 246, 0.04))" },
								"&.cm-focused": { outline: "none" },
								".cm-selectionMatch": { backgroundColor: "rgba(59, 130, 246, 0.15)" },
								".cm-cursor": { borderLeftColor: "var(--cm-cursor, #3b82f6)" },
							}),
							wrapBox.of(this.wordWrap ? EditorView.lineWrapping : []),
							themeBox.of(this.isDark ? oneDark : []),
							EditorView.updateListener.of((update) => {
								if (update.docChanged) {
									this.content = update.state.doc.toString();
									const head = update.state.selection.main.head;
									const line = update.state.doc.lineAt(head);
									this.cursor = { line: line.number, col: head - line.from + 1 };
									this.refreshHistory();
									this.onInput();
								} else if (update.selectionSet) {
									const head = update.state.selection.main.head;
									const line = update.state.doc.lineAt(head);
									this.cursor = { line: line.number, col: head - line.from + 1 };
								}
								if (update.historyUpdated) this.refreshHistory();
							}),
						],
					}),
					parent: host,
				});
			} catch {
				view = null;
				this.editorFailed = true;
				return;
			}
			this.editorReady = true;
			this.refreshHistory();
			if (!this.wordWrap && view) view.dispatch({ effects: wrapBox.reconfigure([]) });
		},
	};

	return state;
};
