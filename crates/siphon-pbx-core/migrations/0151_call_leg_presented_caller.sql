-- The caller ID a leg the PBX placed to a number presented: the number it asserted, or 'withheld'. Null for a
-- leg that presented none (a ring to an extension, a desk phone's transfer) and for a leg recorded before this.
ALTER TABLE call_legs ADD COLUMN IF NOT EXISTS presented_caller text;
