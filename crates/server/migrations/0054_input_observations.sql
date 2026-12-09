-- What the integrator saw of each target's declared check inputs: for the
-- target's tip `x` and the service roster at `roster_revision`, the declared
-- input paths that do not exist in the tip's tree, per check identity. The
-- service has no repository tree read, so the Required checks dialog shows
-- this report instead. One row per project and target; a newer observation
-- replaces the older one.
CREATE TABLE integrator_input_observations (
    project_id TEXT NOT NULL REFERENCES projects(id),
    repository_url TEXT NOT NULL,
    target_branch TEXT NOT NULL,
    x TEXT NOT NULL,
    roster_revision INTEGER NOT NULL,
    checks_json TEXT NOT NULL CHECK(json_valid(checks_json)),
    observed_at INTEGER NOT NULL,
    PRIMARY KEY(project_id,repository_url,target_branch)
);
