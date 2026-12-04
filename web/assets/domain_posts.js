function normalizeTs(ts) {
	var s = String(ts).replace(' ', 'T');
	if (s && s.charAt(s.length - 1) !== 'Z' && s.indexOf('+') === -1) s += 'Z';
	return s;
}

// Domain posts page: live search + kebab menus + relative dates (same as
// my-posts) plus homepage star toggle. Server renders initial state into
// data attributes; this file only enhances. External file (CSP-safe).
window.domainPosts = function () {
	var root = document.querySelector('[data-domain-posts]');
	var host = (root && root.dataset.host) || '';
	var homepage = (root && root.dataset.homepage) || '';
	return {
		host: host,
		query: '',
		open: null,
		anyVisible: true,
		homepagePostId: homepage,
		settingHomepage: null,
		csrfToken: (document.querySelector('meta[name="csrf-token"]') || {}).content || '',
		toggle: function (id) {
			this.open = this.open === id ? null : id;
		},
		close: function () {
			this.open = null;
		},
		formatViews: function (n) {
			if (n >= 1000) return (n / 1000).toFixed(1).replace(/\.0$/, '') + 'k';
			return String(n);
		},
		formatRel: function (ts) {
			var t = Date.parse(normalizeTs(ts));
			if (isNaN(t)) return String(ts);
			var diff = Date.now() - t;
			var mins = Math.floor(diff / 60000);
			if (mins < 1) return 'just now';
			if (mins < 60) return mins + 'm ago';
			var hours = Math.floor(diff / 3600000);
			if (hours < 24) return hours + 'h ago';
			var days = Math.floor(diff / 86400000);
			if (days < 7) return days + 'd ago';
			try {
				return new Date(t).toLocaleDateString('en-US', { month: 'short', day: 'numeric', year: 'numeric' });
			} catch (e) {
				return String(ts);
			}
		},
		toggleHomepage: function (id) {
			var self = this;
			if (this.settingHomepage) return;
			var isCurrent = this.homepagePostId === id;
			this.settingHomepage = id;
			fetch('/api/domains/homepage', {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', 'x-csrf-token': this.csrfToken },
				body: JSON.stringify({ host: this.host, post_id: isCurrent ? '' : id }),
			})
				.then(function (r) {
					return r.json().then(function (d) {
						return { ok: r.ok, data: d };
					});
				})
				.then(function (res) {
					self.settingHomepage = null;
					if (res.ok && res.data.success) {
						self.homepagePostId = isCurrent ? '' : id;
					}
				})
				.catch(function () {
					self.settingHomepage = null;
				});
		},
		init: function () {
			var self = this;
			document.addEventListener('click', function (e) {
				if (self.open && !e.target.closest('[data-menu]')) self.close();
			});
			document.addEventListener('keydown', function (e) {
				if (e.key === 'Escape') self.close();
			});
			document.querySelectorAll('[data-views]').forEach(function (el) {
				var n = parseInt(el.getAttribute('data-views') || '0', 10);
				el.textContent = self.formatViews(n);
			});
			document.querySelectorAll('[data-rel]').forEach(function (el) {
				el.textContent = self.formatRel(el.getAttribute('data-rel') || '');
			});
			this.applyFilter();
		},
		applyFilter: function () {
			var q = this.query.trim().toLowerCase();
			var visible = 0;
			document.querySelectorAll('#posts-grid .post-card').forEach(function (card) {
				var hay = card.getAttribute('data-search') || '';
				var show = !q || hay.indexOf(q) !== -1;
				card.style.display = show ? '' : 'none';
				if (show) visible++;
			});
			this.anyVisible = visible > 0;
		},
	};
};
