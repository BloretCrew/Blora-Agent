use blora_runtime::{CancelToken, DEFAULT_MAX_TURNS, PermissionMode, RunOptions, Runtime};
use blora_types::SessionId;

pub(super) fn dispatch(
    runtime: &Runtime,
    session: String,
    prompt: String,
    mock: bool,
    yes: bool,
    permission: Option<PermissionMode>,
    model: Option<String>,
    provider: Option<String>,
    worktree: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let session_id = SessionId::parse(&session)?;
    let auto_approve = permission.map_or(yes, PermissionMode::auto_approve);
    let run_id = runtime.run(
        &session_id,
        &prompt,
        &CancelToken::new(),
        &RunOptions {
            model: model.unwrap_or_default(),
            mock,
            auto_approve,
            interactive: false,
            can_ask: false,
            max_turns: DEFAULT_MAX_TURNS,
            provider: provider.unwrap_or_default(),
            read_only: false,
            worktree,
            passport_user_token: None,
            permission,
            attachments: Vec::new(),
            output_schema: None,
        },
    )?;
    println!("run {run_id}");
    super::print_projection(runtime, &session_id)?;
    Ok(())
}
