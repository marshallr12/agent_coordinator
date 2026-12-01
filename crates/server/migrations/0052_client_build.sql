-- The build each client reports in the X-Coordinator-Client-Build header, as
-- the strictly parsed JSON object (component, version, commit, repository,
-- dirty, target). NULL means no valid header was ever seen; a later request
-- without one leaves the stored value unchanged.
ALTER TABLE agent_sessions ADD COLUMN client_build_json TEXT;
ALTER TABLE agent_sessions ADD COLUMN client_build_at INTEGER;
-- The integrator's build, recorded with its non-shadow queue heartbeat.
ALTER TABLE projects ADD COLUMN integrator_build_json TEXT;
-- The supervisor host's build, recorded with its caps report.
ALTER TABLE host_caps ADD COLUMN supervisor_build_json TEXT;
