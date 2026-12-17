use sailfish::TemplateSimple;

/// Render a sailfish template (unwraps infallible render).
pub fn s<T: TemplateSimple>(t: T) -> String {
    t.render_once().unwrap()
}

#[derive(TemplateSimple)]
#[template(path = "register.stpl")]
pub struct RegisterT {
    pub top: String,
    pub flash_err: String,
    pub next: String,
}

#[derive(TemplateSimple)]
#[template(path = "admin.stpl")]
pub struct AdminT {
    pub users: Vec<AdminUser>,
    pub total_users: i64,
    pub queue_depth: i64,
    pub pending_count: i64,
    pub held_count: i64,
    pub quarantined_count: i64,
    pub notice_kind: String,
    pub notice: String,
}

#[derive(Clone)]
pub struct ReviewItem {
    pub id: String,
    pub title_or_untitled: String,
    pub excerpt: String,
    pub domain: String,
    pub is_anon: bool,
    pub moderation_status: String,
    pub label: String,
    pub reason: String,
    pub has_verdict: bool,
    pub created_fmt: String,
    pub public_url: String,
}

#[derive(TemplateSimple)]
#[template(path = "admin_review.stpl")]
pub struct AdminReviewT {
    pub items: Vec<ReviewItem>,
    pub has_items: bool,
    pub pending_count: i64,
    pub held_count: i64,
    pub quarantined_count: i64,
    pub notice_kind: String,
    pub notice: String,
    pub csrf: String,
}

#[derive(TemplateSimple)]
#[template(path = "login.stpl")]
pub struct LoginT {
    pub top: String,
    pub flash_err: String,
    pub next: String,
}

#[derive(TemplateSimple)]
#[template(path = "forgot.stpl")]
pub struct ForgotT {
    pub sent: bool,
    pub csrf: String,
    pub email: String,
    pub email_err: String,
}

#[derive(TemplateSimple)]
#[template(path = "reset.stpl")]
pub struct ResetT {
    pub csrf: String,
    pub token: String,
    pub password_err: String,
    pub top: String,
}

#[derive(TemplateSimple)]
#[template(path = "verify.stpl")]
pub struct VerifyT {
    pub err: String,
    pub csrf: String,
    pub sent: bool,
}

#[derive(TemplateSimple)]
#[template(path = "error.stpl")]
pub struct ErrorT {
    pub code: u16,
    pub title: String,
}

#[derive(Clone)]
pub struct AdminUser {
    pub email: String,
    pub role: String,
    pub verified: bool,
}

/// Display identity for the slugpost app shell (port of the Inertia
/// shared `user` prop: name, email, avatar; initial for the fallback chip).
#[derive(Clone)]
pub struct SlugUser {
    pub name: String,
    pub email: String,
    pub avatar: String,
    pub initial: String,
}

impl SlugUser {
    pub fn new(name: String, email: String, avatar: String) -> Self {
        let base = if name.trim().is_empty() { email.clone() } else { name.clone() };
        let initial = base
            .chars()
            .find(|c| c.is_alphanumeric())
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "?".to_string());
        Self { name, email, avatar, initial }
    }
}

#[derive(TemplateSimple)]
#[template(path = "slug_layout.stpl")]
struct SlugLayout {
    title: String,
    csrf: String,
    user: Option<SlugUser>,
    active: String,
    body: String,
}

/// Slugpost app shell (header/nav/user menu/mobile drawer + dark toggle),
/// mirroring SlugPostAppLayout.svelte. `active` marks the current nav item.
pub fn slug_page(csrf: &str, user: Option<SlugUser>, active: &str, body: String) -> String {
    slug_page_with_title(csrf, "SlugPost", user, active, body)
}

pub fn slug_page_with_title(csrf: &str, title: &str, user: Option<SlugUser>, active: &str, body: String) -> String {
    s(SlugLayout { title: title.to_string(), csrf: csrf.to_string(), user, active: active.to_string(), body })
}

#[derive(TemplateSimple)]
#[template(path = "landing.stpl")]
pub struct LandingT;

/// Public essential pages — self-contained SSR ports of v2 templates/*.templ
/// (inline CSS, no shell). About is fully static; legal pages take the
/// "Last updated" date; docs takes the app base URL for curl examples.
#[derive(TemplateSimple)]
#[template(path = "about.stpl")]
pub struct AboutT;

#[derive(TemplateSimple)]
#[template(path = "terms.stpl")]
pub struct TermsT {
    pub updated: String,
}

#[derive(TemplateSimple)]
#[template(path = "privacy.stpl")]
pub struct PrivacyT {
    pub updated: String,
}

#[derive(TemplateSimple)]
#[template(path = "docs.stpl")]
pub struct DocsT {
    pub base_url: String,
}

