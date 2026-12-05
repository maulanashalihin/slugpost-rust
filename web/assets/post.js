// Post view behaviors, ported from slugpost v2 (templates/post_view.templ).
// Loaded synchronously in <head> so the persisted theme applies before
// first paint (no light/dark flash). Everything else is load-gated.
// CSP-safe: external file, no inline script needed.
(function () {
	// 1. Theme: single source of truth shared with the shell (theme.js):
	// localStorage key "slugpost-theme" + `dark` class on <html>.
	// No OS media queries in CSS — this script owns light/dark fully,
	// so a stored choice follows the reader across post and app pages.
	var THEME_KEY = 'slugpost-theme';
	function osDark() {
		try {
			return window.matchMedia('(prefers-color-scheme: dark)').matches;
		} catch (e) { return false; }
	}
	function apply(mode) {
		document.documentElement.classList.toggle('dark', mode === 'dark');
		try { document.documentElement.style.colorScheme = mode; } catch (e) {}
	}
	// Apply persisted theme before paint (no flash). One-time import
	// from the boilerplate key "fondasi-theme", then it is forgotten.
	var mode = null;
	try {
		mode = localStorage.getItem(THEME_KEY);
		if (mode !== 'dark' && mode !== 'light') {
			var legacy = localStorage.getItem('fondasi-theme');
			if (legacy === 'dark' || legacy === 'light') {
				mode = legacy;
				try { localStorage.setItem(THEME_KEY, mode); } catch (e2) {}
			} else {
				mode = osDark() ? 'dark' : 'light';
			}
		}
	} catch (e) {
		mode = osDark() ? 'dark' : 'light';
	}
	apply(mode);

	function current() {
		return document.documentElement.classList.contains('dark') ? 'dark' : 'light';
	}

	// Theme flip: delegated at document level so it works the instant
	// the script runs — never gated on window load (a slow/hung
	// subresource must not leave the button dead).
	function toggleTheme() {
		var next = current() === 'dark' ? 'light' : 'dark';
		apply(next);
		try { localStorage.setItem(THEME_KEY, next); } catch (e) {}
		syncIcons();
	}

	// 2. Reading progress bar.
	function onScroll() {
		var bar = document.getElementById('progress-bar');
		if (!bar) return;
		var h = document.documentElement;
		var scrolled = h.scrollTop;
		var total = h.scrollHeight - h.clientHeight;
		bar.style.width = (total > 0 ? (scrolled / total) * 100 : 0) + '%';
	}

	// 3. Sun/moon icon sync.
	function syncIcons() {
		var dark = current() === 'dark';
		var sun = document.querySelector('#theme-toggle .sun');
		var moon = document.querySelector('#theme-toggle .moon');
		if (sun && moon) {
			sun.style.display = dark ? 'none' : '';
			moon.style.display = dark ? '' : 'none';
		}
	}

	// 4. Wrap each <table> inside .prose in a horizontal-scroll container
	// so wide tables scroll instead of pushing the article layout
	// to the right on narrow viewports. Idempotent.
	function wrapTables() {
		var prose = document.querySelector('.prose');
		if (!prose) return;
		prose.querySelectorAll('table').forEach(function (table) {
			if (table.parentElement && table.parentElement.classList.contains('table-scroll')) return;
			var wrap = document.createElement('div');
			wrap.className = 'table-scroll';
			table.parentNode.insertBefore(wrap, table);
			wrap.appendChild(table);
		});
	}

	// 5. Editorial drop cap: only a substantial opening paragraph gets one.
	// A one-word / one-line lead (e.g. "mantap") with a 3.4em float looks
	// broken, so gate on plain-text length. CSS targets .prose.dropcap.
	function applyDropcap() {
		var prose = document.querySelector('.prose');
		if (!prose || prose.classList.contains('dropcap')) return;
		// Clean site theme is doc-style: never a drop cap.
		if (document.documentElement.dataset.site === 'clean') return;
		var first = null;
		for (var i = 0; i < prose.children.length; i++) {
			if (prose.children[i].tagName === 'P') { first = prose.children[i]; break; }
		}
		if (!first) return;
		var text = (first.textContent || '').trim();
		if (text.length >= 120) prose.classList.add('dropcap');
	}

	// 6. Follow OS theme changes while the user has no manual override.
	try {
		var mq = window.matchMedia('(prefers-color-scheme: dark)');
		var onSchemeChange = function () {
			var manual = null;
			try { manual = localStorage.getItem(THEME_KEY); } catch (e) {}
			if (manual !== 'dark' && manual !== 'light') {
				apply(osDark() ? 'dark' : 'light');
				syncIcons();
			}
		};
		if (mq.addEventListener) mq.addEventListener('change', onSchemeChange);
		else if (mq.addListener) mq.addListener(onSchemeChange);
	} catch (e) {}

	document.addEventListener('scroll', onScroll, { passive: true });
	// Sync icons/tables/dropcap as soon as the DOM is ready so the
	// correct sun/moon shows before images finish loading.
	document.addEventListener('DOMContentLoaded', function () {
		syncIcons();
		wrapTables();
		applyDropcap();
	});
	window.addEventListener('load', function () {
		onScroll();
		syncIcons();
		wrapTables();
		applyDropcap();
	});
	document.addEventListener('click', function (e) {
		var t = e.target;
		if (t && t.closest && t.closest('#theme-toggle')) toggleTheme();
	});

	// 7. View-count beacon: edge-cached pages never reach origin, so the
	// server cannot count renders — the client reports one view per
	// browser per 24h (localStorage timestamp; same-day refresh/revisit
	// is not double-counted); the endpoint itself is per-IP rate limited. On success the cached
	// (stale) count in the HTML is patched with the live number.
	function trackView() {
		var root = document.documentElement;
		var slug = root && root.getAttribute('data-view-slug');
		if (!slug) return;
		var key = 'viewed:' + slug;
		try {
			var last = parseInt(localStorage.getItem(key), 10);
			if (last && Date.now() - last < 24 * 60 * 60 * 1000) return;
			localStorage.setItem(key, String(Date.now()));
		} catch (e) {}
		fetch('/api/views/' + encodeURIComponent(slug), { method: 'POST', keepalive: true })
			.then(function (r) { return r.ok ? r.json() : null; })
			.then(function (d) {
				if (!d || typeof d.view_count !== 'number') return;
				document.querySelectorAll('[data-view-count]').forEach(function (el) {
					el.textContent = d.view_count;
				});
			})
			.catch(function () {});
	}
	if (document.readyState === 'loading') {
		document.addEventListener('DOMContentLoaded', trackView);
	} else {
		trackView();
	}
})();
