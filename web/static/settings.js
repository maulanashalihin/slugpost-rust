// Post settings logic, ported from slugpost v2 PostSettings.svelte.
// Alpine data; server config arrives via data attributes (CSP-safe).
// Loaded with defer: runs before Alpine initializes on DOMContentLoaded.
window.settingsPage = function () {
	var root = document.querySelector('[data-settings-page]');
	var post = JSON.parse((root && root.dataset.post) || '{}');
	var editToken = (root && root.dataset.editToken) || '';
	var mainDomain = (root && root.dataset.mainDomain) || window.location.host;
	var editUrl = (root && root.dataset.editUrl) || '';
	var originalVisibility = (root && root.dataset.originalVisibility) || 'public';
	var hasPassword = (root && root.dataset.hasPassword) === 'true';
	return {
		post: post,
		editToken: editToken,
		editUrl: editUrl,
		publicUrl: post.domain ? 'https://' + post.domain + '/' + post.slug : '/' + post.slug,
		mainDomain: mainDomain,
		hasPassword: hasPassword,
		csrfToken: (document.querySelector('meta[name="csrf-token"]') || {}).content || '',
		form: {
			slug: post.slug || '',
			title: post.title || '',
			description: post.description || '',
			thumbnail: post.thumbnail || '',
			body_font: post.body_font || '',
			visibility: originalVisibility,
			password: '',
			domain: post.domain || '',
		},
		originalVisibility: originalVisibility,
		saving: false,
		moving: false,
		isClaimed: (root && root.dataset.isClaimed) === 'true',
		deleting: false,
		error: null,
		success: null,
		successTimer: null,
		showDelete: false,
		deleteConfirm: '',
		copied: null,
		thumb: { open: false, tab: 'assets', assets: [], selected: '', q: '', uploading: false, url: '' },
		checking: false,
		slugAvailable: post.slug ? true : null,
		slugMessage: '',
		slugTimer: null,
		get slugChanged() {
			return this.form.slug !== post.slug;
		},
		get domainChanged() {
			return this.form.domain !== (post.domain || '');
		},
		get descOver() {
			return this.form.description.length > 160;
		},
		get showPassword() {
			return this.form.visibility === 'password';
		},
		get switchingAway() {
			return this.originalVisibility === 'password' && this.form.visibility !== 'password';
		},
		get hasChanges() {
			var f = this.form;
			return (
				f.slug !== post.slug ||
				f.title !== post.title ||
				f.description !== (post.description || '') ||
				f.thumbnail !== (post.thumbnail || '') ||
				f.body_font !== (post.body_font || '') ||
				f.visibility !== originalVisibility ||
				(f.visibility === 'password' && f.password !== '' && f.password !== '-') ||
				this.switchingAway ||
				this.domainChanged
			);
		},
		get canSave() {
			return this.hasChanges && !this.saving && !this.moving && this.slugAvailable !== false;
		},
		get displayDomain() {
			return this.form.domain || this.mainDomain;
		},
		get savedFlash() {
			return !!this.success && !this.hasChanges;
		},
		get canDeleteConfirm() {
			return this.deleteConfirm === post.slug;
		},
		domSelected: function (v) {
			return this.form.domain === v;
		},
		fmtViews: function (n) {
			if (n >= 1000) return (n / 1000).toFixed(1).replace(/\.0$/, '') + 'k';
			return String(n);
		},
		rel: function (ts) {
			var t = Date.parse(String(ts).replace(' ', 'T') + 'Z');
			if (isNaN(t)) return String(ts);
			var diff = Date.now() - t;
			var days = Math.floor(diff / 86400000);
			if (days === 0) return 'today';
			if (days === 1) return 'yesterday';
			if (days < 30) return days + ' days ago';
			if (days < 365) return Math.floor(days / 30) + ' months ago';
			return Math.floor(days / 365) + ' years ago';
		},
		copyEdit: function () {
			var self = this;
			var done = function () {
				self.copied = 'edit';
				setTimeout(function () {
					if (self.copied === 'edit') self.copied = null;
				}, 2000);
			};
			if (navigator.clipboard && navigator.clipboard.writeText) {
				navigator.clipboard.writeText(this.editUrl).then(done, function () {});
			}
		},
		pickThumbnail: function () {
			this.thumb.open = true;
			this.thumb.tab = 'assets';
			this.thumb.selected = '';
			this.thumb.url = this.form.thumbnail || '';
			this.loadThumbAssets();
			var self = this;
			setTimeout(function () {
				var fi = document.getElementById('thumb-file');
				if (fi && !fi.dataset.wired) {
					fi.dataset.wired = '1';
					fi.addEventListener('change', function () {
						if (fi.files && fi.files[0]) self.uploadThumbFile(fi.files[0]);
						fi.value = '';
					});
				}
			}, 0);
		},
		closePicker: function () {
			this.thumb.open = false;
			this.thumb.selected = '';
		},
		loadThumbAssets: function () {
			var self = this;
			fetch('/api/assets')
				.then(function (r) {
					return r.json();
				})
				.then(function (data) {
					self.thumb.assets = (data && data.assets) || [];
					self.renderThumbGrid();
				})
				.catch(function () {});
		},
		renderThumbGrid: function () {
			var self = this;
			var grid = document.getElementById('thumb-grid');
			if (!grid) return;
			var q = this.thumb.q.trim().toLowerCase();
			var html = '';
			this.thumb.assets.forEach(function (a) {
				if (q && (a.name + ' ' + a.mime_type).toLowerCase().indexOf(q) === -1) return;
				var sel = self.thumb.selected === a.url;
				html +=
					'<button type="button" data-thumb-url="' +
					a.url.replace(/&/g, '&amp;').replace(/"/g, '&quot;') +
					'" class="relative aspect-square rounded-xl overflow-hidden border-2 transition-all ' +
					(sel
						? 'border-slugpost-500 ring-2 ring-slugpost-500/30'
						: 'border-transparent hover:border-neutral-300 dark:hover:border-neutral-600') +
					'"><img src="' +
					a.url.replace(/&/g, '&amp;').replace(/"/g, '&quot;') +
					'" alt="" loading="lazy" class="w-full h-full object-cover"/></button>';
			});
			grid.innerHTML = html;
			grid.querySelectorAll('[data-thumb-url]').forEach(function (btn) {
				btn.onclick = function () {
					self.thumb.selected = btn.getAttribute('data-thumb-url') || '';
					self.renderThumbGrid();
				};
			});
		},
		useThumbUrl: function () {
			var u = this.thumb.url.trim();
			if (!u) return;
			this.form.thumbnail = u;
			this.closePicker();
		},
		confirmThumb: function () {
			if (!this.thumb.selected) return;
			this.form.thumbnail = this.thumb.selected;
			this.closePicker();
		},
		uploadThumbFile: function (file) {
			var self = this;
			if (!file.type || file.type.indexOf('image/') !== 0) return;
			if (file.size > 10 * 1024 * 1024) return;
			if (this.thumb.uploading) return;
			this.thumb.uploading = true;
			var fd = new FormData();
			fd.append('file', file, file.name);
			fetch('/api/upload-thumbnail', {
				method: 'POST',
				headers: { 'x-csrf-token': this.csrfToken },
				body: fd,
			})
				.then(function (r) {
					return r.json().then(function (d) {
						return { ok: r.ok, data: d };
					});
				})
				.then(function (res) {
					self.thumb.uploading = false;
					if (res.ok && res.data.success) {
						self.form.thumbnail = res.data.url;
						self.closePicker();
					}
				})
				.catch(function () {
					self.thumb.uploading = false;
				});
		},
		slugInput: function () {
			this.form.slug = this.form.slug
				.toLowerCase()
				.replace(/[^a-z0-9-]/g, '-')
				.replace(/-+/g, '-');
			this.slugAvailable = null;
			this.slugMessage = '';
			var self = this;
			clearTimeout(this.slugTimer);
			this.slugTimer = setTimeout(function () {
				self.checkSlug();
			}, 450);
		},
		checkSlug: function () {
			var self = this;
			// Trimmed copy for the check only — never write it back while
			// typing: stripping a trailing '-' here eats the hyphen the
			// user just typed if they pause before the next word.
			// Edge hyphens are normalized on save instead.
			var slug = this.form.slug.replace(/^-+|-+$/g, '').trim();
			if (!slug) {
				this.slugAvailable = false;
				this.slugMessage = 'Slug cannot be empty.';
				return;
			}
			if (!/^[a-z0-9-]+$/.test(slug)) {
				this.slugAvailable = false;
				this.slugMessage = 'Only lowercase letters, numbers, and hyphens.';
				return;
			}
			if (slug === post.slug) {
				this.slugAvailable = true;
				this.slugMessage = '';
				return;
			}
			this.checking = true;
			fetch('/api/check-slug/' + encodeURIComponent(slug))
				.then(function (r) {
					return r.json();
				})
				.then(function (data) {
					self.checking = false;
					self.slugAvailable = data.available;
					self.slugMessage = data.available ? '' : data.message;
				})
				.catch(function () {
					self.checking = false;
					self.slugAvailable = false;
					self.slugMessage = 'Error checking slug.';
				});
		},
		moveDomain: function () {
			var self = this;
			if (!this.domainChanged) return Promise.resolve(true);
			this.moving = true;
			this.error = null;
			return fetch('/api/posts/' + post.id + '/domain', {
				method: 'PUT',
				headers: { 'X-XSRF-TOKEN': this.csrfToken, 'Content-Type': 'application/json', 'x-csrf-token': this.csrfToken },
				body: JSON.stringify({ domain: this.form.domain }),
			})
				.then(function (r) {
					return r.json().then(function (d) {
						return { ok: r.ok, data: d };
					});
				})
				.then(function (res) {
					self.moving = false;
					if (res.ok && res.data.success) {
						post.domain = self.form.domain;
						return true;
					}
					self.error = (res.data && res.data.error) || 'Failed to move post.';
					self.form.domain = post.domain || '';
					return false;
				})
				.catch(function () {
					self.moving = false;
					self.error = 'Network error.';
					self.form.domain = post.domain || '';
					return false;
				});
		},
		save: function () {
			var self = this;
			if (!this.canSave) return;
			this.saving = true;
			this.error = null;
			this.success = null;
			var self2 = this;
			this.moveDomain().then(function (moved) {
				if (!moved) {
					self2.saving = false;
					return;
				}
				var body = {
					slug: self2.form.slug.replace(/^-+|-+$/g, ''),
					title: self2.form.title,
					description: self2.form.description,
					thumbnail: self2.form.thumbnail,
					body_font: self2.form.body_font,
					visibility: self2.form.visibility,
				};
				if (self2.form.visibility === 'password' && self2.form.password && self2.form.password !== '-') {
					body.password = self2.form.password;
				} else if (self2.switchingAway) {
					body.password = '-';
				}
				fetch('/' + post.slug + '/settings/' + editToken, {
					method: 'POST',
					headers: { 'Content-Type': 'application/json', 'x-csrf-token': self2.csrfToken },
					body: JSON.stringify(body),
				})
					.then(function (r) {
						return r.json().then(function (d) {
							return { ok: r.ok, data: d };
						});
					})
					.then(function (res) {
						self2.saving = false;
						if (res.ok && res.data.success) {
							self2.success = 'Settings saved.';
							self2.originalVisibility = self2.form.visibility;
							self2.form.password = '';
							self2.hasPassword = self2.form.visibility === 'password';
							clearTimeout(self2.successTimer);
							self2.successTimer = setTimeout(function () {
								if (self2.success === 'Settings saved.') self2.success = null;
							}, 3000);
							if (res.data.new_slug && res.data.new_slug !== post.slug) {
								window.location.href = '/' + res.data.new_slug + '/settings/' + editToken;
							}
						} else {
							self2.error = (res.data && res.data.error) || 'Failed to save settings.';
						}
					})
					.catch(function () {
						self2.saving = false;
						self2.error = 'Network error. Please try again.';
					});
			});
		},
		remove: function () {
			var self = this;
			if (this.deleteConfirm !== post.slug || this.deleting) return;
			this.deleting = true;
			this.error = null;
			fetch('/api/posts/' + post.id + '/delete', { method: 'POST', headers: { 'x-csrf-token': this.csrfToken } })
				.then(function (r) {
					return r.json().then(function (d) {
						return { ok: r.ok, data: d };
					});
				})
				.then(function (res) {
					if (res.ok && res.data.success) {
						window.location.href = '/my-posts';
					} else {
						self.error = (res.data && res.data.error) || 'Failed to delete post.';
						self.deleting = false;
					}
				})
				.catch(function () {
					self.error = 'Network error. Please try again.';
					self.deleting = false;
				});
		},
		openDelete: function () {
			this.deleteConfirm = '';
			this.showDelete = true;
		},
		closeDelete: function () {
			if (this.deleting) return;
			this.showDelete = false;
			this.deleteConfirm = '';
		},
		init: function () {
			var self = this;
			window.addEventListener('keydown', function (e) {
				if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's') {
					e.preventDefault();
					self.save();
				}
			});
			window.addEventListener('beforeunload', function (e) {
				if (self.hasChanges) {
					e.preventDefault();
					e.returnValue = '';
				}
			});
		},
	};
};
