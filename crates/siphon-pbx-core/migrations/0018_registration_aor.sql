-- The registrar's address-of-record for a live extension binding, so a call can dial the extension by
-- the exact AoR the registrar keyed it under. A phone that registers over TLS keys its AoR with the
-- transport port (sip:201@org.example:5061), which is not the same key as the portless
-- sip:201@org.example a flow would otherwise build — so a ring must dial what was registered, not a
-- reconstruction.
--
-- Expanding: it only adds a nullable column; a release that knows nothing of it neither writes nor
-- reads it, and a binding written before this migration simply has no AoR until the phone re-registers.

ALTER TABLE extension_registrations ADD COLUMN aor text;
