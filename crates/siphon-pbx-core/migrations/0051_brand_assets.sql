-- The brand's files, one row per kind: the logo tile's mark, a full logo for each theme, a favicon for each,
-- and a body and a display font. Each type was read from the file's own bytes when it was stored, and the
-- table holds every kind to the types and the size the release takes for it, so a row written past the
-- release cannot put a script where a page loads an image or a font.
--
-- The mark moves here from the three `branding.mark*` columns, which are copied and left as they are: an
-- older release still reads them, so after a rollback the mark shows as it was at this upgrade, and a mark
-- changed since is not seen by it. A later contracting migration drops them.
--
-- And three settings beside the colours: how round the corners are, and where the support and
-- documentation links point. The links are opened from the app, so the table refuses a scheme that runs
-- something (`javascript:`, `data:`) or travels in the clear (`http:`), as the release does.
--
-- Expanding: a new table and three columns with defaults, none of which an older release selects or
-- writes. `compatible_from` stays at 47.
CREATE TABLE brand_assets (
    kind text PRIMARY KEY CHECK (kind IN (
        'mark', 'logo_light', 'logo_dark', 'favicon', 'favicon_dark', 'font_body', 'font_display'
    )),
    data bytea NOT NULL,
    content_type text NOT NULL,
    sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (
        (kind IN ('mark', 'logo_light', 'logo_dark')
            AND content_type IN ('image/png', 'image/webp', 'image/svg+xml')
            AND octet_length(data) BETWEEN 1 AND 262144)
        OR (kind IN ('favicon', 'favicon_dark')
            AND content_type IN ('image/x-icon', 'image/png', 'image/svg+xml')
            AND octet_length(data) BETWEEN 1 AND 262144)
        OR (kind IN ('font_body', 'font_display')
            AND content_type = 'font/woff2'
            AND octet_length(data) BETWEEN 1 AND 1048576)
    )
);

INSERT INTO brand_assets (kind, data, content_type, sha256, updated_at)
SELECT 'mark', mark, mark_content_type, mark_sha256, updated_at
FROM branding
WHERE mark IS NOT NULL;

ALTER TABLE branding
    ADD COLUMN radius text NOT NULL DEFAULT 'default' CHECK (radius IN ('sharp', 'default', 'round')),
    ADD COLUMN support_url text CHECK (
        char_length(support_url) <= 512
        AND support_url ~* '^(https://[^/?#[:space:]]|mailto:[^[:space:]]*@)'
        AND support_url !~ '[[:space:][:cntrl:]"<>\\]'
    ),
    ADD COLUMN docs_url text CHECK (
        char_length(docs_url) <= 512
        AND docs_url ~* '^https://[^/?#[:space:]]'
        AND docs_url !~ '[[:space:][:cntrl:]"<>\\]'
    );
