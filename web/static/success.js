// Success page logic, ported from slugpost v2 Success.svelte.
// Copy-to-clipboard with check swap. External file (CSP-safe).
window.successPage = function () {
	var root = document.querySelector('[data-success-page]');
	var host = window.location.host;
	return {
		publicUrl: (root && root.dataset.publicUrl) || '/',
		editUrl: (root && root.dataset.editUrl) || '/',
		displayPublic: host + ((root && root.dataset.publicUrl) || '/'),
		displayEdit: host + ((root && root.dataset.editUrl) || '/'),
		copiedField: null,
		copiedTimer: null,
		copy: function (text, field) {
			var self = this;
			function done() {
				self.copiedField = field;
				clearTimeout(self.copiedTimer);
				self.copiedTimer = setTimeout(function () {
					if (self.copiedField === field) self.copiedField = null;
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
	};
};
