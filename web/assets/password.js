// Password prompt logic, ported from slugpost v2 PasswordPrompt.svelte.
// POSTs to /:slug/password; the server sets a cookie on success and the
// page reloads to show the post content. External file (CSP-safe).
window.passwordForm = function () {
	var root = document.querySelector('[data-password-page]');
	var slug = (root && root.dataset.slug) || '';
	return {
		slug: slug,
		password: '',
		submitting: false,
		error: null,
		csrfToken: (document.querySelector('meta[name="csrf-token"]') || {}).content || '',
		submit: function () {
			var self = this;
			if (!this.password || this.submitting) return;
			this.submitting = true;
			this.error = null;
			fetch('/' + encodeURIComponent(this.slug) + '/password', {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', 'x-csrf-token': this.csrfToken },
				body: JSON.stringify({ password: this.password }),
			})
				.then(function (r) {
					return r.json().then(function (d) {
						return { ok: r.ok, data: d };
					});
				})
				.then(function (res) {
					if (res.ok && res.data.success) {
						window.location.reload();
					} else {
						self.error = (res.data && res.data.error) || 'Incorrect password.';
						self.submitting = false;
					}
				})
				.catch(function () {
					self.error = 'Network error. Please try again.';
					self.submitting = false;
				});
		},
	};
};
