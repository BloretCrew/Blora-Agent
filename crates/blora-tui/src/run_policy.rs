use blora_policy::PermissionMode;
use blora_runtime::RunOptions;

pub(super) fn tui_run_options(
    permission_mode: PermissionMode,
    model: &str,
    provider: &str,
) -> RunOptions {
    RunOptions {
        permission: Some(permission_mode),
        auto_approve: permission_mode.auto_approve(),
        interactive: true,
        can_ask: true,
        model: model.to_owned(),
        provider: provider.to_owned(),
        passport_user_token: None,
        ..RunOptions::default()
    }
}
