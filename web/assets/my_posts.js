// My Posts page logic, ported from slugpost v2 MyPosts.svelte.
// Server renders cards + badges (exact SVG); this handles live search,
// kebab menus, and view-count formatting. External file (CSP-safe).
window.myPosts = function () {
	return {
		query: '',
		open: null,
		anyVisible: true,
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
		rel: function (ts) {
			var s = String(ts).replace(' ', 'T');
			if (s.charAt(s.length - 1) !== 'Z' && s.indexOf('+') === -1) s += 'Z';
			var t = Date.parse(s);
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
				el.textContent = self.rel(el.getAttribute('data-rel') || '');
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
	/* Alpine calls init() automatically when present on x-data. */
};
