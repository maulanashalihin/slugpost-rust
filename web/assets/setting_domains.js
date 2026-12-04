// Custom domain settings (port of v2 CustomDomain.svelte interaction).
// Server renders the initial lists; every mutation re-fetches
// GET /api/domains and rebuilds the four sections in place (same markup as
// the server templates). External file (CSP-safe).
window.settingDomains = function () {
	var root = document.querySelector('[data-setting-domains]');
	var cnameTarget = (root && root.dataset.cnameTarget) || 'cname.slugpost.com';
	return {
		newDomain: '',
		adding: false,
		verifying: null,
		removing: null,
		settingDefault: null,
		error: null,
		success: null,
		successTimer: null,
		cnameTarget: cnameTarget,
		csrfToken: (document.querySelector('meta[name="csrf-token"]') || {}).content || '',
		cnameName: function (host) {
			var parts = host.split('.');
			if (parts.length <= 2) return '@';
			return parts.slice(0, -2).join('.');
		},
		fmtDate: function (ts) {
			var t = Date.parse(String(ts).replace(' ', 'T') + 'Z');
			if (isNaN(t)) return String(ts);
			try {
				return new Date(t).toLocaleDateString();
			} catch (e) {
				return String(ts);
			}
		},
		flash: function (kind, msg) {
			var self = this;
			if (kind === 'error') this.error = msg;
			else this.success = msg;
			clearTimeout(this.successTimer);
			if (kind === 'success') {
				this.successTimer = setTimeout(function () {
					self.success = null;
				}, 4000);
			}
		},
		api: function (path, body) {
			return fetch(path, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', 'x-csrf-token': this.csrfToken },
				body: JSON.stringify(body || {}),
			}).then(function (r) {
				return r.json().then(function (d) {
					return { ok: r.ok, data: d };
				});
			});
		},
		esc: function (s) {
			return String(s == null ? '' : s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
		},
		copy: function (text, btn) {
			var self = this;
			function done() {
				var old = btn.innerHTML;
				btn.innerHTML = '<svg xmlns="http://www.w3.org/2000/svg" width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="text-green-500"><path d="M20 6 9 17l-5-5"/></svg>';
				setTimeout(function () {
					btn.innerHTML = old;
				}, 2000);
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
		addDomain: function () {
			var self = this;
			var host = this.newDomain.trim().toLowerCase();
			if (!host) return;
			this.adding = true;
			this.error = null;
			this.success = null;
			this.api('/api/domains', { domain: host })
				.then(function (res) {
					self.adding = false;
					if (res.ok && res.data.success) {
						self.newDomain = '';
						self.flash('success', 'Added ' + host + '. Add the CNAME and verify when ready.');
						self.refreshList();
					} else {
						self.flash('error', (res.data && res.data.error) || 'Failed to add domain.');
					}
				})
				.catch(function () {
					self.adding = false;
					self.flash('error', 'Network error.');
				});
		},
		verifyDomain: function (host) {
			var self = this;
			this.verifying = host;
			this.error = null;
			this.success = null;
			this.api('/api/domains/verify', { domain: host })
				.then(function (res) {
					self.verifying = null;
					if (res.ok && res.data.success) {
						self.flash('success', host + ' verified! You can now publish posts to it.');
						self.refreshList();
					} else {
						self.flash('error', (res.data && res.data.error) || 'Verification failed. Check the CNAME and SSL mode.');
					}
				})
				.catch(function () {
					self.verifying = null;
					self.flash('error', 'Network error.');
				});
		},
		cancelPending: function (host) {
			var self = this;
			this.api('/api/domains/cancel', { domain: host }).then(function () {
				self.refreshList();
			});
		},
		removeDomain: function (host) {
			var self = this;
			this.removing = host;
			this.error = null;
			this.success = null;
			this.api('/api/domains/remove', { domain: host })
				.then(function (res) {
					self.removing = null;
					if (res.ok && res.data.success) {
						self.flash('success', host + ' removed.');
						self.refreshList();
					} else {
						self.flash('error', (res.data && res.data.error) || 'Failed to remove domain.');
					}
				})
				.catch(function () {
					self.removing = null;
					self.flash('error', 'Network error.');
				});
		},
		setDefault: function (host) {
			var self = this;
			this.settingDefault = host;
			this.error = null;
			this.success = null;
			this.api('/api/domains/default', { domain: host })
				.then(function (res) {
					self.settingDefault = null;
					if (res.ok && res.data.success) {
						self.flash('success', host ? 'Default publication domain set to ' + host + '.' : 'Default reset to the main app.');
						self.refreshList();
					} else {
						self.flash('error', (res.data && res.data.error) || 'Failed to set default.');
					}
				})
				.catch(function () {
					self.settingDefault = null;
					self.flash('error', 'Network error.');
				});
		},
		refreshList: function () {
			var self = this;
			fetch('/api/domains', { headers: { 'x-csrf-token': this.csrfToken } })
				.then(function (r) {
					return r.json();
				})
				.then(function (data) {
					self.renderAll(data);
				})
				.catch(function () {});
		},
		copyBtn: function (value) {
			return (
				'<button type="button" data-copy="' +
				this.esc(value) +
				'" class="shrink-0 p-1.5 rounded text-neutral-400 hover:text-neutral-900 dark:hover:text-white">' +
				'<svg xmlns="http://www.w3.org/2000/svg" width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="14" height="14" x="8" y="8" rx="2" ry="2"/><path d="M4 16c-1-1-2-2-2-4V4a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2"/></svg>' +
				'</button>'
			);
		},
		pendingCard: function (p) {
			var self = this;
			var name = this.cnameName(p.host);
			return (
				'<div class="bg-white dark:bg-neutral-900 rounded-2xl border border-amber-200 dark:border-amber-500/20 overflow-hidden"><div class="p-5 sm:p-6">' +
				'<div class="flex items-center gap-2 mb-4">' +
				'<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="text-amber-600 dark:text-amber-400 shrink-0"><circle cx="12" cy="12" r="10"/><polyline points="12 6 12 12 16 14"/></svg>' +
				'<code class="text-sm font-mono text-neutral-900 dark:text-white font-semibold">' + this.esc(p.host) + '</code>' +
				'<span class="text-xs text-neutral-400 dark:text-neutral-500">expires ' + this.esc(this.fmtDate(p.expires_at)) + '</span></div>' +
				'<div class="mb-4 p-4 rounded-xl bg-neutral-50 dark:bg-neutral-950/50 border border-neutral-200 dark:border-neutral-800">' +
				'<p class="text-xs font-semibold text-neutral-700 dark:text-neutral-300 mb-2">Step 1 — Add a CNAME record</p>' +
				'<div class="grid grid-cols-2 gap-3 text-xs"><div><p class="text-neutral-500 dark:text-neutral-400 mb-1">Name / Host</p>' +
				'<div class="flex items-center gap-1.5"><code class="flex-1 px-2 py-1.5 rounded bg-white dark:bg-neutral-900 border border-neutral-200 dark:border-neutral-800 font-mono text-neutral-900 dark:text-white truncate">' + this.esc(name) + '</code>' + this.copyBtn(name) + '</div></div>' +
				'<div><p class="text-neutral-500 dark:text-neutral-400 mb-1">Target</p>' +
				'<div class="flex items-center gap-1.5"><code class="flex-1 px-2 py-1.5 rounded bg-white dark:bg-neutral-900 border border-neutral-200 dark:border-neutral-800 font-mono text-neutral-900 dark:text-white truncate">' + this.esc(self.cnameTarget) + '</code>' + this.copyBtn(self.cnameTarget) + '</div></div></div>' +
				'<p class="mt-2.5 text-xs text-neutral-500 dark:text-neutral-400">In Cloudflare, set the record to <strong>Proxied (orange cloud)</strong> and SSL mode to <strong>Flexible</strong>.</p></div>' +
				'<div class="p-4 rounded-xl bg-neutral-50 dark:bg-neutral-950/50 border border-neutral-200 dark:border-neutral-800 mb-4">' +
				'<p class="text-xs font-semibold text-neutral-700 dark:text-neutral-300 mb-2">Step 2 — Verify</p>' +
				'<p class="text-xs text-neutral-500 dark:text-neutral-400 mb-2">We\'ll fetch this URL and confirm it returns our token:</p>' +
				'<div class="flex items-center gap-1.5"><code class="flex-1 px-2 py-1.5 rounded bg-white dark:bg-neutral-900 border border-neutral-200 dark:border-neutral-800 font-mono text-xs text-neutral-900 dark:text-white break-all">' + this.esc(p.verify_url) + '</code>' + this.copyBtn(p.verify_url) + '</div></div>' +
				'<div class="flex items-center gap-2 flex-wrap">' +
				'<button type="button" data-verify="' + this.esc(p.host) + '" class="inline-flex items-center gap-2 px-4 py-2 rounded-lg bg-slugpost-600 hover:bg-slugpost-700 text-white text-sm font-medium transition-colors">Verify now</button>' +
				'<button type="button" data-cancel="' + this.esc(p.host) + '" class="inline-flex items-center gap-1.5 px-3 py-2 rounded-lg text-neutral-600 dark:text-neutral-400 hover:bg-neutral-100 dark:hover:bg-neutral-800 text-sm font-medium transition-colors">Cancel</button>' +
				'</div></div></div>'
			);
		},
		verifiedCard: function (d) {
			var badge = d.is_default
				? '<span class="inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-slugpost-100 dark:bg-slugpost-500/15 text-slugpost-700 dark:text-slugpost-300 text-xs font-medium">Default</span>'
				: '';
			var defBtn = d.is_default
				? ''
				: '<button type="button" data-default="' + this.esc(d.host) + '" class="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium text-neutral-700 dark:text-neutral-300 bg-neutral-100 dark:bg-neutral-800 hover:bg-neutral-200 dark:hover:bg-neutral-700 transition-colors">Set as default</button>';
			return (
				'<div class="bg-white dark:bg-neutral-900 rounded-2xl border border-neutral-200 dark:border-neutral-800 p-5 sm:p-6"><div class="flex items-start gap-3">' +
				'<div class="w-9 h-9 rounded-xl bg-green-100 dark:bg-green-500/15 text-green-600 dark:text-green-400 flex items-center justify-center shrink-0">' +
				'<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M12 2a14.5 14.5 0 0 0 0 20 14.5 14.5 0 0 0 0-20"/><path d="M2 12h20"/></svg></div>' +
				'<div class="flex-1 min-w-0"><div class="flex items-center gap-2 flex-wrap">' +
				'<code class="text-sm font-mono text-neutral-900 dark:text-white font-semibold">' + this.esc(d.host) + '</code>' + badge +
				'<a href="https://' + this.esc(d.host) + '" target="_blank" rel="noopener" class="text-neutral-400 hover:text-neutral-900 dark:hover:text-white">↗</a></div>' +
				'<p class="text-xs text-neutral-500 dark:text-neutral-400 mt-1">Verified ' + this.esc(this.fmtDate(d.verified_at)) + '</p>' +
				'<div class="flex items-center gap-2 flex-wrap mt-4">' + defBtn +
				'<button type="button" data-remove="' + this.esc(d.host) + '" class="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium text-red-600 dark:text-red-400 hover:bg-red-50 dark:hover:bg-red-500/10 transition-colors">Remove</button>' +
				'</div></div></div></div>'
			);
		},
		renderAll: function (data) {
			var self = this;
			var domains = (data && data.domains) || [];
			var pending = (data && data.pending) || [];
			var def = (data && data.default_domain) || '';
			var pw = document.getElementById('pending-wrap');
			var vw = document.getElementById('verified-wrap');
			var dw = document.getElementById('default-wrap');
			var ew = document.getElementById('empty-wrap');
			pw.innerHTML = pending.length
				? '<section class="mb-6"><h2 class="text-xs font-semibold uppercase tracking-wider text-neutral-500 dark:text-neutral-400 mb-3">Pending verification</h2><div class="space-y-3">' +
				  pending.map(function (p) {
						return self.pendingCard(p);
				  }).join('') +
				  '</div></section>'
				: '';
			vw.innerHTML = domains.length
				? '<section class="mb-6"><div class="flex items-center justify-between mb-3"><h2 class="text-xs font-semibold uppercase tracking-wider text-neutral-500 dark:text-neutral-400">Verified domains</h2></div><div class="space-y-3">' +
				  domains.map(function (d) {
						return self.verifiedCard(d);
				  }).join('') +
				  '</div></section>'
				: '';
			dw.innerHTML = def
				? '<section class="bg-white dark:bg-neutral-900 rounded-2xl border border-neutral-200 dark:border-neutral-800 p-5 sm:p-6 mb-6"><div class="flex items-center justify-between gap-3"><div><h2 class="text-sm font-semibold text-neutral-900 dark:text-white">Default publication domain</h2><p class="text-xs text-neutral-500 dark:text-neutral-400 mt-0.5">New posts publish to <code class="font-mono">' + this.esc(def) + '</code> by default.</p></div><button type="button" data-default="" class="inline-flex items-center gap-1.5 px-3 py-2 rounded-lg text-xs font-medium text-neutral-700 dark:text-neutral-300 bg-neutral-100 dark:bg-neutral-800 hover:bg-neutral-200 dark:hover:bg-neutral-700 transition-colors">Reset to main app</button></div></section>'
				: '';
			ew.innerHTML = domains.length === 0 && pending.length === 0 ? this.emptyHtml() : '';
			this.wireDynamic(pw);
			this.wireDynamic(vw);
			this.wireDynamic(dw);
		},
		emptyHtml: function () {
			return (
				'<section class="bg-white dark:bg-neutral-900 rounded-2xl border border-neutral-200 dark:border-neutral-800 overflow-hidden"><div class="p-8 sm:p-12 text-center">' +
				'<h2 class="text-base font-semibold text-neutral-900 dark:text-white mb-1.5">No custom domains yet</h2>' +
				'<p class="text-sm text-neutral-500 dark:text-neutral-400 max-w-sm mx-auto">Add a domain above to start publishing posts to your own URL. Each domain gets its own slug namespace.</p>' +
				'</div></section>'
			);
		},
		wireDynamic: function (scope) {
			var self = this;
			scope.querySelectorAll('[data-copy]').forEach(function (btn) {
				btn.onclick = function () {
					self.copy(btn.getAttribute('data-copy') || '', btn);
				};
			});
			scope.querySelectorAll('[data-verify]').forEach(function (btn) {
				btn.onclick = function () {
					self.verifyDomain(btn.getAttribute('data-verify') || '');
				};
			});
			scope.querySelectorAll('[data-cancel]').forEach(function (btn) {
				btn.onclick = function () {
					self.cancelPending(btn.getAttribute('data-cancel') || '');
				};
			});
			scope.querySelectorAll('[data-remove]').forEach(function (btn) {
				btn.onclick = function () {
					self.removeDomain(btn.getAttribute('data-remove') || '');
				};
			});
			scope.querySelectorAll('[data-default]').forEach(function (btn) {
				btn.onclick = function () {
					self.setDefault(btn.getAttribute('data-default') || '');
				};
			});
		},
		init: function () {
			this.wireDynamic(document);
		},
	};
};
