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
		mdPlaceholder:
			'# My Awesome Post\n\nWrite your markdown content here...\n\n- Support for **bold** and *italic*\n- Code blocks with syntax highlighting\n- Tables, lists, and more!',
		htmlPlaceholder:
			'<h1>My Awesome Post</h1>\n\n<p>Write your HTML content here...</p>\n\n<ul>\n  <li>Support for <strong>bold</strong> and <em>italic</em></li>\n</ul>',
		csrfToken: (document.querySelector('meta[name="csrf-token"]') || {}).content || '',
		checkSlug: function () {
			var self = this;
			var s = this.slug.replace(/^-+|-+$/g, '');
			this.slug = s;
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
		fileUpload: function (e) {
			var input = e.target;
			var file = input.files && input.files[0];
			if (!file) return;
			var self = this;
			var reader = new FileReader();
			reader.onload = function (ev) {
				self.content = ev.target.result || '';
				var name = file.name.replace(/\.(md|markdown|txt|html)$/i, '');
				if (!self.slug) {
					self.slug = name
						.toLowerCase()
						.replace(/[^a-z0-9]+/g, '-')
						.replace(/^-+|-+$/g, '');
					self.checkSlug();
				}
				if (/\.html?$/i.test(file.name)) self.format = 'html';
				else if (/\.md$|\.markdown$|\.txt$/i.test(file.name)) self.format = 'markdown';
			};
			reader.readAsText(file);
		},
		publishPost: function () {
			var self = this;
			if (!this.content.trim()) {
				this.error = 'Please enter content.';
				return;
			}
			if (!this.slug.trim()) {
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
				body: JSON.stringify({ content: this.content, slug: this.slug, format: this.format, domain: this.domain }),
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
