// Visual site builder entry. Ported 1:1 from slugpost v2 VisualBuilder
// (vanilla TS + Alpine instead of Svelte; the iframe-DOM logic is identical).
// Bundled by esbuild (tools/dev `just js`) into web/static/visual_builder.js.

interface Post {
	slug: string;
	title: string;
	content: string;
	format: string;
	domain?: string;
	public_url?: string;
	updated_at?: string;
}

interface Crumb {
	el: Element;
	label: string;
}

// Alpine data function, called as x-data="visualBuilder()".
// eslint-disable-next-line @typescript-eslint/no-explicit-any
(window as any).visualBuilder = function () {
	const root = document.querySelector("[data-visual-builder]");
	const post = JSON.parse((root && root.getAttribute("data-post")) || "{}") as Post;
	const editToken = (root && root.getAttribute("data-edit-token")) || "";
	const INITIAL_ASSETS: Array<{ id: string; url: string; name: string }> = JSON.parse(
		(root && root.getAttribute("data-assets")) || "[]",
	);
	const hasUser = (root && root.getAttribute("data-has-user")) === "true";
	const csrfToken = (document.querySelector('meta[name="csrf-token"]') as HTMLMetaElement | null)?.content || "";
	const PREFS_KEY = "visualbuilder:prefs";
	const DRAFT_KEY = "visualbuilder:draft:" + post.slug;

	const BLOCKED = new Set(["SCRIPT", "STYLE", "NOSCRIPT", "TEMPLATE", "META", "LINK", "TITLE", "HEAD", "HTML", "BR"]);
	const BLOCKED_TAGS = new Set(["SCRIPT", "STYLE", "NOSCRIPT", "TEMPLATE", "META", "LINK", "TITLE", "HEAD", "HTML", "BR"]);
	const TEXT_TAGS = new Set([
		"H1", "H2", "H3", "H4", "H5", "H6", "P", "LI", "TD", "TH", "LABEL", "BUTTON", "SPAN", "A",
		"BLOCKQUOTE", "FIGCAPTION", "SUMMARY", "DT", "DD", "CAPTION", "LEGEND", "STRONG", "EM", "SMALL", "B", "I", "U",
		"CITE", "Q", "ABBR", "TIME", "CODE", "PRE", "MARK",
	]);
	const TAG_OPTIONS = ["P", "H1", "H2", "H3", "H4", "H5", "H6"];

	let undoStack: string[] = [];
	let redoStack: string[] = [];
	let selectedEl: Element | null = null;
	let anchorEl: Element | null = null;
	let hoverEl: Element | null = null;
	let savedRange: Range | null = null;
	let autosaveTimer: ReturnType<typeof setTimeout> | null = null;
	let draftTimer: ReturnType<typeof setTimeout> | null = null;
	let altUndoPushed = false;
	let toastTimer: ReturnType<typeof setTimeout> | null = null;

	function tagLabel(el: Element): string {
		let label = el.tagName.toLowerCase();
		const id = el.getAttribute("id");
		if (id) return `${label}#${id}`;
		for (const c of Array.from(el.classList)) {
			if (!c.startsWith("vb-")) return `${label}.${c}`;
		}
		return label;
	}

	const state = {
		post,
		editToken,
		hasUser,
		frameDoc: post.content || "",
		savedContent: post.content || "",
		lastSaved: post.updated_at || "",
		saving: false,
		hasUnsaved: false,
		version: 0,
		device: "desktop",
		autosave: false,
		mode: "idle" as string,
		selKind: "none" as string,
		breadcrumb: [] as Crumb[],
		selectedTag: "",
		isTypable: false,
		imageSrc: "",
		imageAlt: "",
		imageUrlInput: "",
		linkHref: "",
		linkText: "",
		linkTextEditable: true,
		linkNewTab: false,
		newLinkHref: "",
		userAssets: INITIAL_ASSETS,
		uploading: false,
		draft: null as { content: string; savedAt: string } | null,
		draftTime: "",
		toasts: [] as Array<{ id: number; msg: string; kind: string }>,
		canUndo: false,
		canRedo: false,
		elementCount: 0,
		anchorPresent: false,
		get dirty(): boolean {
			return this.hasUnsaved;
		},
		get saveState(): string {
			return this.saving ? "saving" : this.hasUnsaved ? "unsaved" : "saved";
		},
		get lastSavedTime(): string {
			try {
				return new Date(this.lastSaved).toLocaleTimeString("en-US", { hour: "2-digit", minute: "2-digit" });
			} catch {
				return "";
			}
		},
		get postUrl(): string {
			return post.public_url || "/" + post.slug;
		},
		tagOptions(): string[] {
			return TAG_OPTIONS;
		},
		get frameEl(): HTMLIFrameElement | null {
			return document.getElementById("visual-frame") as HTMLIFrameElement | null;
		},
		getDoc(): Document | null {
			const f = this.frameEl;
			return (f && f.contentDocument) || null;
		},
		toast(msg: string, kind: string) {
			const id = Date.now() + Math.random();
			this.toasts.push({ id, msg, kind });
			clearTimeout(toastTimer as ReturnType<typeof setTimeout>);
			toastTimer = setTimeout(() => {
				this.toasts = [];
			}, 4000);
		},
		markChanged() {
			this.hasUnsaved = true;
			this.version++;
			const doc = this.getDoc();
			this.elementCount = doc && doc.body ? doc.body.querySelectorAll("*").length : 0;
			this.scheduleAutosave();
			this.scheduleDraft();
		},
		pushUndo() {
			const s = this.snapshot();
			if (s == null) return;
			if (undoStack[undoStack.length - 1] !== s) undoStack.push(s);
			if (undoStack.length > 50) undoStack.shift();
			redoStack.length = 0;
			this.canUndo = true;
			this.canRedo = false;
		},
		snapshot(): string | null {
			const doc = this.getDoc();
			return doc && doc.body ? doc.body.innerHTML : null;
		},
		restoreBody(html: string) {
			const doc = this.getDoc();
			if (!doc || !doc.body) return;
			doc.body.innerHTML = html;
			hoverEl = null;
			this.clearSelection();
			this.markChanged();
		},
		doUndo() {
			if (!undoStack.length) return;
			if (this.mode === "editing") this.exitTextEdit();
			const current = this.snapshot();
			const prev = undoStack.pop() as string;
			if (current != null) redoStack.push(current);
			this.restoreBody(prev);
			this.canUndo = undoStack.length > 0;
			this.canRedo = true;
		},
		doRedo() {
			if (!redoStack.length) return;
			if (this.mode === "editing") this.exitTextEdit();
			const current = this.snapshot();
			const next = redoStack.pop() as string;
			if (current != null) undoStack.push(current);
			this.restoreBody(next);
			this.canUndo = true;
			this.canRedo = redoStack.length > 0;
		},
		injectStyles(doc: Document) {
			if (doc.getElementById("vb-styles")) return;
			const style = doc.createElement("style");
			style.id = "vb-styles";
			style.textContent = [
				".vb-hover { outline: 2px dashed #60a5fa !important; outline-offset: 2px !important; cursor: pointer !important; }",
				".vb-selected { outline: 2px solid #3b82f6 !important; outline-offset: 2px !important; }",
				".vb-editing { outline: 2px solid #10b981 !important; outline-offset: 2px !important; cursor: text !important; }",
			].join("\n");
			if (doc.head) doc.head.appendChild(style);
		},
		handleFrameLoad() {
			const doc = this.getDoc();
			if (!doc) return;
			undoStack.length = 0;
			redoStack.length = 0;
			this.canUndo = false;
			this.canRedo = false;
			selectedEl = null;
			anchorEl = null;
			hoverEl = null;
			this.mode = "idle";
			this.selKind = "none";
			this.breadcrumb = [];
			this.elementCount = doc.body ? doc.body.querySelectorAll("*").length : 0;
			this.injectStyles(doc);
			doc.addEventListener("click", (e) => this.onFrameClick(e as MouseEvent), true);
			doc.addEventListener("dblclick", (e) => this.onFrameDblClick(e as MouseEvent), true);
			doc.addEventListener("auxclick", (e) => {
				e.preventDefault();
				e.stopPropagation();
			}, true);
			doc.addEventListener("submit", (e) => e.preventDefault(), true);
			doc.addEventListener("mouseover", (e) => this.onFrameHover(e as MouseEvent));
			doc.addEventListener("mouseout", (e) => this.onFrameOut(e as MouseEvent));
			doc.addEventListener("input", () => this.onFrameInput());
			doc.addEventListener("keydown", (e) => this.handleKeys(e as KeyboardEvent, true));
			doc.addEventListener("selectionchange", () => this.onFrameSelectionChange());
		},
		resolveSelectable(target: EventTarget | null): Element | null {
			const doc = this.getDoc();
			if (!doc || !doc.body) return null;
			let el = target && (target as Node).nodeType === 1 ? (target as Element) : (target as Node)?.parentElement || null;
			while (el && el !== doc.body && el !== doc.documentElement) {
				if (BLOCKED_TAGS.has(el.tagName) || el.namespaceURI === "http://www.w3.org/2000/svg") {
					el = el.parentElement;
					continue;
				}
				return el;
			}
			return null;
		},
		resolveTextTarget(el: Element | null): Element | null {
			if (!el || el.tagName === "IMG") return null;
			if (TEXT_TAGS.has(el.tagName)) return el;
			const hasDirectText = Array.from(el.childNodes).some(
				(n) => n.nodeType === Node.TEXT_NODE && (n.textContent || "").trim()
			);
			return hasDirectText ? el : null;
		},
		onFrameClick(e: MouseEvent) {
			e.preventDefault();
			e.stopPropagation();
			if (this.mode === "editing" && selectedEl && selectedEl.contains(e.target as Node)) return;
			const el = this.resolveSelectable(e.target);
			if (this.mode === "editing") this.exitTextEdit();
			if (el) this.selectElement(el);
			else this.clearSelection();
		},
		onFrameDblClick(e: MouseEvent) {
			e.preventDefault();
			e.stopPropagation();
			const el = this.resolveSelectable(e.target);
			const textTarget = this.resolveTextTarget(el);
			if (!textTarget) return;
			if (selectedEl !== textTarget) this.selectElement(textTarget);
			this.enterTextEdit();
		},
		onFrameHover(e: MouseEvent) {
			if (this.mode === "editing") return;
			const el = this.resolveSelectable(e.target);
			if (el === hoverEl) return;
			if (hoverEl) hoverEl.classList.remove("vb-hover");
			hoverEl = el;
			if (hoverEl && hoverEl !== selectedEl) hoverEl.classList.add("vb-hover");
		},
		onFrameOut(e: MouseEvent) {
			const related = (e as MouseEvent & { relatedTarget?: Node | null }).relatedTarget || null;
			if (hoverEl && !(related && hoverEl.contains(related))) {
				hoverEl.classList.remove("vb-hover");
				hoverEl = null;
			}
		},
		onFrameInput() {
			if (this.mode === "editing") this.markChanged();
		},
		onFrameSelectionChange() {
			if (this.mode !== "editing") return;
			const doc = this.getDoc();
			const sel = doc && (doc as Document & { getSelection?: () => Selection | null }).getSelection?.();
			if (sel && sel.rangeCount && !sel.isCollapsed) {
				try {
					savedRange = sel.getRangeAt(0).cloneRange();
				} catch {
					/* ignore */
				}
			}
		},
		selectElement(el: Element) {
			this.clearSelection();
			selectedEl = el;
			this.mode = "selected";
			el.classList.add("vb-selected");
			const anchor = el.closest("a");
			anchorEl = anchor;
			if (el.tagName === "IMG") {
				this.selKind = "image";
				this.imageSrc = el.getAttribute("src") || "";
				this.imageAlt = el.getAttribute("alt") || "";
				this.imageUrlInput = "";
			} else {
				this.selKind = "text";
				this.imageSrc = "";
				this.imageAlt = "";
			}
			if (anchorEl) {
				this.linkTextEditable = anchorEl.children.length === 0;
				this.linkHref = anchorEl.getAttribute("href") || "";
				this.linkText = this.linkTextEditable ? anchorEl.textContent || "" : "";
				this.linkNewTab = anchorEl.getAttribute("target") === "_blank";
			} else {
				this.linkHref = "";
				this.linkText = "";
				this.linkNewTab = false;
			}
			this.newLinkHref = "";
			this.anchorPresent = !!anchorEl;
			this.selectedTag = el.tagName;
			this.isTypable = TEXT_TAGS.has(el.tagName) || (TAG_OPTIONS as string[]).indexOf(el.tagName) >= 0;
			this.buildBreadcrumb();
		},
		clearSelection() {
			if (selectedEl) {
				if (this.mode === "editing") {
					selectedEl.removeAttribute("contenteditable");
					selectedEl.classList.remove("vb-editing");
				}
				selectedEl.classList.remove("vb-selected");
			}
			selectedEl = null;
			anchorEl = null;
			this.anchorPresent = false;
			this.imageSrc = "";
			this.imageAlt = "";
			savedRange = null;
			this.newLinkHref = "";
			this.mode = "idle";
			this.selKind = "none";
			this.breadcrumb = [];
			this.selectedTag = "";
			this.isTypable = false;
		},
		buildBreadcrumb() {
			const doc = this.getDoc();
			const crumbs: Crumb[] = [];
			let el = selectedEl;
			while (el && doc && el !== doc.body && el !== doc.documentElement) {
				crumbs.unshift({ el, label: tagLabel(el) });
				el = el.parentElement;
			}
			this.breadcrumb = crumbs;
		},
		selectCrumb(el: Element) {
			this.selectElement(el);
		},
		enterTextEdit() {
			if (!selectedEl) return;
			this.pushUndo();
			this.mode = "editing";
			selectedEl.classList.add("vb-editing");
			selectedEl.setAttribute("contenteditable", "true");
			(selectedEl as HTMLElement).focus();
		},
		exitTextEdit() {
			if (!selectedEl) {
				this.mode = "idle";
				return;
			}
			selectedEl.removeAttribute("contenteditable");
			selectedEl.classList.remove("vb-editing");
			savedRange = null;
			this.mode = "selected";
		},
		formatDoc(cmd: string) {
			const doc = this.getDoc();
			if (!doc || this.mode !== "editing") return;
			try {
				(doc as Document & { execCommand: (c: string, u: boolean, v?: string | null) => boolean }).execCommand(cmd, false, null);
			} catch {
				/* ignore */
			}
			this.markChanged();
		},
		applyNewLink() {
			const doc = this.getDoc();
			if (!doc || !this.newLinkHref.trim() || !savedRange) return;
			const sel = (doc as Document & { getSelection?: () => Selection | null }).getSelection?.();
			if (!sel) return;
			try {
				sel.removeAllRanges();
				sel.addRange(savedRange);
				(doc as Document & { execCommand: (c: string, u: boolean, v: string) => boolean }).execCommand("createLink", false, this.newLinkHref.trim());
			} catch {
				/* ignore */
			}
			this.newLinkHref = "";
			savedRange = null;
			this.markChanged();
			this.toast("Link added", "success");
		},
		applyLinkEdit() {
			if (!anchorEl) return;
			this.pushUndo();
			anchorEl.setAttribute("href", this.linkHref.trim() || "#");
			if (this.linkNewTab) {
				anchorEl.setAttribute("target", "_blank");
				anchorEl.setAttribute("rel", "noopener");
			} else {
				anchorEl.removeAttribute("target");
				anchorEl.removeAttribute("rel");
			}
			if (this.linkTextEditable && this.linkText !== anchorEl.textContent) {
				anchorEl.textContent = this.linkText;
			}
			this.markChanged();
			this.toast("Link updated", "success");
		},
		removeLink() {
			if (!anchorEl) return;
			this.pushUndo();
			const anchor = anchorEl;
			const wasSelected = selectedEl === anchor;
			while (anchor.firstChild) anchor.parentNode && anchor.parentNode.insertBefore(anchor.firstChild, anchor);
			anchor.remove();
			this.markChanged();
			if (wasSelected) this.clearSelection();
			else {
				anchorEl = null;
				this.anchorPresent = false;
			}
			this.toast("Link removed", "success");
		},
		setImageSrc(url: string) {
			if (!selectedEl || selectedEl.tagName !== "IMG" || !url) return;
			this.pushUndo();
			selectedEl.setAttribute("src", url);
			selectedEl.removeAttribute("srcset");
			this.imageSrc = url;
			this.markChanged();
		},
		applyImageUrl() {
			if (!this.imageUrlInput.trim()) return;
			this.setImageSrc(this.imageUrlInput.trim());
			this.imageUrlInput = "";
			this.toast("Image replaced", "success");
		},
		onAltInput(value: string) {
			if (!selectedEl) return;
			if (!altUndoPushed) {
				this.pushUndo();
				altUndoPushed = true;
			}
			selectedEl.setAttribute("alt", value);
			this.imageAlt = value;
			this.markChanged();
		},
		onAltBlur() {
			altUndoPushed = false;
		},
		async uploadImage(file: File | undefined) {
			if (!file) return;
			if (!file.type.startsWith("image/")) {
				this.toast("Please select an image file", "error");
				return;
			}
			this.uploading = true;
			const fd = new FormData();
			fd.append("file", file);
			try {
				const res = await fetch("/api/assets/upload", { method: "POST", headers: { "x-csrf-token": csrfToken }, body: fd });
				if (!res.ok) throw new Error();
				const data = await res.json();
				const asset = (data && data.asset) || data;
				if (!asset || !asset.url) throw new Error();
				this.userAssets = [asset, ...this.userAssets];
				this.setImageSrc(asset.url);
				this.toast("Image uploaded", "success");
			} catch {
				this.toast("Failed to upload image", "error");
			} finally {
				this.uploading = false;
			}
		},
		deleteSelected() {
			const doc = this.getDoc();
			if (!selectedEl || !doc || !doc.body) return;
			if (selectedEl.parentElement === doc.body && doc.body.children.length <= 1) {
				this.toast("Can't delete the last element on the page", "error");
				return;
			}
			this.pushUndo();
			selectedEl.remove();
			this.markChanged();
			this.clearSelection();
			this.toast("Element deleted — ⌘Z to undo", "info");
		},
		duplicateSelected() {
			if (!selectedEl) return;
			this.pushUndo();
			const clone = selectedEl.cloneNode(true) as Element;
			selectedEl.after(clone);
			this.markChanged();
			this.selectElement(clone);
		},
		moveSelected(dir: string) {
			if (!selectedEl) return;
			const sibling = dir === "up" ? selectedEl.previousElementSibling : selectedEl.nextElementSibling;
			if (!sibling) return;
			this.pushUndo();
			if (dir === "up") sibling.before(selectedEl);
			else sibling.after(selectedEl);
			this.markChanged();
			this.buildBreadcrumb();
		},
		changeTag(newTag: string) {
			const doc = this.getDoc();
			if (!selectedEl || !doc || selectedEl.tagName === newTag) return;
			this.pushUndo();
			const el = doc.createElement(newTag);
			for (const attr of Array.from(selectedEl.attributes)) {
				if (attr.name !== "contenteditable") el.setAttribute(attr.name, attr.value);
			}
			el.innerHTML = selectedEl.innerHTML;
			selectedEl.replaceWith(el);
			this.markChanged();
			this.selectElement(el);
		},
		serializeClean(): string {
			const doc = this.getDoc();
			if (!doc || !doc.documentElement) return this.savedContent;
			const clone = doc.documentElement.cloneNode(true) as HTMLElement;
			clone.querySelectorAll("#vb-styles").forEach((el) => el.remove());
			clone.querySelectorAll("[contenteditable]").forEach((el) => el.removeAttribute("contenteditable"));
			clone.querySelectorAll(".vb-selected, .vb-editing, .vb-hover").forEach((el) => el.classList.remove("vb-selected", "vb-editing", "vb-hover"));
			clone.querySelectorAll('[class=""]').forEach((el) => el.removeAttribute("class"));
			return "<!DOCTYPE html>\n" + clone.outerHTML;
		},
		save(isAuto: boolean) {
			if (this.saving) return;
			this.saving = true;
			const content = this.serializeClean();
			fetch("/" + post.slug + "/edit/" + editToken, {
				method: "POST",
				headers: { "Content-Type": "application/json", "x-csrf-token": csrfToken },
				body: JSON.stringify({ content, slug: post.slug, format: "html" }),
			})
				.then((r) => r.json().then((d) => ({ ok: r.ok, data: d as { updated_at?: string } })))
				.then((res) => {
					this.saving = false;
					if (res.ok) {
						this.savedContent = content;
						this.hasUnsaved = false;
						this.lastSaved = (res.data && res.data.updated_at) || new Date().toISOString();
						try {
							localStorage.removeItem(DRAFT_KEY);
						} catch {
							/* ignore */
						}
						if (!isAuto) this.toast("Changes saved", "success");
					} else {
						this.toast(isAuto ? "Autosave failed — your draft is backed up locally" : "Failed to save changes. Please try again.", "error");
					}
				})
				.catch(() => {
					this.saving = false;
					this.toast(isAuto ? "Autosave failed — your draft is backed up locally" : "Failed to save changes. Please try again.", "error");
				});
		},
		setDevice(mode: string) {
			this.device = mode;
			this.savePrefs();
		},
		toggleAutosave() {
			this.autosave = !this.autosave;
			this.savePrefs();
			this.toast(this.autosave ? "Autosave on — saves 3s after you stop editing" : "Autosave off", "info");
		},
		savePrefs() {
			try {
				localStorage.setItem(PREFS_KEY, JSON.stringify({ deviceMode: this.device, autosave: this.autosave }));
			} catch {
				/* ignore */
			}
		},
		loadPrefs() {
			try {
				const p = JSON.parse(localStorage.getItem(PREFS_KEY) || "{}");
				if (p.deviceMode) this.device = p.deviceMode;
				if (typeof p.autosave === "boolean") this.autosave = p.autosave;
			} catch {
				/* ignore */
			}
		},
		restoreDraft() {
			if (!this.draft) return;
			this.frameDoc = this.draft.content;
			this.draft = null;
			try {
				localStorage.removeItem(DRAFT_KEY);
			} catch {
				/* ignore */
			}
			this.markChanged();
			this.toast("Draft restored — remember to save", "info");
		},
		discardDraft() {
			this.draft = null;
			try {
				localStorage.removeItem(DRAFT_KEY);
			} catch {
				/* ignore */
			}
		},
		scheduleAutosave() {
			clearTimeout(autosaveTimer as ReturnType<typeof setTimeout>);
			if (!this.autosave || !this.hasUnsaved || this.saving) return;
			const v = this.version;
			autosaveTimer = setTimeout(() => {
				if (v === this.version) this.save(true);
			}, 3000);
		},
		scheduleDraft() {
			clearTimeout(draftTimer as ReturnType<typeof setTimeout>);
			if (this.draft || !this.hasUnsaved) return;
			const v = this.version;
			draftTimer = setTimeout(() => {
				if (v !== this.version) return;
				try {
					localStorage.setItem(DRAFT_KEY, JSON.stringify({ content: this.serializeClean(), savedAt: new Date().toISOString() }));
				} catch {
					/* ignore */
				}
			}, 800);
		},
		flushDraftSoon() {
			this.scheduleDraft();
		},
		handleKeys(e: KeyboardEvent, fromFrame: boolean) {
			const mod = e.metaKey || e.ctrlKey;
			const key = e.key.toLowerCase();
			if (mod && key === "s") {
				e.preventDefault();
				if (this.hasUnsaved && !this.saving) this.save(false);
				return;
			}
			if (this.mode !== "editing") {
				if (mod && !e.shiftKey && key === "z") {
					e.preventDefault();
					this.doUndo();
					return;
				}
				if ((mod && e.shiftKey && key === "z") || (mod && key === "y")) {
					e.preventDefault();
					this.doRedo();
					return;
				}
			}
			if (e.key === "Escape") {
				if (this.mode === "editing") this.exitTextEdit();
				else if (this.mode === "selected") this.clearSelection();
				return;
			}
			if ((e.key === "Delete" || e.key === "Backspace") && this.mode === "selected" && !fromFrame) {
				e.preventDefault();
				this.deleteSelected();
				return;
			}
			if ((e.key === "Delete" || e.key === "Backspace") && this.mode === "selected" && fromFrame) {
				const ae = (e.target as Node | null)?.ownerDocument?.activeElement || document.activeElement;
				if (ae && (ae.tagName === "INPUT" || ae.tagName === "TEXTAREA")) return;
				e.preventDefault();
				this.deleteSelected();
			}
		},
		checkDraft() {
			try {
				const raw = localStorage.getItem(DRAFT_KEY);
				if (!raw) return;
				const d = JSON.parse(raw);
				if (d.content && d.content !== post.content && new Date(d.savedAt) > new Date(post.updated_at || 0)) {
					this.draft = { content: d.content, savedAt: d.savedAt };
					try {
						this.draftTime = new Date(d.savedAt).toLocaleString("en-US", { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
					} catch {
						this.draftTime = "";
					}
				} else {
					localStorage.removeItem(DRAFT_KEY);
				}
			} catch {
				/* ignore */
			}
		},
		renderAssets() {
			const grid = document.getElementById("vb-assets");
			if (!grid) return;
			grid.innerHTML = "";
			for (const a of this.userAssets) {
				const btn = document.createElement("button");
				btn.type = "button";
				btn.className = "aspect-square rounded-lg overflow-hidden border-2 border-transparent hover:border-slugpost-500 transition-colors focus:outline-none focus:border-slugpost-500 bg-slate-100";
				btn.title = a.name || "Use this image";
				const img = document.createElement("img");
				img.src = a.url;
				img.alt = a.name || "Asset";
				img.loading = "lazy";
				img.className = "w-full h-full object-cover";
				btn.appendChild(img);
				btn.addEventListener("click", () => this.setImageSrc(a.url));
				grid.appendChild(btn);
			}
		},
		renderTags() {
			const wrap = document.getElementById("vb-tags");
			if (!wrap) return;
			wrap.innerHTML = "";
			for (const tag of TAG_OPTIONS) {
				const btn = document.createElement("button");
				btn.type = "button";
				btn.textContent = tag;
				btn.title = tag === "P" ? "Paragraph" : "Heading " + tag.slice(1);
				btn.className =
					"h-8 flex items-center justify-center rounded-md border text-[11px] font-semibold transition-colors " +
					(this.selectedTag === tag
						? "bg-slugpost-600 border-slugpost-600 text-white"
						: "border-slate-200 text-slate-600 hover:bg-slate-100 hover:border-slate-300");
				btn.addEventListener("click", () => this.changeTag(tag));
				wrap.appendChild(btn);
			}
		},
		refreshPanels() {
			this.renderTags();
		},
		init() {
			this.loadPrefs();
			this.checkDraft();
			this.renderAssets();
			this.renderTags();
			const up = document.getElementById("vb-upload") as HTMLInputElement | null;
			if (up) {
				up.addEventListener("change", () => {
					this.uploadImage(up.files && up.files[0] ? up.files[0] : undefined);
					up.value = "";
				});
			}
			const mq = window.matchMedia("(max-width: 1023px)");
			mq.addEventListener("change", () => {
				/* narrow layouts keep full builder; sidebar scrolls */
			});
			window.addEventListener("keydown", (e: KeyboardEvent) => this.handleKeys(e, false));
			window.addEventListener("beforeunload", (e: BeforeUnloadEvent) => {
				if (this.hasUnsaved) {
					try {
						localStorage.setItem(DRAFT_KEY, JSON.stringify({ content: this.serializeClean(), savedAt: new Date().toISOString() }));
					} catch {
						/* ignore */
					}
					e.preventDefault();
					e.returnValue = "";
				}
			});
		},
	};

	return state;
};
