// Profile settings (name/website/avatar). External file (CSP-safe).
window.profileSettings = function () {
	var root = document.querySelector('[data-profile-settings]');
	return {
		form: {
			name: (root && root.dataset.name) || '',
			website: (root && root.dataset.website) || '',
			avatar: (root && root.dataset.avatar) || '',
			theme: (root && root.dataset.theme) || 'paper',
		},
		saving: false,
		uploading: false,
		success: null,
		error: null,
		successTimer: null,
		csrfToken: (document.querySelector('meta[name="csrf-token"]') || {}).content || '',
		flash: function (kind, msg) {
			var self = this;
			if (kind === 'success') this.success = msg;
			else this.error = msg;
			clearTimeout(this.successTimer);
			this.successTimer = setTimeout(function () {
				self.success = null;
			}, 4000);
		},
		save: function () {
			var self = this;
			if (this.saving) return;
			this.saving = true;
			this.error = null;
			this.success = null;
			fetch('/setting/profile', {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', 'x-csrf-token': this.csrfToken },
				body: JSON.stringify({ name: this.form.name, avatar: this.form.avatar, website: this.form.website, theme: this.form.theme }),
			})
				.then(function (r) {
					return r.json().then(function (d) {
						return { ok: r.ok, data: d };
					});
				})
				.then(function (res) {
					self.saving = false;
					if (res.ok && res.data.success) {
						self.flash('success', 'Profile updated.');
					} else {
						self.flash('error', (res.data && res.data.error) || 'Failed to save profile.');
					}
				})
				.catch(function () {
					self.saving = false;
					self.flash('error', 'Network error.');
				});
		},
		init: function () {
			var self = this;
			var fi = document.getElementById('avatar-file');
			if (fi) {
				fi.addEventListener('change', function () {
					if (fi.files && fi.files[0]) self.uploadAvatar(fi.files[0]);
					fi.value = '';
				});
			}
		},
		uploadAvatar: function (file) {
			var self = this;
			if (!file.type || file.type.indexOf('image/') !== 0) {
				this.flash('error', 'Only image files are supported.');
				return;
			}
			if (file.size > 10 * 1024 * 1024) {
				this.flash('error', 'Image must be under 10 MB.');
				return;
			}
			if (this.uploading) return;
			this.uploading = true;
			var fd = new FormData();
			fd.append('file', file, file.name);
			fetch('/api/upload-thumbnail', {
				method: 'POST',
				headers: { 'x-csrf-token': this.csrfToken },
				body: fd,
			})
				.then(function (r) {
					return r.json().then(function (d) {
						return { ok: r.ok, data: d };
					});
				})
				.then(function (res) {
					self.uploading = false;
					if (res.ok && res.data.success) {
						self.form.avatar = res.data.url;
						var img = document.getElementById('avatar-preview');
						if (img) img.src = res.data.url;
						var fb = document.getElementById('avatar-fallback');
						if (fb) fb.style.display = 'none';
						self.save();
					} else {
						self.flash('error', (res.data && res.data.error) || 'Avatar upload failed.');
					}
				})
				.catch(function () {
					self.uploading = false;
					self.flash('error', 'Network error.');
				});
		},
	};
};
