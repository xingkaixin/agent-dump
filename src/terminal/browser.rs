use std::path::Path;
use std::process::{Command, Stdio};

pub fn open_file(path: &Path) -> Result<(), String> {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.into());

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if std::env::var_os("DISPLAY").is_none()
            && std::env::var_os("WAYLAND_DISPLAY").is_none()
        {
            return Err(
                "no graphical display available (DISPLAY/WAYLAND_DISPLAY not set)"
                    .into(),
            );
        }
        // Detach stdio so a browser spawned by xdg-open cannot inherit a
        // stderr pipe and keep the CLI blocked until the browser closes.
        Command::new("xdg-open")
            .arg(&absolute)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        #[cfg(target_os = "macos")]
        let mut command = {
            let mut cmd = Command::new("open");
            cmd.arg(&absolute);
            cmd
        };

        #[cfg(target_os = "windows")]
        let mut command = {
            let mut cmd = Command::new("cmd");
            cmd.args(["/C", "start", ""]).arg(&absolute);
            cmd
        };

        let output = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|error| error.to_string())?;

        if output.status.success() {
            Ok(())
        } else {
            let stderr =
                String::from_utf8_lossy(&output.stderr).trim().to_owned();
            if stderr.is_empty() {
                Err(format!("launcher exited with status {}", output.status))
            } else {
                Err(stderr)
            }
        }
    }
}
