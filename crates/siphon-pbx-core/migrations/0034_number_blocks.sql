-- A flow claims numbers three ways, and a call takes the most specific claim that matches it: a number
-- named outright (flow_numbers, added in 0001), a block of consecutive numbers (here), then the
-- organisation's catch-all (here). An organisation acquiring a block of numbers would otherwise need a
-- row per number, and every number it has not got round to claiming answers its carrier 404 meanwhile.

-- Blocks of consecutive numbers, one row per block of each flow's live version.
--
-- The block is stored as the half-open span of the numbers' own values, so a carrier delivering
-- `15550140` and an operator who wrote `+15550149` describe the same block: both spellings of a number
-- read as one value.
--
-- Nothing records how many digits a number in the block has, and that is deliberate rather than an
-- omission. Writers refuse an end starting with `0` (see `NumericNumber::parse`), so a decimal string
-- maps one to one onto its value and the value alone says which number it is. A digit count beside the
-- span would read as a protection while being unable to fail — two numbers of different lengths cannot
-- share a value — so what is enforced instead is the bound that can: both ends inside E.164's own range.
CREATE TABLE flow_number_ranges (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL,
    flow_id uuid NOT NULL,
    span int8range NOT NULL,
    CONSTRAINT flow_number_ranges_tenant_flow_fkey
        FOREIGN KEY (tenant_id, flow_id) REFERENCES flows (tenant_id, id) ON DELETE CASCADE,
    -- Bounded both ways, non-empty, and both ends a number: at least 7 digits, so a block can never claim
    -- an extension of the organisation and shadow the internal ring it resolves to, and at most E.164's
    -- 15. The unbounded cases are spelled out because an unbounded end makes lower()/upper() NULL and a
    -- NULL comparison passes a check rather than failing it. Which ends are inclusive is deliberately not
    -- checked: int8range is a discrete range type, so Postgres canonicalises every bound to [) before
    -- this runs and such a check could not fail either.
    CONSTRAINT flow_number_ranges_bounds CHECK (
        NOT isempty(span)
        AND NOT lower_inf(span) AND NOT upper_inf(span)
        AND lower(span) >= 1000000
        AND upper(span) - 1 <= 999999999999999
    ),
    -- No two blocks anywhere on the system may hold the same number, the same rule flow_numbers keeps
    -- with its primary key over the number alone. An overlap is refused when it is written rather than
    -- resolved when a call arrives: two flows both plausibly claiming a number is a question only the
    -- person writing the second one can answer, and a call that quietly reaches the wrong department is
    -- the failure nobody notices. The publish path checks for one first so it can name the other flow;
    -- this is what holds when two publishes race between that check and the insert.
    CONSTRAINT flow_number_ranges_exclusive EXCLUDE USING gist (span WITH &&)
);
CREATE INDEX flow_number_ranges_flow_id ON flow_number_ranges (flow_id);

-- Every other number of an organisation: one its carrier offers that neither a number nor a block of any
-- of its flows claims. One flow per organisation, which the primary key is.
--
-- Keyed on the organisation and nothing else, because the organisation is what a call has to be settled
-- as before this is read at all: it is looked up only for a call that arrived over a trunk exactly one
-- organisation has configured at its source. A call from anywhere else never reaches it, so this widens
-- nothing — a stranger's call ends as it ended before.
CREATE TABLE flow_catch_all (
    tenant_id uuid PRIMARY KEY,
    flow_id uuid NOT NULL,
    CONSTRAINT flow_catch_all_tenant_flow_fkey
        FOREIGN KEY (tenant_id, flow_id) REFERENCES flows (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX flow_catch_all_flow_id ON flow_catch_all (flow_id);