/// One row on the blog index (front matter of a blog/*.md file).
#[derive(Clone, Default)]
pub struct BlogCard {
    pub slug: String,
    pub title: String,
    pub date: String,
    pub date_display: String,
    pub description: String,
    pub category: String,
    pub has_category: bool,
    /// Build-time thumbnail (`/public/blog-thumbs/<slug>.jpg`, generated
    /// by tools/blog-thumbs.py at deploy). Empty when not generated —
    /// cards then render text-only, never a broken <img>.
    pub thumb: String,
    pub has_thumb: bool,
    pub reading_mins: usize,
}

#[derive(TemplateSimple)]
#[template(path = "blog.stpl")]
pub struct BlogIndexT {
    pub featured: BlogCard,
    pub has_featured: bool,
    pub posts: Vec<BlogCard>,
    pub has_posts: bool,
}

#[derive(TemplateSimple)]
#[template(path = "blog_post.stpl")]
pub struct BlogPostT {
    pub title: String,
    pub date: String,
    pub date_display: String,
    pub description: String,
    pub category: String,
    pub has_category: bool,
    /// Same build-time thumbnail as BlogCard (hero image when present).
    pub thumb: String,
    pub has_thumb: bool,
    pub reading_mins: usize,
    pub has_next: bool,
    pub next_slug: String,
    pub next_title: String,
    pub html_content: String,
    pub code_css: String,
    pub code_css_dark: String,
}

#[derive(TemplateSimple)]
#[template(path = "post_view.stpl")]
pub struct PostViewT {
    pub title: String,
    pub description: String,
    pub has_description: bool,
    pub thumbnail: String,
    pub has_thumbnail: bool,
    pub html_content: String,
    /// Site theme of the author ("paper" default, "clean" variant).
    pub site_theme: String,
    /// Per-post body typeface override ("" = theme default, "sans" = sans).
    pub body_font: String,
    pub code_css: String,
    pub code_css_dark: String,
    pub noindex: bool,
    pub view_count: i64,
    pub created_fmt: String,
    pub created_rfc: String,
    pub updated_fmt: String,
    pub show_updated: bool,
    pub author_name: String,
    pub has_author: bool,
    pub author_website: String,
    pub has_website: bool,
    pub author_initial: String,
    pub og_image: String,
    pub is_default_og: bool,
    pub canonical_url: String,
}

#[derive(TemplateSimple)]
#[template(path = "publish.stpl")]
pub struct PublishT {
    pub main_domain: String,
    pub domains: Vec<String>,
    pub default_domain: String,
    pub show_domains: bool,
    pub has_user: bool,
}

#[derive(TemplateSimple)]
#[template(path = "success.stpl")]
pub struct SuccessT {
    pub slug: String,
    pub edit_token: String,
    pub public_url: String,
    pub edit_url: String,
    pub show_claim: bool,
}

#[derive(TemplateSimple)]
#[template(path = "password.stpl")]
pub struct PasswordT {
    pub slug: String,
    pub csrf: String,
}

#[derive(Clone, serde::Serialize)]
pub struct EditPostPayload {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub title_or_untitled: String,
    pub content: String,    pub format: String,
    pub domain: String,
    pub public_url: String,
    pub view_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(TemplateSimple)]
#[template(path = "edit.stpl")]
pub struct EditT {
    pub post: EditPostPayload,
    pub post_json: String,
    pub edit_token: String,
    pub main_domain: String,
    pub back_href: String,
    pub has_user: bool,
    pub csrf: String,
}

#[derive(TemplateSimple)]
#[template(path = "html_editor.stpl")]
pub struct HtmlEditorT {
    pub post: EditPostPayload,
    pub post_json: String,
    pub slug: String,
    pub edit_token: String,
    pub main_domain: String,
    pub back_href: String,
    pub has_user: bool,
    pub show_claim: bool,
    pub user_initial: String,
    pub csrf: String,
}

#[derive(Clone, serde::Serialize)]
pub struct SettingsPostPayload {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub description: String,
    pub thumbnail: String,
    pub body_font: String,
    pub format: String,
    pub domain: String,
    pub view_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, serde::Serialize)]
pub struct DomainOpt {
    pub value: String,
    pub label: String,
    pub is_main: bool,
    pub is_active: bool,
}

#[derive(TemplateSimple)]
#[template(path = "settings.stpl")]
pub struct SettingsT {
    pub post: SettingsPostPayload,
    pub post_json: String,
    pub edit_token: String,
    pub edit_url: String,
    pub main_domain: String,
    pub is_claimed: bool,
    pub can_delete: bool,
    pub has_user: bool,
    pub visibility: String,
    pub has_password: bool,
    pub domain_options: Vec<DomainOpt>,
    pub show_domain_list: bool,
    pub show_domains: bool,
}

