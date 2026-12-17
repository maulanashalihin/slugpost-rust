// API key management (port of v2 ApiKey.svelte interaction).
// Server renders the initial state; JS handles generate/revoke/copy.
// External file (CSP-safe).
window.apiKeyPage = function () {
	var root = document.querySelector('[data-api-key-page]');
	return {
		hasKey: (root && root.dataset.hasKey) === 'true',
		newKey: null,
		loading: false,
		error: null,
		copied: false,
		confirmRevoke: false,
		csrfToken: (document.querySelector('meta[name="csrf-token"]') || {}).content || '',
		copyKey: function (text) {
			var self = this;
			function done() {
				self.copied = true;
				setTimeout(function () {
					self.copied = false;
				}, 2000);
			}
			if (navigator.clipboard && navigator.clipboard.writeText) {
				navigator.clipboard.writeText(text).then(done, function () {
					self.error = 'Failed to copy.';
				});
			} else {
				self.error = 'Failed to copy.';
			}
		},
		generate: function () {
			var self = this;
			this.loading = true;
			this.error = null;
			this.newKey = null;
			fetch('/setting/api-key/generate', {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', 'x-csrf-token': this.csrfToken },
			})
				.then(function (r) {
					return r.json().then(function (d) {
						return { ok: r.ok, data: d };
					});
				})
				.then(function (res) {
					self.loading = false;
					if (res.ok && res.data.api_key) {
						self.newKey = res.data.api_key;
						self.hasKey = true;
					} else {
						self.error = (res.data && res.data.error) || 'Failed to generate API key.';
					}
				})
				.catch(function () {
					self.loading = false;
					self.error = 'Network error.';
				});
		},
		revoke: function () {
			var self = this;
			this.loading = true;
			this.error = null;
			fetch('/setting/api-key/revoke', {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', 'x-csrf-token': this.csrfToken },
			})
				.then(function (r) {
					return r.json().then(function (d) {
						return { ok: r.ok, data: d };
					});
				})
				.then(function (res) {
					self.loading = false;
					if (res.ok) {
						self.hasKey = false;
						self.newKey = null;
						self.confirmRevoke = false;
					} else {
						self.error = (res.data && res.data.error) || 'Failed to revoke API key.';
					}
				})
				.catch(function () {
					self.loading = false;
					self.error = 'Network error.';
				});
		},
		revokeToken: function (id) {
			var self = this;
			this.loading = true;
			this.error = null;
			fetch('/setting/api-key/tokens/' + id + '/revoke', {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', 'x-csrf-token': this.csrfToken },
			})
				.then(function (r) {
					return r.json().then(function (d) {
						return { ok: r.ok, data: d };
					});
				})
				.then(function (res) {
					self.loading = false;
					if (res.ok) {
						window.location.reload();
					} else {
						self.error = (res.data && res.data.error) || 'Failed to revoke token.';
					}
				})
				.catch(function () {
					self.loading = false;
					self.error = 'Network error.';
				});
		},
		init: function () {
			var self = this;
			fetch('/setting/api-key/status')
				.then(function (r) {
					return r.json();
				})
				.then(function (data) {
					if (data && typeof data.has_api_key === 'boolean') self.hasKey = data.has_api_key;
				})
				.catch(function () {});
		},
	};
};
