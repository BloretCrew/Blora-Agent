// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::io;
use std::path::Path;

#[cfg(unix)]
pub fn restrict_private_path(path: &Path, directory: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(
        path,
        std::fs::Permissions::from_mode(if directory { 0o700 } else { 0o600 }),
    )
}

/// Module search path restricted to Windows PowerShell 5.1 directories so that
/// spawning `powershell.exe` from a PowerShell 7 (`pwsh`) parent cannot load PS7
/// modules (such as `Microsoft.PowerShell.Security`) into .NET Framework.
pub fn powershell_51_module_path() -> std::ffi::OsString {
    let windir =
        std::env::var_os("SystemRoot").unwrap_or_else(|| std::ffi::OsString::from(r"C:\Windows"));
    let paths = [
        std::path::PathBuf::from(&windir).join(r"system32\WindowsPowerShell\v1.0\Modules"),
        std::path::PathBuf::from(r"C:\Program Files\WindowsPowerShell\Modules"),
    ];
    std::env::join_paths(paths).unwrap_or_default()
}

#[cfg(windows)]
pub fn restrict_private_path(path: &Path, directory: bool) -> io::Result<()> {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || metadata.is_dir() != directory
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "private path must be a non-reparse file or directory of the expected kind",
        ));
    }

    let script = r#"$ErrorActionPreference = 'Stop'
$path = $env:BLORA_PRIVATE_PATH
if ([string]::IsNullOrWhiteSpace($path)) { throw 'missing private path' }
$identity = [System.Security.Principal.WindowsIdentity]::GetCurrent()
if ($null -eq $identity.User) { throw 'current user SID is unavailable' }
if ($env:BLORA_PRIVATE_DIRECTORY -eq '1') {
    $acl = Get-Acl -LiteralPath $path
    $acl.SetAccessRuleProtection($true, $false)
    foreach ($rule in @($acl.Access)) { [void]$acl.RemoveAccessRuleSpecific($rule) }
    $inherit = [System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit
    $rule = [System.Security.AccessControl.FileSystemAccessRule]::new($identity.User, [System.Security.AccessControl.FileSystemRights]::FullControl, $inherit, [System.Security.AccessControl.PropagationFlags]::None, [System.Security.AccessControl.AccessControlType]::Allow)
    [void]$acl.AddAccessRule($rule)
    Set-Acl -LiteralPath $path -AclObject $acl
} else {
    $acl = Get-Acl -LiteralPath $path
    $acl.SetAccessRuleProtection($true, $false)
    foreach ($rule in @($acl.Access)) { [void]$acl.RemoveAccessRuleSpecific($rule) }
    $rule = [System.Security.AccessControl.FileSystemAccessRule]::new($identity.User, [System.Security.AccessControl.FileSystemRights]::FullControl, [System.Security.AccessControl.AccessControlType]::Allow)
    [void]$acl.AddAccessRule($rule)
    Set-Acl -LiteralPath $path -AclObject $acl
}"#;
    let output = std::process::Command::new("powershell.exe")
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            script,
        ])
        .env("BLORA_PRIVATE_PATH", path)
        .env("BLORA_PRIVATE_DIRECTORY", if directory { "1" } else { "0" })
        .env("PSModulePath", powershell_51_module_path())
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "could not apply current-user-only Windows ACL: {}",
                String::from_utf8_lossy(&output.stderr)
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join(" | ")
                    .chars()
                    .take(1200)
                    .collect::<String>()
            ),
        ))
    }
}

#[cfg(not(any(unix, windows)))]
pub fn restrict_private_path(_path: &Path, _directory: bool) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "private filesystem permissions are unsupported on this platform",
    ))
}
