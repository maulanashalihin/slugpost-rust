-- 00019: builder source doc for the Elementor-style format.
-- `content` holds the rendered snapshot HTML (served like format='html',
-- full-bleed, x-skip-csp); `builder_doc` holds the editable DocState JSON
-- (sections + site) consumed by the React builder on re-edit; `builder_fonts`
-- holds the renderStatic font needs (JSON [{family, weights[], italic}]) so
-- public pages link the exact Google Fonts without re-parsing the doc.
-- Split keeps public views a dumb static serve (no SSR in Rust) while edits
-- round-trip the full document. '' = not a builder post.
ALTER TABLE posts ADD COLUMN builder_doc TEXT NOT NULL DEFAULT '';
ALTER TABLE posts ADD COLUMN builder_fonts TEXT NOT NULL DEFAULT '';
