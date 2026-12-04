// Post view behaviors, ported from slugpost v2 (templates/post_view.templ).
// Loaded synchronously in <head> so the persisted theme applies before
// first paint (no light/dark flash). Everything else is load-gated.
// CSP-safe: external file, no inline script needed.
(function () {
	// 1. Apply persisted theme before paint.
	try {
		var t = localStorage.getItem('slugpost-theme');
		if (t === 'light' || t === 'dark') document.documentElement.setAttribute('data-theme', t);
	} catch (e) {}

	function current() {
		var t = document.documentElement.getAttribute('data-theme');
		if (t) return t;
		return window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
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

	document.addEventListener('scroll', onScroll, { passive: true });
	window.addEventListener('load', function () {
		onScroll();
		var btn = document.getElementById('theme-toggle');
		if (btn) {
			btn.addEventListener('click', function () {
				var next = current() === 'dark' ? 'light' : 'dark';
				document.documentElement.setAttribute('data-theme', next);
				try {
					localStorage.setItem('slugpost-theme', next);
				} catch (e) {}
				setTimeout(syncIcons, 0);
			});
		}
		syncIcons();
		wrapTables();
	});
	document.addEventListener('click', function (e) {
		if (e.target.closest('#theme-toggle')) setTimeout(syncIcons, 0);
	});
})();
