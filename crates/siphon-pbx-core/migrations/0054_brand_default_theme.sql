-- The theme a page opens in for a reader who has not chosen one: the system's own (as every page opened in
-- before this existed), light, or dark. A brand designed for a light background sets light, so a reader on
-- a dark system sees it as designed until they choose otherwise. The reader's own choice always wins.
--
-- Expanding: it only adds a column with a default, which an older release neither selects nor writes, so it
-- reads and saves the brand as before and every page it serves follows the system. `compatible_from` stays
-- at 47.
ALTER TABLE branding
    ADD COLUMN default_theme text NOT NULL DEFAULT 'system'
        CHECK (default_theme IN ('system', 'light', 'dark'));
