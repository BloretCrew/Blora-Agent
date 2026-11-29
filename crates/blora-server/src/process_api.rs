use super::*;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/processes", get(list_processes))
        .route("/api/processes/{id}/kill", post(kill_process))
        .route("/api/processes/{id}/output", get(process_output))
}

async fn list_processes(
    State(_state): State<AppState>,
    _headers: HttpHeaderMap,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(json!({
        "processes": blora_exec::process_infos().iter().map(|process| json!({
            "id": process.id,
            "pid": process.pid,
            "command": process.command,
            "status": process.status,
            "log_path": process.log_path,
        })).collect::<Vec<_>>()
    })))
}

async fn kill_process(
    State(_state): State<AppState>,
    _headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let message = blora_exec::kill_process(&id).map_err(ApiError::from)?;
    Ok(Json(json!({ "message": message })))
}

async fn process_output(
    State(_state): State<AppState>,
    _headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let info = blora_exec::process_infos()
        .into_iter()
        .find(|process| process.id == id || process.pid.to_string() == id)
        .ok_or_else(|| ApiError("process not found".to_owned()))?;
    let text = std::fs::read_to_string(&info.log_path).unwrap_or_default();
    let truncated = text.len() > 64 * 1024;
    let output: String = if truncated {
        text.chars().take(64 * 1024).collect()
    } else {
        text
    };
    Ok(Json(json!({
        "id": info.id,
        "status": info.status,
        "output": output,
        "truncated": truncated,
    })))
}
