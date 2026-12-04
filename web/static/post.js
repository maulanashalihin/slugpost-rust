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
			try { manual = localStorage.getItem('slugpost-theme'); } catch (e) {}
			if (manual !== 'light' && manual !== 'dark') syncIcons();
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
		applyDropcap();
	});
	document.addEventListener('click', function (e) {
		if (e.target.closest('#theme-toggle')) setTimeout(syncIcons, 0);
	});
})();
