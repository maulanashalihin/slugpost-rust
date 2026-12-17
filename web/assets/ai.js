// AI providers page (port of v2 AIProviders.svelte interaction).
// Preset catalog ships as static data (ai_presets.js); this file handles
// list rendering, the add/edit form, and CRUD. External file (CSP-safe).
window.aiProviders = function () {
	var PRESETS = (typeof window !== 'undefined' && window.AI_PRESETS) || [];
	return {
		providers: [],
		loading: false,
		saving: false,
		error: null,
		success: null,
		successTimer: null,
		showForm: false,
		editingId: null,
		presetId: 'opencode-go-openai',
		presetDesc: '',
		keyUrl: '',
		fname: '',
		fdriver: 'openai',
		fbase: '',
		fkey: '',
		fmodels: [],
		fdefault: '',
		modelInput: '',
		fisDefault: false,
		confirmDelete: null,
		csrfToken: (document.querySelector('meta[name="csrf-token"]') || {}).content || '',
		esc: function (s) {
			return String(s == null ? '' : s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
		},
		findPreset: function (id) {
			for (var i = 0; i < PRESETS.length; i++) if (PRESETS[i].id === id) return PRESETS[i];
			return null;
		},
		flash: function (kind, msg) {
			var self = this;
			if (kind === 'success') this.success = msg;
			else this.error = msg;
			clearTimeout(this.successTimer);
			this.successTimer = setTimeout(function () {
				self.success = null;
			}, 3000);
		},
		api: function (path, method, body) {
			var opts = {
				method: method || 'GET',
				headers: { 'x-csrf-token': this.csrfToken },
			};
			if (body !== undefined) {
				opts.headers['Content-Type'] = 'application/json';
				opts.body = JSON.stringify(body);
			}
			return fetch(path, opts).then(function (r) {
				if (r.status === 204) return { ok: r.ok, data: {} };
				return r.json().then(function (d) {
					return { ok: r.ok, data: d };
				});
			});
		},
		refreshList: function () {
			var self = this;
			this.loading = true;
			this.api('/api/ai/providers', 'GET')
				.then(function (res) {
					self.loading = false;
					if (res.ok) {
						self.providers = (res.data && res.data.providers) || [];
						self.renderList();
					}
				})
				.catch(function () {
					self.loading = false;
				});
		},
		cardHtml: function (p) {
			var badge = p.is_default
				? '<span class="inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-slugpost-100 dark:bg-slugpost-500/15 text-slugpost-700 dark:text-slugpost-300 text-xs font-medium">Default</span>'
				: '';
			var models = (p.models || []).slice(0, 4).map(function (m) {
				return '<code class="px-1.5 py-0.5 rounded bg-neutral-100 dark:bg-neutral-800 font-mono text-[11px] text-neutral-600 dark:text-neutral-400">' + this.esc(m) + '</code>';
			}, this).join('');
			var more = (p.models || []).length > 4 ? '<span class="text-[11px] text-neutral-400">+' + ((p.models || []).length - 4) + ' more</span>' : '';
			return (
				'<div class="bg-white dark:bg-neutral-900 rounded-2xl border border-neutral-200 dark:border-neutral-800 p-5">' +
				'<div class="flex items-start gap-3">' +
				'<div class="w-9 h-9 rounded-xl bg-slugpost-100 dark:bg-slugpost-500/15 text-slugpost-600 dark:text-slugpost-400 flex items-center justify-center shrink-0 font-bold text-sm">' +
				this.esc((p.name || '?').charAt(0).toUpperCase()) + '</div>' +
				'<div class="flex-1 min-w-0"><div class="flex items-center gap-2 flex-wrap">' +
				'<span class="text-sm font-semibold text-neutral-900 dark:text-white truncate">' + this.esc(p.name) + '</span>' + badge + '</div>' +
				'<p class="text-xs text-neutral-500 dark:text-neutral-400 mt-0.5 font-mono truncate">' + this.esc(p.base_url) + ' · ' + this.esc(p.driver) + '</p>' +
				'<div class="flex items-center gap-1.5 flex-wrap mt-2.5">' + models + more + '</div>' +
				'<div class="flex items-center gap-2 flex-wrap mt-4">' +
				(p.is_default ? '' : '<button type="button" data-mkdefault="' + this.esc(p.id) + '" class="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium text-neutral-700 dark:text-neutral-300 bg-neutral-100 dark:bg-neutral-800 hover:bg-neutral-200 dark:hover:bg-neutral-700 transition-colors">Set as default</button>') +
				'<button type="button" data-edit="' + this.esc(p.id) + '" class="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium text-neutral-700 dark:text-neutral-300 bg-neutral-100 dark:bg-neutral-800 hover:bg-neutral-200 dark:hover:bg-neutral-700 transition-colors">Edit</button>' +
				'<button type="button" data-del="' + this.esc(p.id) + '" class="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium text-red-600 dark:text-red-400 hover:bg-red-50 dark:hover:bg-red-500/10 transition-colors">Delete</button>' +
				'</div></div></div></div>'
			);
		},
		renderList: function () {
			var self = this;
			var el = document.getElementById('ai-list');
			var empty = document.getElementById('ai-empty');
			if (!el) return;
			el.innerHTML = this.providers.map(function (p) {
				return self.cardHtml(p);
			}).join('');
			if (empty) empty.style.display = this.providers.length ? 'none' : '';
			el.querySelectorAll('[data-edit]').forEach(function (b) {
				b.onclick = function () {
					self.openEdit(b.getAttribute('data-edit'));
				};
			});
			el.querySelectorAll('[data-del]').forEach(function (b) {
				b.onclick = function () {
					self.confirmDelete = b.getAttribute('data-del');
				};
			});
			el.querySelectorAll('[data-mkdefault]').forEach(function (b) {
				b.onclick = function () {
					self.makeDefault(b.getAttribute('data-mkdefault'));
				};
			});
		},
		renderModels: function () {
			var self = this;
			var wrap = document.getElementById('ai-models');
			if (wrap) {
				wrap.innerHTML = this.fmodels.map(function (m) {
					return '<span class="inline-flex items-center gap-1 px-2 py-1 rounded-lg bg-neutral-100 dark:bg-neutral-800 text-xs font-mono text-neutral-700 dark:text-neutral-300">' + self.esc(m) +
						'<button type="button" data-rmmodel="' + self.esc(m) + '" class="text-neutral-400 hover:text-red-500 transition-colors">×</button></span>';
				}).join('');
				wrap.querySelectorAll('[data-rmmodel]').forEach(function (b) {
					b.onclick = function () {
						self.removeModel(b.getAttribute('data-rmmodel'));
					};
				});
			}
			var sel = document.getElementById('ai-default-model');
			if (sel) {
				sel.innerHTML = this.fmodels.map(function (m) {
					return '<option value="' + self.esc(m) + '"' + (m === self.fdefault ? ' selected' : '') + '>' + self.esc(m) + '</option>';
				}).join('');
			}
			var ps = document.getElementById('ai-preset');
			if (ps && !ps.options.length) {
				ps.innerHTML = PRESETS.map(function (p) {
					return '<option value="' + self.esc(p.id) + '">' + self.esc(p.label) + '</option>';
				}).join('');
				ps.value = this.presetId;
			}
		},
		fillForm: function (p) {
			if (p) {
				this.editingId = p.id;
				var match = null;
				for (var i = 0; i < PRESETS.length; i++) {
					if (PRESETS[i].base_url === p.base_url && PRESETS[i].driver === p.driver) {
						match = PRESETS[i];
						break;
					}
				}
				this.presetId = (match && match.id) || (p.driver === 'anthropic' ? 'custom-anthropic' : 'custom-openai');
				this.fname = p.name;
				this.fdriver = p.driver;
				this.fbase = p.base_url;
				this.fkey = '********';
				this.fmodels = (p.models || []).slice();
				this.fdefault = p.default_model || '';
				this.modelInput = '';
				this.fisDefault = !!p.is_default;
			} else {
				this.editingId = null;
				this.presetId = 'opencode-go-openai';
				this.fname = '';
				this.fdriver = 'openai';
				this.fbase = '';
				this.fkey = '';
				this.fmodels = [];
				this.fdefault = '';
				this.modelInput = '';
				this.fisDefault = this.providers.length === 0;
			}
			this.applyPreset(true);
			this.renderModels();
		},
		applyPreset: function (keepName) {
			var pr = this.findPreset(this.presetId) || this.findPreset('custom-openai');
			if (!pr) return;
			this.fdriver = pr.driver;
			this.presetDesc = pr.description || '';
			this.keyUrl = pr.key_url || '';
			// Editing an existing provider (fillForm passes keepName):
			// keep its stored base/models/default — overwriting them
			// from the preset on every form open silently reset the
			// user's chosen default model and model list on save.
			// Manual preset changes (no keepName) and the add flow
			// (no editingId yet) still autofill from the preset.
			if (pr.id.indexOf('custom-') !== 0 && (!keepName || !this.editingId)) {
				if (!keepName || !this.fname) this.fname = pr.label;
				this.fbase = pr.base_url;
				this.fmodels = (pr.models || []).slice();
				this.fdefault = pr.default_model || '';
			}
			this.renderModels();
			var ps = document.getElementById('ai-preset');
			if (ps) ps.value = this.presetId;
		},
		openAdd: function () {
			this.error = null;
			this.fillForm(null);
			this.showForm = true;
		},
		openEdit: function (id) {
			var self = this;
			var p = null;
			for (var i = 0; i < this.providers.length; i++) {
				if (this.providers[i].id === id) p = this.providers[i];
			}
			if (!p) return;
			this.error = null;
			this.fillForm(p);
			this.showForm = true;
		},
		closeForm: function () {
			this.showForm = false;
			this.editingId = null;
		},
		addModel: function () {
			var m = this.modelInput.trim();
			if (m && this.fmodels.indexOf(m) === -1) {
				this.fmodels.push(m);
				if (!this.fdefault) this.fdefault = m;
			}
			this.modelInput = '';
			this.renderModels();
		},
		removeModel: function (m) {
			this.fmodels = this.fmodels.filter(function (x) {
				return x !== m;
			});
			if (this.fdefault === m) this.fdefault = this.fmodels[0] || '';
			this.renderModels();
		},
		save: function () {
			var self = this;
			if (!this.fname.trim() || !this.fbase.trim()) {
				this.error = 'Name and base URL are required.';
				return;
			}
			if (!this.editingId && !this.fkey.trim()) {
				this.error = 'API key is required when adding a new provider.';
				return;
			}
			this.saving = true;
			this.error = null;
			var body = {
				name: this.fname.trim(),
				driver: this.fdriver,
				base_url: this.fbase.trim().replace(/\/+$/, ''),
				api_key: this.fkey,
				models: this.fmodels,
				default_model: this.fdefault,
				is_default: this.fisDefault,
			};
			var path, method;
			if (this.editingId) {
				path = '/api/ai/providers/' + encodeURIComponent(this.editingId);
				method = 'PUT';
			} else {
				path = '/api/ai/providers';
				method = 'POST';
			}
			this.api(path, method, body)
				.then(function (res) {
					self.saving = false;
					if (!res.ok) throw new Error((res.data && res.data.error) || 'Failed to save provider.');
					self.flash('success', self.editingId ? 'Provider updated.' : 'Provider added.');
					self.showForm = false;
					self.editingId = null;
					return self.refreshList();
				})
				.catch(function (err) {
					self.saving = false;
					self.error = (err && err.message) || 'Something went wrong.';
				});
		},
		remove: function () {
			var self = this;
			var id = this.confirmDelete;
			if (!id) return;
			this.api('/api/ai/providers/' + encodeURIComponent(id), 'DELETE')
				.then(function (res) {
					if (!res.ok && res.status !== 204) throw new Error('Failed to delete provider.');
					self.confirmDelete = null;
					return self.refreshList();
				})
				.catch(function (err) {
					self.error = (err && err.message) || 'Failed to delete provider.';
				});
		},
		makeDefault: function (id) {
			var self = this;
			this.api('/api/ai/providers/' + encodeURIComponent(id) + '/default', 'POST', {})
				.then(function () {
					return self.refreshList();
				})
				.catch(function () {});
		},
		init: function () {
			this.renderModels();
			this.refreshList();
		},
	};
};
