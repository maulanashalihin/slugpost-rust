// Landing behaviors, ported from slugpost v2 (templates/index.templ).
// Runs after DOM parse (script at end of body, no defer needed).
// CSP-safe: external file, no inline script needed.
(function () {
	var reveals = document.querySelectorAll('.reveal');
	if (reveals.length) {
		if (!('IntersectionObserver' in window)) {
			reveals.forEach(function (el) {
				el.classList.add('visible');
			});
		} else {
			var observer = new IntersectionObserver(
				function (entries) {
					entries.forEach(function (entry) {
						if (entry.isIntersecting) {
							entry.target.classList.add('visible');
							observer.unobserve(entry.target);
						}
					});
				},
				{ threshold: 0.1, rootMargin: '0px 0px -50px 0px' },
			);
			reveals.forEach(function (el) {
				observer.observe(el);
			});
		}
	}

	// Hero dynamic format text — cycles "markdown" <-> "HTML"
	// every 3s with a fade+slide.
	var el = document.getElementById('dynamic-format');
	if (el) {
		if (window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;
		var formats = ['markdown', 'HTML', 'builder'];
		var i = 0;
		setInterval(function () {
			i = (i + 1) % formats.length;
			el.style.opacity = '0';
			el.style.transform = 'translateY(10px)';
			setTimeout(function () {
				el.textContent = formats[i];
				el.style.opacity = '1';
				el.style.transform = 'translateY(0)';
			}, 400);
		}, 3000);
	}
})();
