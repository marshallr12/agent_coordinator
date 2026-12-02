-- Why the remote refused the push behind a not_published observation, how
-- many times it has refused that result, and the earliest time the
-- integrator will try again (service time of the observation plus the wait
-- it reported). NULL on observations without a refusal and on those posted
-- by an integrator that does not report one.
ALTER TABLE integrator_observations ADD COLUMN refusal_reason TEXT;
ALTER TABLE integrator_observations ADD COLUMN refusal_attempts INTEGER;
ALTER TABLE integrator_observations ADD COLUMN refusal_retry_at INTEGER;
