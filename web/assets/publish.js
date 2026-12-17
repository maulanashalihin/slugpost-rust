// Publish form logic, ported from slugpost v2 CreatePost.svelte.
// Alpine data function; server config arrives via data attributes so this
// file stays static and CSP-safe (external file, no inline script).
// Runs after DOM parse (script at end of body, before Alpine initializes
// on DOMContentLoaded).
window.publishForm = function () {
	var root = document.querySelector('[data-publish-form]');
	var mainDomain = (root && root.dataset.mainDomain) || window.location.host;
	var defaultDomain = (root && root.dataset.defaultDomain) || '';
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
