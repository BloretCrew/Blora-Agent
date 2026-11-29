use blora_policy::PermissionMode;
use blora_runtime::RunOptions;

pub(super) fn tui_run_options(
    permission_mode: PermissionMode,
    model: &str,
    provider: &str,
    passport_user_token: Option<String>,
) -> RunOptions {
    RunOptions {
        mock: blora_model::should_auto_mock(provider, passport_user_token.as_deref()),
        permission: Some(permission_mode),
        auto_approve: permission_mode.auto_approve(),
        interactive: true,
        can_ask: true,
        model: model.to_owned(),
        provider: provider.to_owned(),
        passport_user_token,
        ..RunOptions::default()
    }
}
