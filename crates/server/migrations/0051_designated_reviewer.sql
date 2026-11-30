-- A human-delivered task's submission may name its reviewer: an agent
-- principal, and optionally one open session of it. Only that principal (or
-- session) may claim and decide the submission's agent_review or either_review
-- activities, including replacements queued for the same submission. NULL
-- (every existing row) means no designation and the ordinary review queue.
ALTER TABLE submissions ADD COLUMN designated_reviewer_id TEXT REFERENCES principals(id);
ALTER TABLE submissions ADD COLUMN designated_reviewer_session_id TEXT REFERENCES agent_sessions(id);
