-- Separate weekly agent-task limits. The one budget becomes two, counted per
-- project: one for tasks marked `human_delivered` and one for those a
-- supervisor can claim. `budget_admitted_at` now marks a place of the
-- supervisor-eligible limit and `budget_human_admitted_at` a place of the
-- human-delivered one. `budget_held_limit` names the limit that held a task.
-- A human may override either limit for one project; NULL uses the service
-- setting.
ALTER TABLE tasks ADD COLUMN budget_human_admitted_at INTEGER;
ALTER TABLE tasks ADD COLUMN budget_held_limit TEXT
    CHECK(budget_held_limit IS NULL OR budget_held_limit IN ('human_delivered','supervisor_eligible'));
ALTER TABLE projects ADD COLUMN human_task_weekly_limit INTEGER
    CHECK(human_task_weekly_limit IS NULL OR human_task_weekly_limit BETWEEN 0 AND 10000);
ALTER TABLE projects ADD COLUMN supervisor_task_weekly_limit INTEGER
    CHECK(supervisor_task_weekly_limit IS NULL OR supervisor_task_weekly_limit BETWEEN 0 AND 10000);

-- Places and holds recorded before the split take the limit their task is now
-- marked for.
UPDATE tasks SET budget_human_admitted_at=budget_admitted_at, budget_admitted_at=NULL
    WHERE human_delivered=1 AND budget_admitted_at IS NOT NULL;
-- Clearing the schedule of a held task parks it, but the service used to keep
-- the hold. End those holds, so that a new week does not admit the task.
UPDATE tasks SET budget_held_at=NULL
    WHERE budget_held_at IS NOT NULL AND lifecycle='planned' AND not_before IS NULL
    AND id IN (SELECT record_id FROM events WHERE kind='task.edited'
        AND json_extract(data_json,'$.previous_not_before') IS NOT NULL
        AND json_extract(data_json,'$.not_before') IS NULL);
UPDATE tasks SET budget_held_limit=CASE WHEN human_delivered=1 THEN 'human_delivered' ELSE 'supervisor_eligible' END
    WHERE budget_held_at IS NOT NULL;

CREATE INDEX tasks_budget_human_admitted ON tasks(budget_human_admitted_at) WHERE budget_human_admitted_at IS NOT NULL;