#[derive(Clone, serde::Serialize)]
pub struct MyPostItem {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub title_or_untitled: String,
    pub title_attr: String,
    pub description: String,
    pub desc_or_fallback: String,
    pub thumbnail: String,
    pub format: String,
    pub status: String,
    pub visibility: String,
    pub vis_badge: String,
    pub domain: String,
    pub view_count: i64,
    pub edit_token: String,
    pub public_url: String,
    pub search_text: String,
    pub created_at: String,
    pub updated_at: String,
    pub created_rfc: String,
    pub updated_rfc: String,
    pub updated_rel: String,
}

#[derive(TemplateSimple)]
#[template(path = "my_posts.stpl")]
pub struct MyPostsT {
    pub items: Vec<MyPostItem>,
    pub has_posts: bool,
    pub total_posts: usize,
    pub total_suffix: String,
    pub total_views: i64,
}

#[derive(Clone, serde::Serialize)]
pub struct DomainCard {
    pub host: String,
    pub verified_fmt: String,
    pub is_default: bool,
    pub post_count: usize,
    pub post_suffix: String,
    pub homepage_title: String,
    pub has_homepage: bool,
}

#[derive(TemplateSimple)]
#[template(path = "domains.stpl")]
pub struct DomainsT {
    pub cards: Vec<DomainCard>,
    pub has_domains: bool,
}

#[derive(TemplateSimple)]
#[template(path = "domain_posts.stpl")]
pub struct DomainPostsT {
    pub host: String,
    pub items: Vec<MyPostItem>,
    pub has_posts: bool,
    pub total_posts: usize,
    pub total_views: i64,
    pub homepage_post_id: String,
}

/// Public index for a custom-domain root with no homepage set: newest
/// public posts, no edit links (unlike the management DomainPostsT).
#[derive(TemplateSimple)]
#[template(path = "domain_index.stpl")]
pub struct DomainIndexT {
    pub host: String,
    pub items: Vec<DomainIndexItem>,
    pub has_posts: bool,
    pub total_posts: usize,
}

#[derive(Clone, serde::Serialize)]
pub struct DomainIndexItem {
    pub slug: String,
    pub title: String,
    pub title_or_untitled: String,
    pub description: String,
    pub created_fmt: String,
    pub view_count: i64,
}

#[derive(Clone, serde::Serialize)]
pub struct SettingDomain {
    pub host: String,
    pub verified_fmt: String,
    pub is_default: bool,
    pub homepage_post_id: String,
}

#[derive(Clone, serde::Serialize)]
pub struct SettingPending {
    pub host: String,
    pub token: String,
    pub verify_url: String,
    pub expires_fmt: String,
    pub cname_name: String,
}

#[derive(Clone, serde::Serialize)]
pub struct AssetItem {
    pub id: String,
    pub url: String,
    pub name: String,
    pub mime_type: String,
    pub size_fmt: String,
    pub created_fmt: String,
    pub search_text: String,
}

#[derive(TemplateSimple)]
#[template(path = "assets.stpl")]
pub struct AssetsT {
    pub items: Vec<AssetItem>,
    pub has_assets: bool,
}

#[derive(TemplateSimple)]
#[template(path = "setting.stpl")]
pub struct SettingT {
    pub name: String,
    pub display_name: String,
    pub email: String,
    pub avatar: String,
    pub initial: String,
    pub website: String,
    pub theme: String,
}

#[derive(TemplateSimple)]
#[template(path = "api_key.stpl")]
pub struct ApiKeyT {
    pub has_key: bool,
    pub tokens: Vec<ApiKeyTokenT>,
}

pub struct ApiKeyTokenT {
    pub id: i64,
    pub name: String,
    pub suffix: String,
    pub created_at: String,
    pub last_used_at: String,
}

/// Device-approval page (`/device`): state is one of
/// "pending" | "approved" | "denied" | "invalid".
#[derive(TemplateSimple)]
#[template(path = "device.stpl")]
pub struct DeviceT {
    pub state: String,
    pub user_code: String,
    pub client_name: String,
    pub client_ip: String,
    pub user_agent: String,
    pub requested_ago: String,
    pub expires_in_min: i64,
    pub csrf: String,
}

#[derive(TemplateSimple)]
#[template(path = "ai.stpl")]
pub struct AiT {}

#[derive(TemplateSimple)]
#[template(path = "visual_builder.stpl")]
pub struct VisualBuilderT {
    pub post: EditPostPayload,
    pub post_json: String,
    pub edit_token: String,
    pub edit_url: String,
    pub settings_url: String,
    pub has_user: bool,
    pub assets_json: String,
    pub csrf: String,
}

