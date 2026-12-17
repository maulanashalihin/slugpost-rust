// Publish form logic, ported from slugpost v2 CreatePost.svelte.
// Alpine data function; server config arrives via data attributes so this
// file stays static and CSP-safe (external file, no inline script).
// Runs after DOM parse (script at end of body, before Alpine initializes
// on DOMContentLoaded).
window.publishForm = function () {
	var root = document.querySelector('[data-publish-form]');
	var mainDomain = (root && root.dataset.mainDomain) || window.location.host;
	var defaultDomain = (root && root.dataset.defaultDomain) || '';
	var hasUser = !!root && root.dataset.hasUser === 'true';
	var skillUrl = window.location.protocol + '//' + mainDomain + '/public/skills/slugpost-landing/SKILL.md';
	var aiAbort = null;
	var aiUndoTimer = null;
	var aiUndoSnapshot = null;
	var aiRange = null;
	return {
		mainDomain: mainDomain,
		domain: defaultDomain,
		format: 'markdown',
		content: '',
		slug: '',
		checking: false,
		slugAvailable: null,
		slugMessage: 'Lowercase letters, numbers, and hyphens only.',
		publishing: false,
		error: null,
		slugTimer: null,
		draggingFile: false,
		dragDepth: 0,
		mdPlaceholder:
			'# My Awesome Post\n\nWrite your markdown content here...\n\n- Support for **bold** and *italic*\n- Code blocks with syntax highlighting\n- Tables, lists, and more!',
		htmlPlaceholder:
			'<h1>My Awesome Post</h1>\n\n<p>Write your HTML content here...</p>\n\n<ul>\n  <li>Support for <strong>bold</strong> and <em>italic</em></li>\n</ul>',
		csrfToken: (document.querySelector('meta[name="csrf-token"]') || {}).content || '',
		hasUser: hasUser,
		aiProviders: [],
		aiProviderId: '',
		aiModel: '',
		aiOpen: false,
		aiGate: false,
		aiInstruction: '',
		aiScopeChars: 0,
		aiLoading: false,
		aiChars: 0,
		showAiUndo: false,
		aiStyleId: '',
		skillPrompt:
			'Build a landing page with this skill: ' +
			skillUrl +
			' — ask me what it\'s for if I didn\'t say, then follow it end to end.',
		skillOpen: false,
		skillCopied: false,
		skillCopyTimer: null,
		// Style cards for HTML generation: compact, original summaries of
		// layout/palette/motion direction (not copied design files).
		aiStyles: [
			{ id: 'cinematic', label: 'Cinematic dark', card: 'Style — cinematic dark: near-black background, one warm amber accent, huge display type, slow fade-and-rise entrances, soft gradient glow, full-bleed hero, wide letter-spaced small-caps labels.' },
			{ id: 'editorial', label: 'Editorial light', card: 'Style — editorial light: warm paper background, ink-black text with one deep accent, serif display type with sans body, strict grid, hairline rules, numbered sections, black primary buttons, motion limited to fades.' },
			{ id: 'playful', label: 'Playful bold', card: 'Style — playful bold: saturated colour blocks, oversized rounded shapes, bouncy easing, sticker-style badges, a scrolling marquee strip, big friendly type.' },
			{ id: 'glass', label: 'Premium glass', card: 'Style — premium glass: deep gradient background with soft colour orbs, frosted glass cards with backdrop-blur and translucent borders, elegant thin typography, gentle glow.' },
			{ id: 'minimal', label: 'Minimal', card: 'Style — minimal: off-white background, single accent colour, abundant whitespace, small-caps labels, hairline dividers, typography does the work, motion limited to subtle fades.' },
		],
		init: function () {
			// Guests have no providers (the endpoint requires auth) —
			// skip the fetch instead of eating a 401 in the console.
			if (this.hasUser) this.loadAiProviders();
		},
		copySkillPrompt: function () {
			var self = this;
			function done() {
				self.skillCopied = true;
				clearTimeout(self.skillCopyTimer);
				self.skillCopyTimer = setTimeout(function () {
					self.skillCopied = false;
				}, 2000);
			}
			if (navigator.clipboard && navigator.clipboard.writeText) {
				navigator.clipboard.writeText(this.skillPrompt).then(done, function () {});
			} else {
				var ta = document.createElement('textarea');
				ta.value = self.skillPrompt;
				document.body.appendChild(ta);
				ta.select();
				try {
					document.execCommand('copy');
					done();
				} catch (e) {}
				document.body.removeChild(ta);
			}
		},
		checkSlug: function () {
			var self = this;
			// Trimmed copy for the check only — never write it back while
			// typing: stripping a trailing '-' here eats the hyphen the
			// user just typed if they pause before the next word.
			// Edge hyphens are normalized at publish time instead.
			var s = this.slug.replace(/^-+|-+$/g, '');
			if (!s || s.length < 2) {
				this.slugAvailable = false;
				this.slugMessage = 'Slug must be at least 2 characters.';
				return;
			}
			if (!/^[a-z0-9-]+$/.test(s)) {
				this.slugAvailable = false;
				this.slugMessage = 'Only lowercase letters, numbers, and hyphens allowed.';
				return;
			}
			this.checking = true;
			var url = '/api/check-slug/' + encodeURIComponent(s) + (this.domain ? '?domain=' + encodeURIComponent(this.domain) : '');
			fetch(url)
				.then(function (r) {
					return r.json();
				})
				.then(function (data) {
					self.checking = false;
					self.slugAvailable = data.available;
					self.slugMessage = data.message;
				})
				.catch(function () {
					self.checking = false;
					self.slugAvailable = false;
					self.slugMessage = 'Error checking slug availability.';
				});
		},
		slugInput: function () {
			this.slug = this.slug
				.toLowerCase()
				.replace(/[^a-z0-9-]/g, '-')
				.replace(/-+/g, '-');
			this.slugAvailable = null;
			var self = this;
			clearTimeout(this.slugTimer);
			this.slugTimer = setTimeout(function () {
				self.checkSlug();
			}, 450);
		},
		domainChanged: function () {
			this.slugAvailable = null;
			this.slugMessage = 'Lowercase letters, numbers, and hyphens only.';
			if (this.slug) this.checkSlug();
		},
		autoSlug: function (text) {
			var m = this.format === 'markdown' ? text.match(/^#\s+(.+)$/m) : text.match(/<h1[^>]*>(.*?)<\/h1>/i);
			var title = m ? m[1].replace(/<[^>]*>?/gm, '') : '';
			if (!title) return;
			this.slug = title
				.trim()
				.toLowerCase()
				.replace(/[^a-z0-9]+/g, '-')
				.replace(/^-+|-+$/g, '');
			this.checkSlug();
		},
		contentInput: function () {
			if (!this.slug) this.autoSlug(this.content);
		},
		// --- AI edit (same /api/ai/rewrite contract as the code editors):
		// buffered streaming, applied once over the captured range, with
		// a snapshot guard so interim edits are never clobbered.
		aiSelectedProvider: function () {
			var list = this.aiProviders || [];
			for (var i = 0; i < list.length; i++) {
				if (list[i].id === this.aiProviderId) return list[i];
			}
			return list[0];
		},
		aiModels: function () {
			var p = this.aiSelectedProvider();
			return (p && p.models) || [];
		},
		aiProviderChanged: function () {
			var p = this.aiSelectedProvider();
			this.aiModel = (p && (p.default_model || (p.models && p.models[0]) || '')) || '';
		},
		loadAiProviders: function () {
			var self = this;
			// Returned so openAi can await a still-pending first load
			// instead of gating on an empty list that simply has not
			// arrived yet (the providers response merges live catalogs
			// server-side and can take a moment on cold cache).
			return fetch('/api/ai/providers')
				.then(function (r) {
					return r.ok ? r.json() : { providers: [] };
				})
				.then(function (data) {
					self.aiProviders = (data && data.providers) || [];
					if (self.aiProviders.length > 0 && !self.aiProviderId) {
						var def = null;
						for (var i = 0; i < self.aiProviders.length; i++) {
							if (self.aiProviders[i].is_default) def = self.aiProviders[i];
						}
						def = def || self.aiProviders[0];
						self.aiProviderId = def.id;
						self.aiModel = def.default_model || (def.models && def.models[0]) || '';
					}
					return self.aiProviders;
				})
				.catch(function () {
					return self.aiProviders;
				});
		},
		focusContent: function (pos) {
			var ta = document.getElementById('content');
			if (!ta) return;
			ta.focus();
			if (typeof pos === 'number') {
				try {
					ta.setSelectionRange(pos, pos);
				} catch (e) {}
			}
		},
		openAi: async function () {
			if (this.aiLoading) return;
			// Guests can never have providers (endpoint requires auth) —
			// gate immediately. Signed-in users get one awaited load so a
			// slow first response doesn't masquerade as "no provider".
			if (this.aiProviders.length === 0 && this.hasUser) {
				await this.loadAiProviders();
			}
			if (this.aiProviders.length === 0) {
				this.aiGate = true;
				return;
			}
			if (!this.aiProviderId) this.aiProviderChanged();
			this.aiInstruction = '';
			var ta = document.getElementById('content');
			var s = ta ? ta.selectionStart : 0;
			var e = ta ? ta.selectionEnd : 0;
			aiRange = s !== null && e !== null && e > s ? { from: s, to: e } : null;
			this.aiScopeChars = aiRange ? aiRange.to - aiRange.from : 0;
			this.aiOpen = true;
			setTimeout(function () {
				var el = document.getElementById('ai-instruction');
				if (el) el.focus();
			}, 50);
		},
		closeAi: function () {
			if (aiAbort) {
				aiAbort.abort();
				aiAbort = null;
			}
			this.aiLoading = false;
			this.aiOpen = false;
		},
		stopAi: function () {
			if (aiAbort) {
				aiAbort.abort();
				aiAbort = null;
			}
			this.aiLoading = false;
		},
		submitAi: async function () {
			var self = this;
			var instruction = this.aiInstruction.trim();
			if (!instruction || this.aiLoading) return;
			// Optional HTML style preset: prepend its direction card so
			// the composed instruction sent to the model is transparent
			// in what it asks for (the user's own text stays intact).
			if (this.format === 'html' && this.aiStyleId) {
				for (var si = 0; si < this.aiStyles.length; si++) {
					if (this.aiStyles[si].id === this.aiStyleId) {
						instruction = 'Build following this style: ' + this.aiStyles[si].card + '\n\nBrief: ' + instruction;
						break;
					}
				}
			}
			var provider = this.aiSelectedProvider();
			if (!provider) return;
			var model = this.aiModel || '';
			if (!model) {
				this.error = 'No model selected. Pick a model for this provider first.';
				return;
			}
			var snapshot = this.content;
			var from = aiRange ? aiRange.from : 0;
			var to = aiRange ? aiRange.to : snapshot.length;
			if (from > snapshot.length) from = snapshot.length;
			if (to > snapshot.length) to = snapshot.length;
			var targetText = snapshot.slice(from, to);
			this.error = '';
			this.aiOpen = false;
			this.aiLoading = true;
			var ctrl = new AbortController();
			aiAbort = ctrl;
			var acc = '';
			var appliedLen = 0;
			var started = false;
			var diverged = false;
			var rafPending = false;
			this.aiChars = 0;
			// Live-apply: streamed text lands in the textarea as it
			// arrives (rAF-coalesced) instead of one buffered apply
			// at the end. If the content diverges from what we last
			// rendered (external edit), stop applying — textarea is
			// readonly while loading, so this is just a safety net.
			var renderLive = function () {
				if (rafPending) return;
				rafPending = true;
				requestAnimationFrame(function () {
					rafPending = false;
					var expected = started ? snapshot.slice(0, from) + acc.slice(0, appliedLen) + snapshot.slice(to) : snapshot;
					if (self.content !== expected) {
						diverged = true;
						ctrl.abort();
						return;
					}
					self.content = snapshot.slice(0, from) + acc + snapshot.slice(to);
					appliedLen = acc.length;
					started = true;
					self.aiChars = acc.length;
					var ta = document.getElementById('content');
					if (ta && document.activeElement === ta) {
						var pos = from + acc.length;
						ta.scrollTop = ta.scrollHeight;
						try { ta.setSelectionRange(pos, pos); } catch (e) {}
					}
				});
			};
			var failed = false;
			var aborted = false;
			try {
				var res = await fetch('/api/ai/rewrite', {
					method: 'POST',
					headers: { 'Content-Type': 'application/json', 'x-csrf-token': this.csrfToken },
					body: JSON.stringify({
						provider_id: provider.id,
						model: model,
						mode: 'improve',
						text: targetText,
						instruction: instruction,
						content_type: this.format,
						intent: 'create',
					}),
					signal: ctrl.signal,
				});
				if (!res.ok || !res.body) throw new Error('request failed');
				var reader = res.body.getReader();
				var decoder = new TextDecoder();
				var buf = '';
				for (;;) {
					var chunk = await reader.read();
					if (chunk.done) break;
					buf += decoder.decode(chunk.value, { stream: true });
					var idx;
					while ((idx = buf.indexOf('\n\n')) >= 0) {
						var frame = buf.slice(0, idx);
						buf = buf.slice(idx + 2);
						var lines = frame.split('\n');
						for (var i = 0; i < lines.length; i++) {
							var line = lines[i].endsWith('\r') ? lines[i].slice(0, -1) : lines[i];
							if (!line.startsWith('data: ')) continue;
							var payload = line.slice(6);
							if (payload === '[DONE]') continue;
							try {
								var ev = JSON.parse(payload);
								if (ev.delta) { acc += ev.delta; renderLive(); }
								else if (ev.error) {
									self.error = String(ev.error);
									failed = true;
								}
							} catch (e) {}
						}
					}
				}
				if (buf.trim().startsWith('data: ')) {
					try {
						var tail = JSON.parse(buf.trim().slice(6));
						if (tail.delta) { acc += tail.delta; renderLive(); }
						else if (tail.error) {
							self.error = String(tail.error);
							failed = true;
						}
					} catch (e) {}
				}
			} catch (e) {
				if (e.name === 'AbortError') aborted = true;
				else {
					this.error = 'AI request failed. Please try again.';
					failed = true;
				}
			}
			if (aiAbort === ctrl) aiAbort = null;
			this.aiLoading = false;
			// Flush any tail the last animation frame missed, then
			// keep whatever was live-applied (partial included) with
			// the undo toast as the safety net.
			if (!diverged && acc.length > appliedLen) {
				var expectedFinal = started ? snapshot.slice(0, from) + acc.slice(0, appliedLen) + snapshot.slice(to) : snapshot;
				if (this.content === expectedFinal) {
					this.content = snapshot.slice(0, from) + acc + snapshot.slice(to);
					appliedLen = acc.length;
				} else {
					diverged = true;
				}
			}
			if (diverged) {
				this.error = 'The content changed while AI was streaming, so live apply stopped. Your edits are kept.';
			}
			var applied = appliedLen > 0;
			if (applied) {
				aiUndoSnapshot = snapshot;
				this.focusContent(from + appliedLen);
			} else if (!failed && !aborted && !diverged) {
				this.error = 'AI returned no text. Please try again.';
			}
			this.aiChars = acc.length;
			if (applied) {
				this.showAiUndo = true;
				if (aiUndoTimer) clearTimeout(aiUndoTimer);
				aiUndoTimer = setTimeout(function () {
					self.showAiUndo = false;
				}, 6000);
			}
			if (!applied) this.focusContent();
		},
		undoAiEdit: function () {
			if (aiUndoSnapshot !== null) {
				this.content = aiUndoSnapshot;
				aiUndoSnapshot = null;
			}
			this.showAiUndo = false;
			if (aiUndoTimer) clearTimeout(aiUndoTimer);
			this.focusContent();
		},
		// Whole-page file drop (hybrid UX): the visible dropzone stays the
		// persistent affordance, but a file drag anywhere over the window
		// shows the overlay and is accepted on release. Only reacts to
		// Files drags — text drags (e.g. selection into the textarea)
		// keep their native behavior untouched.
		dragHasFiles: function (e) {
			var t = e.dataTransfer && e.dataTransfer.types;
			if (!t) return false;
			for (var i = 0; i < t.length; i++) {
				if (t[i] === 'Files') return true;
			}
			return false;
		},
		fileDragEnter: function (e) {
			if (!this.dragHasFiles(e)) return;
			e.preventDefault();
			this.dragDepth++;
			this.draggingFile = true;
		},
		fileDragOver: function (e) {
			if (!this.dragHasFiles(e)) return;
			e.preventDefault();
			this.draggingFile = true;
		},
		fileDragLeave: function (e) {
			if (!this.dragHasFiles(e)) return;
			// Counter, not relatedTarget: crossing child elements fires
			// leave+enter pairs, so the overlay only hides when the drag
			// truly leaves the window.
			this.dragDepth = Math.max(0, this.dragDepth - 1);
			if (!this.dragDepth) this.draggingFile = false;
		},
		fileDrop: function (e) {
			if (!this.dragHasFiles(e)) return;
			e.preventDefault();
			this.dragDepth = 0;
			this.draggingFile = false;
			if (this.publishing) return;
			var files = e.dataTransfer.files;
			if (!files || !files.length) return;
			if (files.length > 1) {
				this.error = 'Drop one file at a time.';
				return;
			}
			this.loadFile(files[0]);
		},
		loadFile: function (file) {
			if (!file) return;
			if (!/\.(md|markdown|txt|html?)$/i.test(file.name)) {
				this.error = 'Unsupported file type. Use .md, .markdown, .txt, or .html.';
				return;
			}
			if (file.size === 0) {
				this.error = 'That file is empty.';
				return;
			}
			var self = this;
			var reader = new FileReader();
			reader.onload = function (ev) {
				self.error = null;
				self.content = ev.target.result || '';
				var name = file.name.replace(/\.(md|markdown|txt|html?)$/i, '');
				if (!self.slug) {
					self.slug = name
						.toLowerCase()
						.replace(/[^a-z0-9]+/g, '-')
						.replace(/^-+|-+$/g, '');
					self.checkSlug();
				}
				if (/\.html?$/i.test(file.name)) self.format = 'html';
				else self.format = 'markdown';
			};
			reader.onerror = function () {
				self.error = 'Could not read that file.';
			};
			reader.readAsText(file);
		},
		fileUpload: function (e) {
			var input = e.target;
			this.loadFile(input.files && input.files[0]);
			input.value = '';
		},
		publishPost: function () {
			var self = this;
			if (!this.content.trim()) {
				this.error = 'Please enter content.';
				return;
			}
			var slug = this.slug.replace(/^-+|-+$/g, '');
			if (!slug) {
				this.error = 'Please enter a URL slug.';
				return;
			}
			if (this.slugAvailable !== true) {
				this.error = 'Please choose an available slug.';
				return;
			}
			this.publishing = true;
			this.error = null;
			fetch('/publish', {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', 'x-csrf-token': this.csrfToken },
				body: JSON.stringify({ content: this.content, slug: slug, format: this.format, domain: this.domain }),
			})
				.then(function (r) {
					return r.json().then(function (d) {
						return { ok: r.ok, data: d };
					});
				})
				.then(function (res) {
					self.publishing = false;
					if (res.ok && res.data.success) {
						window.location.href = '/' + res.data.slug + '/edit/' + res.data.edit_token;
					} else {
						self.error = (res.data && res.data.error) || 'Failed to publish post.';
					}
				})
				.catch(function () {
					self.publishing = false;
					self.error = 'Network error. Please try again.';
				});
		},
	};
};
