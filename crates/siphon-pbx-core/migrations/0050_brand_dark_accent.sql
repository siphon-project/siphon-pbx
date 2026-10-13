-- The brand's accent for the dark theme. Null, as every existing brand has it, means none was given and
-- the stylesheet derives one from the light accent.
--
-- Checked as `#rrggbb` here as the other colours are: it is written into a page's inline style. Its
-- contrast against the dark theme is the release's check, not the table's.
--
-- Expanding: it only adds a nullable column, which an older release neither selects nor writes, so it reads
-- and saves the brand as before and leaves this column as it found it. `compatible_from` stays at 47.
ALTER TABLE branding
    ADD COLUMN accent_dark text CHECK (accent_dark ~ '^#[0-9a-f]{6}$');
