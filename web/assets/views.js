// View-count beacon (Cloudflare-beacon pattern): a tiny synchronous script
// placed before </body> so document.currentScript is available — the slug
// travels on the tag itself, no per-client HTML needed, so edge-cached
// pages stay cacheable. One view per browser per 24h (localStorage
// timestamp); the endpoint is per-IP rate limited. CSP-safe: external
// file, same-origin fetch.
(function () {
	function slug() {
		try {
			var t = document.currentScript;
			if (t && t.dataset && t.dataset.slug) return t.dataset.slug;
		} catch (e) {}
		try {
			var m = location.pathname.replace(/^\/+|\/+$/g, '');
			if (m && m.indexOf('/') === -1) return decodeURIComponent(m);
		} catch (e2) {}
		return null;
	}
	function track(s) {
		var key = 'viewed:' + s;
		try {
			var last = parseInt(localStorage.getItem(key), 10);
			if (last && Date.now() - last < 24 * 60 * 60 * 1000) return;
			localStorage.setItem(key, String(Date.now()));
		} catch (e) {}
		fetch('/api/views/' + encodeURIComponent(s), { method: 'POST', keepalive: true })
			.then(function (r) { return r.ok ? r.json() : null; })
			.then(function (d) {
				if (!d || typeof d.view_count !== 'number') return;
				document.querySelectorAll('[data-view-count]').forEach(function (el) {
					el.textContent = d.view_count;
				});
			})
			.catch(function () {});
	}
	var s = slug();
	if (s) track(s);
})();
