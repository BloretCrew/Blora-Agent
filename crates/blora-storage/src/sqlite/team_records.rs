use super::*;

type TeamRow = (String, String, String, Option<String>, String, String);

pub(super) fn team_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TeamRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
    ))
}

pub(super) fn row_to_team(row: TeamRow) -> Result<TeamRecord> {
    let (id, workspace_path, name, description, created_at, updated_at) = row;
    Ok(TeamRecord {
        id: blora_types::TeamId::parse(&id)?,
        workspace_path,
        name,
        description,
        created_at: parse_time(&created_at)?,
        updated_at: parse_time(&updated_at)?,
    })
}

type TeamTaskRow = (
    String,
    String,
    Option<String>,
    String,
    Option<String>,
    String,
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    String,
    Option<String>,
);

pub(super) fn team_task_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TeamTaskRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
        row.get(10)?,
        row.get(11)?,
        row.get(12)?,
        row.get(13)?,
        row.get(14)?,
    ))
}

pub(super) fn row_to_team_task(row: TeamTaskRow) -> Result<TeamTaskRecord> {
    let (
        id,
        team_id,
        column_id,
        title,
        description,
        status,
        priority,
        assignee_agent_id,
        depends_on_json,
        blocked_reason,
        review_state,
        heartbeat_at,
        created_at,
        updated_at,
        completed_at,
    ) = row;
    Ok(TeamTaskRecord {
        id: blora_types::TeamTaskId::parse(&id)?,
        team_id: blora_types::TeamId::parse(&team_id)?,
        column_id,
        title,
        description,
        status,
        priority,
        assignee_agent_id: assignee_agent_id
            .map(|value| AgentId::parse(&value))
            .transpose()?,
        depends_on_json,
        blocked_reason,
        review_state,
        heartbeat_at: heartbeat_at.map(|value| parse_time(&value)).transpose()?,
        created_at: parse_time(&created_at)?,
        updated_at: parse_time(&updated_at)?,
        completed_at: completed_at.map(|value| parse_time(&value)).transpose()?,
    })
}
