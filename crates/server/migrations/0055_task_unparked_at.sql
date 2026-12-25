-- A human may unpark a task the revise limit parked for agents. The time is the
-- start of the window the limit counts over: agent revises recorded at or before
-- it no longer count, so the task is claimable at once. Revises after it count
-- as usual, and a later unpark moves the time forward.
ALTER TABLE tasks ADD COLUMN unparked_at INTEGER;
