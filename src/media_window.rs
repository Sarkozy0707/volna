//! A dedicated media window; never reuse an authenticated personal browser profile.
use anyhow::Result;

pub fn open(url:&str)->Result<()> {
    #[cfg(windows)]
    {
        use std::{os::windows::process::CommandExt,path::PathBuf,process::Command};
        for root in [std::env::var_os("ProgramFiles(x86)"),std::env::var_os("ProgramFiles")] .into_iter().flatten() {
            let edge=PathBuf::from(root).join("Microsoft/Edge/Application/msedge.exe");
            if edge.is_file() {
                let profile=std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("Volna/MediaBrowser");
                std::fs::create_dir_all(&profile)?;
                Command::new(edge).arg(format!("--app={url}"))
                    .arg(format!("--user-data-dir={}",profile.display()))
                    .args(["--inprivate","--no-first-run","--no-default-browser-check","--disable-sync","--disable-background-networking"])
                    .creation_flags(0x08000000).spawn()?;
                return Ok(());
            }
        }
    }
    anyhow::bail!("Для звонков Volna нужен Microsoft Edge. Установите Edge из официального источника и откройте звонок снова. Личный профиль другого браузера не используется.")
}
