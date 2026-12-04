// Assets page (port of v2 assets/Index.svelte interaction).
// Server renders the initial grid; upload/delete re-fetch /api/assets and
// rebuild the grid in place. External file (CSP-safe).
window.assetsPage = function () {
	return {
		query: '',
		error: null,
		busy: false,
		csrfToken: (document.querySelector('meta[name="csrf-token"]') || {}).content || '',
		esc: function (s) {
			return String(s == null ? '' : s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
		},
		init: function () {
			var self = this;
			var dz = document.getElementById('dropzone');
			var input = document.getElementById('file-input');
			if (input) {
				input.addEventListener('change', function () {
					if (input.files && input.files[0]) self.uploadFile(input.files[0]);
					input.value = '';
				});
			}
			if (dz) {
				['dragenter', 'dragover'].forEach(function (ev) {
					dz.addEventListener(ev, function (e) {
						e.preventDefault();
						dz.classList.add('border-slugpost-500', 'bg-slugpost-50', 'dark:bg-slugpost-500/5');
					});
				});
				['dragleave', 'drop'].forEach(function (ev) {
					dz.addEventListener(ev, function (e) {
						e.preventDefault();
						dz.classList.remove('border-slugpost-500', 'bg-slugpost-50', 'dark:bg-slugpost-500/5');
					});
				});
				dz.addEventListener('drop', function (e) {
					var f = e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files[0];
					if (f) self.uploadFile(f);
				});
				dz.addEventListener('keydown', function (e) {
					if ((e.key === 'Enter' || e.key === ' ') && input) input.click();
				});
			}
			document.addEventListener('keydown', function (e) {
				if (e.key === 'Escape') self.closePreview();
			});
			document.querySelectorAll('[data-close-preview]').forEach(function (el) {
				el.addEventListener('click', function () {
					self.closePreview();
				});
			});
			this.wireGrid(document);
			this.applyFilter();
		},
		uploadFile: function (file) {
			var self = this;
			if (!file.type || file.type.indexOf('image/') !== 0) {
				this.error = 'Only image files are supported.';
				return;
			}
			if (file.size > 10 * 1024 * 1024) {
				this.error = 'Image must be under 10 MB.';
				return;
			}
			if (this.busy) return;
			this.busy = true;
			this.error = null;
			this.setBusy(true);
			var fd = new FormData();
			fd.append('file', file, file.name);
			fetch('/api/assets/upload', {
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
					self.busy = false;
					self.setBusy(false);
					if (res.ok && res.data.success) {
						self.refresh();
					} else {
						self.error = (res.data && res.data.error) || 'Upload failed (' + res.status + ').';
					}
				})
				.catch(function () {
					self.busy = false;
					self.setBusy(false);
					self.error = 'Network error.';
				});
		},
		setBusy: function (on) {
			var idle = document.getElementById('drop-idle');
			var busy = document.getElementById('drop-busy');
			if (idle) idle.style.display = on ? 'none' : '';
			if (busy) busy.style.display = on ? 'flex' : 'none';
		},
		cardHtml: function (a) {
			return (
				'<div class="asset-card group relative bg-white dark:bg-neutral-900 rounded-xl overflow-hidden border border-neutral-200 dark:border-neutral-800 transition-all duration-200 hover:border-neutral-300 dark:hover:border-neutral-700 hover:shadow-sm" data-search="' + this.esc((a.name + ' ' + a.mime_type).toLowerCase()) + '" data-id="' + this.esc(a.id) + '" data-url="' + this.esc(a.url) + '" data-name="' + this.esc(a.name) + '">' +
				'<button type="button" data-preview="' + this.esc(a.id) + '" class="block w-full aspect-square overflow-hidden bg-neutral-100 dark:bg-neutral-800 cursor-zoom-in" aria-label="Preview ' + this.esc(a.name) + '">' +
				'<img src="' + this.esc(a.url) + '" alt="" loading="lazy" class="w-full h-full object-cover transition-transform duration-300 group-hover:scale-[1.03]"/>' +
				'</button>' +
				'<button type="button" data-copy="' + this.esc(a.url) + '" class="absolute bottom-2 left-2 h-8 px-2.5 rounded-lg bg-black/60 backdrop-blur-sm text-white text-xs font-medium opacity-0 group-hover:opacity-100 transition-opacity items-center gap-1.5 hover:bg-black/75 flex">Copy URL</button>' +
				'<button type="button" data-del="' + this.esc(a.id) + '" class="absolute top-2 right-2 w-8 h-8 rounded-lg bg-black/60 backdrop-blur-sm text-white opacity-0 group-hover:opacity-100 transition-opacity flex items-center justify-center hover:bg-red-500" aria-label="Delete asset">' +
				'<svg xmlns="http://www.w3.org/2000/svg" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 6h18"/><path d="M19 6v14c0 1-1 2-2 2H7c-1 0-2-1-2-2V6"/><path d="M8 6V4c0-1 1-2 2-2h4c1 0 2 1 2 2v2"/></svg></button>' +
				'<div class="px-2.5 py-2 border-t border-neutral-100 dark:border-neutral-800">' +
				'<p class="text-[11px] text-neutral-600 dark:text-neutral-400 truncate">' + this.esc(a.name) + '</p></div></div>'
			);
		},
		refresh: function () {
			var self = this;
			fetch('/api/assets')
				.then(function (r) {
					return r.json();
				})
				.then(function (data) {
					var grid = document.getElementById('assets-grid');
					var list = (data && data.assets) || [];
					grid.innerHTML = list.map(function (a) {
						return self.cardHtml(a);
					}).join('');
					self.wireGrid(grid);
					self.applyFilter();
					var empty = document.getElementById('assets-empty');
					if (empty) empty.style.display = list.length ? 'none' : '';
					var sw = document.getElementById('assets-search-wrap');
					if (sw) sw.style.display = list.length ? '' : 'none';
				})
				.catch(function () {});
		},
		wireGrid: function (scope) {
			var self = this;
			scope.querySelectorAll('[data-copy]').forEach(function (btn) {
				btn.onclick = function (e) {
					e.stopPropagation();
					self.copyText(btn.getAttribute('data-copy') || '', btn);
				};
			});
			scope.querySelectorAll('[data-del]').forEach(function (btn) {
				btn.onclick = function (e) {
					e.stopPropagation();
					self.askDelete(btn.getAttribute('data-del') || '', btn);
				};
			});
			scope.querySelectorAll('[data-preview]').forEach(function (btn) {
				btn.onclick = function () {
					var card = btn.closest('.asset-card');
					self.openPreview(card ? card.getAttribute('data-url') || '' : '');
				};
			});
		},
		askDelete: function (id, btn) {
			var self = this;
			if (btn.dataset.armed) {
				this.doDelete(id);
				return;
			}
			btn.dataset.armed = '1';
			var old = btn.innerHTML;
			btn.innerHTML = '<span class="text-[11px] font-semibold px-1">Sure?</span>';
			btn.classList.remove('opacity-0');
			setTimeout(function () {
				delete btn.dataset.armed;
				btn.innerHTML = old;
			}, 3000);
		},
		doDelete: function (id) {
			var self = this;
			fetch('/api/assets/' + encodeURIComponent(id), {
				method: 'DELETE',
				headers: { 'x-csrf-token': this.csrfToken },
			})
				.then(function (r) {
					return r.json().then(function (d) {
						return { ok: r.ok, data: d };
					});
				})
				.then(function (res) {
					if (res.ok && res.data.success) {
						self.refresh();
					} else {
						self.error = (res.data && res.data.error) || 'Delete failed.';
					}
				})
				.catch(function () {
					self.error = 'Network error.';
				});
		},
		copyText: function (text, btn) {
			function done() {
				var old = btn.textContent;
				btn.textContent = 'Copied!';
				setTimeout(function () {
					btn.textContent = old;
				}, 1500);
			}
			if (navigator.clipboard && navigator.clipboard.writeText) {
				navigator.clipboard.writeText(text).then(done, function () {});
			} else {
				var ta = document.createElement('textarea');
				ta.value = text;
				document.body.appendChild(ta);
				ta.select();
				try {
					document.execCommand('copy');
					done();
				} catch (e) {}
				document.body.removeChild(ta);
			}
		},
		openPreview: function (url) {
			if (!url) return;
			var m = document.getElementById('preview-modal');
			var img = document.getElementById('preview-img');
			var open = document.getElementById('preview-open');
			var copy = document.getElementById('preview-copy');
			var self = this;
			if (img) img.src = url;
			if (open) open.href = url;
			if (copy) {
				copy.onclick = function () {
					self.copyText(url, copy);
				};
			}
			if (m) {
				m.style.display = 'flex';
				document.body.style.overflow = 'hidden';
			}
		},
		closePreview: function () {
			var m = document.getElementById('preview-modal');
			if (m) m.style.display = 'none';
			document.body.style.overflow = '';
		},
		applyFilter: function () {
			var q = this.query.trim().toLowerCase();
			var visible = 0;
			var total = 0;
			document.querySelectorAll('#assets-grid .asset-card').forEach(function (card) {
				total++;
				var hay = card.getAttribute('data-search') || '';
				var show = !q || hay.indexOf(q) !== -1;
				card.style.display = show ? '' : 'none';
				if (show) visible++;
			});
			var nr = document.getElementById('no-results');
			if (nr) nr.style.display = q && !visible ? '' : 'none';
			var empty = document.getElementById('assets-empty');
			if (empty) empty.style.display = total ? 'none' : '';
		},
	};
};
