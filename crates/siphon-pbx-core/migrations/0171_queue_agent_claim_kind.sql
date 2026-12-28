-- What an agent's claim is for: being offered a queue caller (`offered`) or wrapping up after a queue call
-- (`wrap_up`). Both share the one row per extension in `queue_agent_claims`, so until now the two could not be
-- told apart, and the queue status (`GET /queues/status`) could not say how many agents are ringing and how many
-- are wrapping up.
--
-- **Expanding.** The release before this writes no kind, so its rows get the default: a wrap-up hold an older
-- node writes during a rolling upgrade reads as `offered` until it expires. Only the status counts read the kind;
-- whether an agent may be offered a caller does not depend on it.
ALTER TABLE queue_agent_claims
    ADD COLUMN kind text NOT NULL DEFAULT 'offered' CHECK (kind IN ('offered', 'wrap_up'));