/// Elementor-style builder editor (vendored React app). `mode` is "edit"
/// (token-gated post) or "studio" (anonymous /elementor creation).
#[derive(TemplateSimple)]
#[template(path = "builder.stpl")]
pub struct BuilderT {
    pub mode: String,
    pub doc_json: String,
    pub page_json: String,
    pub title: String,
    pub site_url: String,
    pub save_url: String,
    pub publish_url: String,
    pub exit_url: String,
    pub status: String,
    pub has_user: String,
    pub has_provider: String,
    pub csrf: String,
    pub builder_js: String,
    pub builder_css: String,
    pub wb_css: String,
}

/// Public builder post: full-bleed snapshot (no slug shell), like the
/// raw-HTML format but wrapped in a minimal document.
#[derive(TemplateSimple)]
#[template(path = "builder_view.stpl")]
pub struct BuilderViewT {
    pub title: String,
    pub description: String,
    pub fonts_link: String,
    pub has_fonts: bool,
    pub wb_css: String,
    pub snapshot: String,
    pub noindex: bool,
    pub canonical_url: String,
    pub created_rfc: String,
}

#[derive(TemplateSimple)]
#[template(path = "setting_domains.stpl")]
pub struct SettingDomainsT {
    pub domains: Vec<SettingDomain>,
    pub pending: Vec<SettingPending>,
    pub default_domain: String,
    pub has_default: bool,
    pub has_domains: bool,
    pub has_pending: bool,
    pub cname_target: String,
}

const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// "YYYY-MM-DD HH:MM:SS" (SQLite CURRENT_TIMESTAMP, UTC) -> "January 2, 2006".
/// Falls back to the raw string when unparseable.
pub fn fmt_date(sqlite_dt: &str) -> String {
    let (d, _) = sqlite_dt.split_once([' ', 'T']).unwrap_or((sqlite_dt, ""));
    let mut it = d.split('-');
    match (it.next(), it.next(), it.next()) {
        (Some(y), Some(m), Some(day)) => {
            let mi: usize = m.parse().unwrap_or(0);
            let month = MONTHS.get(mi.wrapping_sub(1)).unwrap_or(&"");
            let day_n: u32 = day.parse().unwrap_or(0);
            if month.is_empty() || day_n == 0 {
                sqlite_dt.to_string()
            } else {
                format!("{month} {day_n}, {y}")
            }
        }
        _ => sqlite_dt.to_string(),
    }
}

/// Same input -> RFC3339 UTC ("...+00:00" style with Z).
pub fn fmt_rfc3339(sqlite_dt: &str) -> String {
    let s = sqlite_dt.trim().replace(' ', "T");
    if s.contains('T') { format!("{s}Z") } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_user_fallback_initial() {
        let u = SlugUser::new("!!!".into(), "a@b.c".into(), "".into());
        assert_eq!(u.initial, "?");
        assert_eq!(u.name, "!!!");
        let u = SlugUser::new("Ada".into(), "a@b.c".into(), "".into());
        assert_eq!(u.initial, "A");
    }

    #[test]
    fn slug_user_initials_and_dates() {
        let u = SlugUser::new("Ada".into(), "a@b.c".into(), "".into());
        assert_eq!(u.initial, "A");
        let u = SlugUser::new("".into(), "b@c.d".into(), "http://img".into());
        assert_eq!(u.initial, "B");
        assert_eq!(fmt_date("2026-07-21 10:00:00"), "July 21, 2026");
        assert_eq!(fmt_date("2026-01-05 00:00:00"), "January 5, 2026");
        assert_eq!(fmt_date("nope"), "nope");
        assert_eq!(fmt_rfc3339("2026-07-21 10:00:00"), "2026-07-21T10:00:00Z");
    }

    #[test]
    fn slug_shell_renders_nav_states() {
        let anon = slug_page("tok", None, "", "<p>x</p>".into());
        assert!(anon.contains("Sign in") && anon.contains("/login"), "{anon}");
        assert!(!anon.contains("/my-posts"), "{anon}");
        let user = SlugUser::new("Ada".into(), "a@b.c".into(), "".into());
        let authed = slug_page("tok", Some(user), "new", "<p>x</p>".into());
        assert!(authed.contains("/my-posts") && authed.contains("/assets") && authed.contains("/domains"), "{authed}");
        assert!(authed.contains("<p>x</p>"), "{authed}");
    }

    #[test]
    fn slug_shell_admin_and_error() {
        let anon = slug_page_with_title("tok", "404 — SlugPost", None, "", "<p>x</p>".into());
        assert!(anon.contains("404 — SlugPost") && anon.contains("<p>x</p>"), "{anon}");
        let user = SlugUser::new("Ada".into(), "a@b.c".into(), "".into());
        let admin = slug_page_with_title("tok", "Admin — SlugPost", Some(user), "", "<p>y</p>".into());
        assert!(admin.contains("Admin — SlugPost") && admin.contains("<p>y</p>"), "{admin}");
    }
}

