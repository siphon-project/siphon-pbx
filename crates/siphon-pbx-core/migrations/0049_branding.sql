-- The deployment's brand: the product name, colours and mark its pages show, and the product string
-- siphon-sip puts on the wire. One brand per deployment, set by an operator.
--
-- One row at most: the key is a boolean that can only be true. No row means the stock brand, which the
-- release defines in `branding.rs` rather than here, so a deployment nobody branded follows the release's
-- own look when an upgrade changes it.
--
-- Every value is checked again here although the release checks it before writing: the colours are written
-- into a page's inline style and the name into its title, so a row written past the release (by hand, or by
-- a release with a bug) must not be able to carry markup into a page.
--
-- Expanding: it only adds a table, which no older release reads. `compatible_from` stays at 47.
CREATE TABLE branding (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    product_name text NOT NULL
        CHECK (char_length(product_name) BETWEEN 1 AND 40 AND product_name !~ '[[:cntrl:]]'),
    accent text NOT NULL CHECK (accent ~ '^#[0-9a-f]{6}$'),
    gradient_start text NOT NULL CHECK (gradient_start ~ '^#[0-9a-f]{6}$'),
    gradient_end text NOT NULL CHECK (gradient_end ~ '^#[0-9a-f]{6}$'),
    sip_product text NOT NULL
        CHECK (char_length(sip_product) BETWEEN 1 AND 128 AND sip_product !~ '[[:cntrl:]]'),
    show_release boolean NOT NULL,
    -- The logo tile and favicon, an image whose type was read from its own bytes. All three or none.
    mark bytea CHECK (octet_length(mark) BETWEEN 1 AND 262144),
    mark_content_type text CHECK (mark_content_type IN ('image/png', 'image/webp', 'image/svg+xml')),
    mark_sha256 text CHECK (mark_sha256 ~ '^[0-9a-f]{64}$'),
    -- Counts every change, so a page can ask for the mark again when it changed.
    revision bigint NOT NULL DEFAULT 0 CHECK (revision >= 0),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (
        (mark IS NULL AND mark_content_type IS NULL AND mark_sha256 IS NULL)
        OR (mark IS NOT NULL AND mark_content_type IS NOT NULL AND mark_sha256 IS NOT NULL)
    )
);
