// HTML editor bundle entry. Ported 1:1 from slugpost v2 HtmlEditor
// (CodeMirror 6 oneDark IDE chrome + device-framed iframe preview).
// Bundled by esbuild (tools/dev `just js`) into web/static/html_editor.js.
import { basicSetup } from "codemirror";
import { Compartment, EditorState, Transaction } from "@codemirror/state";
import { EditorView, keymap } from "@codemirror/view";
import { indentWithTab, redo, redoDepth, undo, undoDepth } from "@codemirror/commands";
import { html } from "@codemirror/lang-html";
import { oneDark } from "@codemirror/theme-one-dark";

interface Post {
	slug: string;
	title: string;
	content: string;
	format: string;
	domain?: string;
	public_url?: string;
	updated_at?: string;
}

// Alpine data function, called as x-data="htmlEditor()".
// eslint-disable-next-line @typescript-eslint/no-explicit-any
function normalizeTs(s: string): string {
	let t = String(s).replace(" ", "T");
	if (t && t.charAt(t.length - 1) !== "Z" && t.indexOf("+") === -1) t += "Z";
	return t;
}

(window as any).htmlEditor = function () {
	const root = document.querySelector("[data-html-editor]");
	const post = JSON.parse((root && root.getAttribute("data-post")) || "{}") as Post;
	const editToken = (root && root.getAttribute("data-edit-token")) || "";
	const mainDomain = (root && root.getAttribute("data-main-domain")) || window.location.host;
	const backHref = (root && root.getAttribute("data-back-href")) || "/";
	// Server renders these booleans as "true"/"false" (sailfish bool) —
	// comparing against "1" made hasUser permanently false here, so the
	// AI gate always showed its logged-out variant for signed-in users.
	const hasUser = (root && root.getAttribute("data-has-user")) === "true";
	const userInitial = (root && root.getAttribute("data-user-initial")) || "";
	const showClaim = (root && root.getAttribute("data-show-claim")) === "true";
	const csrfToken = (document.querySelector('meta[name="csrf-token"]') as HTMLMetaElement | null)?.content || "";
	const PREFS_KEY = "htmleditor:prefs";
	const DRAFT_KEY = "htmleditor:draft:" + post.slug;

	let view: EditorView | null = null;
	let previewTimer: ReturnType<typeof setTimeout> | null = null;
	let autosaveTimer: ReturnType<typeof setTimeout> | null = null;
	let draftTimer: ReturnType<typeof setTimeout> | null = null;
	let aiAbort: AbortController | null = null;
	let aiUndoTimer: ReturnType<typeof setTimeout> | null = null;
	let aiUndoSnapshot: string | null = null;
	let aiUndoFrom = 0;
	const wrapBox = new Compartment();

	const state = {
		post,
		editToken,
		mainDomain,
		backHref,
		hasUser,
		userInitial,
		showClaim,
		postUrl: post.public_url || "/" + post.slug,
		content: post.content || "",
		savedContent: post.content || "",
		lastSaved: post.updated_at || "",
		saving: false,
		error: null as string | null,
		viewMode: "split",
		device: "desktop" as string,
		splitPct: 50,
		live: true,
		wordWrap: true,
		autosave: false,
		previewDoc: post.content || "",
		cursor: { line: 1, col: 1 },
		draft: null as string | null,
		draftTime: "",
		isNarrow: window.matchMedia("(max-width: 1023px)").matches,
		editorReady: false,
		editorFailed: false,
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
		get dirty(): boolean {
			return this.content !== this.savedContent;
		},
		get saveState(): string {
			return this.saving ? "saving" : this.dirty ? "unsaved" : "saved";
		},
		get effMode(): string {
			return this.isNarrow && this.viewMode === "split" ? "code" : this.viewMode;
		},
		get showEditor(): boolean {
			const m = this.effectiveMode;
			return m === "code" || m === "split";
		},
		get showPreview(): boolean {
			const m = this.effectiveMode;
			return m === "preview" || m === "split";
		},
		get effectiveMode(): string {
			return this.effMode;
		},
		get lineCount(): number {
			return this.content.split("\n").length;
		},
		get sizeKb(): string {
			return (new TextEncoder().encode(this.content).length / 1024).toFixed(1);
		},
		get savedTime(): string {
			try {
				return new Date(normalizeTs(this.lastSaved)).toLocaleTimeString("en-US", { hour: "2-digit", minute: "2-digit" });
			} catch {
				return "";
			}
		},
		setView(m: string) {
			this.viewMode = m;
			this.savePrefs();
		},
		setDevice(d: string) {
			this.device = d;
			this.savePrefs();
		},
		toggleLive() {
			this.live = !this.live;
			this.savePrefs();
			if (this.live) this.refreshPreview();
		},
		refreshPreview() {
			this.previewDoc = this.content;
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
							content_type: "html",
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
									/* ignore */
								}
							}
						}
					}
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
		toggleWrap() {
			this.wordWrap = !this.wordWrap;
			this.savePrefs();
			if (view) view.dispatch({ effects: wrapBox.reconfigure(this.wordWrap ? EditorView.lineWrapping : []) });
		},
		startResize(e: PointerEvent) {
			e.preventDefault();
			const main = document.getElementById("main-el");
			if (!main) return;
			const rect = main.getBoundingClientRect();
			const move = (ev: PointerEvent) => {
				const pct = ((ev.clientX - rect.left) / rect.width) * 100;
				this.splitPct = Math.min(80, Math.max(20, pct));
			};
			const up = () => {
				window.removeEventListener("pointermove", move);
				window.removeEventListener("pointerup", up);
				this.savePrefs();
			};
			window.addEventListener("pointermove", move);
			window.addEventListener("pointerup", up);
		},
		onInput() {
			this.flushDraftSoon();
			if (this.live && this.showPreview) this.refreshPreview();
			if (this.autosave && this.dirty && !this.saving) {
				clearTimeout(autosaveTimer);
				autosaveTimer = setTimeout(() => this.save(true), 2000);
			}
		},
		save(isAuto: boolean) {
			if (this.saving || !this.dirty) return;
			this.saving = true;
			this.error = null;
			fetch("/" + post.slug + "/edit/" + editToken, {
				method: "POST",
				headers: { "Content-Type": "application/json", "x-csrf-token": csrfToken },
				body: JSON.stringify({ content: this.content, format: "html" }),
			})
				.then((r) => r.json().then((d) => ({ ok: r.ok, data: d as { success?: boolean; error?: string } })))
				.then((res) => {
					this.saving = false;
					if (res.ok) {
						this.savedContent = this.content;
						this.lastSaved = new Date().toISOString();
						this.clearDraft();
					} else {
						this.error = res.data.error || "Failed to save.";
					}
				})
				.catch(() => {
					this.saving = false;
					this.error = "Network error. Please try again.";
				});
		},
		savePrefs() {
			try {
				localStorage.setItem(
					PREFS_KEY,
					JSON.stringify({ viewMode: this.viewMode, device: this.device, splitPct: this.splitPct, live: this.live, wordWrap: this.wordWrap, autosave: this.autosave }),
				);
			} catch {
				/* ignore */
			}
		},
		loadPrefs() {
			try {
				const p = JSON.parse(localStorage.getItem(PREFS_KEY) || "null");
				if (!p) return;
				if (p.viewMode) this.viewMode = p.viewMode;
				if (p.device) this.device = p.device;
				if (typeof p.splitPct === "number") this.splitPct = p.splitPct;
				if (typeof p.live === "boolean") this.live = p.live;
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
						this.draftTime = new Date(d.savedAt).toLocaleString("en-US", { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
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
			this.refreshPreview();
		},
		discardDraft() {
			this.draft = null;
			this.clearDraft();
		},
		refreshHistory() {
			if (!view) return;
			this.canUndo = undoDepth(view.state) > 0;
			this.canRedo = redoDepth(view.state) > 0;
		},
		init() {
			this.loadPrefs();
			this.checkDraft();
			this.loadAiProviders();
			this.refreshPreview();
			const mq = window.matchMedia("(max-width: 1023px)");
			mq.addEventListener("change", (e: MediaQueryListEvent) => {
				this.isNarrow = e.matches;
			});
			window.addEventListener("keydown", (e: KeyboardEvent) => {
				if (e.key === "Escape") {
					if (this.aiOpen) this.closeAi();
					else if (this.aiLoading) this.stopAi();
				}
				if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
					e.preventDefault();
					this.save(false);
				}
			});
			window.addEventListener("beforeunload", (e: BeforeUnloadEvent) => {
				if (this.dirty) {
					this.flushDraft();
					e.preventDefault();
					e.returnValue = "";
				}
			});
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
							html(),
							oneDark,
							wrapBox.of(this.wordWrap ? EditorView.lineWrapping : []),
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
		},
	};

	return state;
};
