// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use blora_runtime::Runtime;

pub(super) fn check_bind(addr: SocketAddr, require_auth: bool) -> Result<(), std::io::Error> {
    if !require_auth && !addr.ip().is_loopback() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "single-user web only binds loopback addresses (got {addr}); \
                 use `blora gateway` with a token for network access"
            ),
        ));
    }
    Ok(())
}

pub(super) fn serve(
    home: Option<&Path>,
    bind: &str,
    workspace: Option<PathBuf>,
    require_auth: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let runtime = Arc::new(Runtime::new(crate::open_store(home)?));
    let workspace = workspace.unwrap_or(std::env::current_dir()?);
    let addr: SocketAddr = bind.parse()?;
    check_bind(addr, require_auth)?;
    let url = format!("http://{addr}");
    if require_auth {
        println!("Blora Agent gateway: {url}  (token auth required)");
    } else {
        println!("Blora Agent web: {url}");
        blora_runtime::open_url(&url);
    }
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(blora_server::serve(runtime, addr, workspace, require_auth))?;
    Ok(())
}

pub(super) fn serve_sdk_gateway(
    home: Option<&Path>,
    bind: &str,
    workspace: Option<PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    let addr: SocketAddr = bind.parse()?;
    if !addr.ip().is_loopback() {
        return Err(
            "SDK gateway requires a loopback bind address (use a trusted HTTPS reverse proxy)"
                .into(),
        );
    }
    let home = home.ok_or("SDK gateway requires a dedicated --home (or BLORA_HOME)")?;
    let workspace = workspace
        .ok_or("SDK gateway requires an explicit isolated --workspace")?
        .canonicalize()?;
    if !workspace.is_dir() || workspace.to_str().is_none() {
        return Err("SDK gateway workspace must be a UTF-8 directory path".into());
    }
    std::fs::create_dir_all(home)?;
    let home = home.canonicalize()?;
    if home.starts_with(&workspace) || workspace.starts_with(&home) {
        return Err(
            "SDK gateway home and workspace must be separate, non-overlapping directories".into(),
        );
    }
    let _owner = crate::daemon::acquire_exclusive_home(&home)?;
    let rt = tokio::runtime::Runtime::new()?;
    let listener = rt.block_on(async { tokio::net::TcpListener::bind(addr).await })?;
    let bound_addr = listener.local_addr()?;
    let runtime = Arc::new(Runtime::new(
        crate::daemon_commands::open_store_daemon_owner(&home)?,
    ));
    println!(
        "Blora SDK gateway listening on http://{bound_addr} (trusted HTTPS proxy required for remote SDK clients)"
    );
    rt.block_on(blora_server::serve_sdk_gateway(
        runtime,
        listener,
        workspace,
        crate::daemon_commands::shutdown_signal(),
    ))?;
    Ok(())
}

pub(super) fn serve_gateway(
    home: Option<&Path>,
    bind: Option<&str>,
    workspace: Option<PathBuf>,
    sdk_only: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if sdk_only {
        serve_sdk_gateway(home, bind.unwrap_or("127.0.0.1:8787"), workspace)
    } else {
        serve(home, bind.unwrap_or("0.0.0.0:8787"), workspace, true)
    }
}

#[cfg(test)]
mod tests {
    use super::check_bind;
    use std::net::SocketAddr;

    #[test]
    fn single_user_web_rejects_non_loopback_binds_but_gateway_allows_authentication() {
        let public: SocketAddr = "0.0.0.0:8787".parse().unwrap();
        let error = check_bind(public, false).unwrap_err();
        assert!(error.to_string().contains("loopback"));
        assert!(check_bind(public, true).is_ok());

        for address in ["127.0.0.1:8787", "[::1]:8787"] {
            assert!(check_bind(address.parse().unwrap(), false).is_ok());
        }
    }
}
