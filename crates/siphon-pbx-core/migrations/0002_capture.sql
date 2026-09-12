-- Continuous capture: every SIP message and RTCP report siphon-sip and siphon-rtp send over HEP,
-- kept for the retention window so any call can be read back or exported as a pcap afterwards.
--
-- Partitioned by month because that is what makes retention cheap: dropping last quarter's traffic
-- is a DROP TABLE, not a delete of millions of rows. The system tables (this one included) carry no
-- tenant: a capture belongs to a call, and which tenant that call was for is known from the call.

CREATE TABLE capture_packets (
    id bigint GENERATED ALWAYS AS IDENTITY,
    captured_at timestamptz NOT NULL,
    -- The Call-ID for SIP, or HEP's correlation chunk for media.
    call_id text NOT NULL,
    -- HEP protocol type: 1 SIP, 5 RTCP.
    protocol smallint NOT NULL,
    -- IP protocol: 17 UDP, 6 TCP.
    transport smallint NOT NULL,
    source_address text NOT NULL,
    source_port integer NOT NULL,
    destination_address text NOT NULL,
    destination_port integer NOT NULL,
    capture_id integer NOT NULL DEFAULT 0,
    node text,
    -- The first line of a SIP message, for the list of calls.
    summary text,
    payload bytea NOT NULL,
    PRIMARY KEY (captured_at, id)
) PARTITION BY RANGE (captured_at);

CREATE INDEX capture_packets_call_id ON capture_packets (call_id, captured_at);
CREATE INDEX capture_packets_captured_at ON capture_packets (captured_at);
