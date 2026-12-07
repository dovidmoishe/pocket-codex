use clap::Parser;
use std::{net::SocketAddr, path::PathBuf};

/// CLI flags also have environment equivalents, so no .env loader is needed.
#[derive(Clone, Debug, Parser)]
#[command(version, about)]
pub struct Config {
    #[arg(long, env = "POCKET_BIND", default_value = "127.0.0.1:8787")]
    pub bind: SocketAddr,
    #[arg(long, env = "POCKET_DATA", default_value = "data")]
    pub data: PathBuf,
    /// Lock browser requests to this origin when serving through ngrok.
    #[arg(long, env = "POCKET_PUBLIC_ORIGIN")]
    pub public_origin: Option<String>,
    /// Permit a private container-network listener behind the HTTPS reverse proxy.
    #[arg(long, env = "POCKET_PROXY_NETWORK", default_value_t = false)]
    pub proxy_network: bool,
    /// Browser cookie scope when the reverse proxy strips a URL path prefix.
    #[arg(long, env = "POCKET_COOKIE_PATH", default_value = "/")]
    pub cookie_path: String,
    /// Defaults to the installed CLI on PATH; Windows desktop installs are detected.
    #[arg(long, env = "POCKET_CODEX_BIN")]
    pub codex_bin: Option<PathBuf>,
    /// Use a separate, already-authenticated Codex config directory if desired.
    #[arg(long, env = "POCKET_CODEX_HOME")]
    pub codex_home: Option<PathBuf>,
    /// Python worker entry point for the optional video desk. Requires a dedicated Codex home.
    #[arg(long, env = "POCKET_VIDEO_WORKER")]
    pub video_worker: Option<PathBuf>,
    /// Omit to use your CLI's configured default model.
    #[arg(long, env = "POCKET_MODEL")]
    pub model: Option<String>,
    #[arg(long, env = "POCKET_MOCK", default_value_t = false)]
    pub mock: bool,
    /// Maximum duration of a turn, including image generation.
    #[arg(long, default_value_t = 900)]
    pub turn_timeout_secs: u64,
    /// Print the locally stored login key and exit. Never put it in a URL.
    #[arg(long)]
    pub show_key: bool,
}

impl Config {
    pub fn validate(&mut self) -> anyhow::Result<()> {
        if !self.bind.ip().is_loopback()
            && !(self.proxy_network
                && self
                    .public_origin
                    .as_ref()
                    .is_some_and(|s| s.starts_with("https://")))
        {
            anyhow::bail!(
                "bind must be loopback unless a private proxy network and HTTPS origin are configured"
            );
        }
        if !self.cookie_path.starts_with('/')
            || !self.cookie_path.ends_with('/')
            || self.cookie_path.contains("//")
            || !self
                .cookie_path
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/-_".contains(&c))
        {
            anyhow::bail!("cookie path must be an absolute path ending in /");
        }
        if self.turn_timeout_secs < 10 {
            anyhow::bail!("turn timeout must be at least 10 seconds");
        }
        if let Some(origin) = &mut self.public_origin {
            *origin = origin.trim_end_matches('/').to_owned();
            let authority = origin.strip_prefix("https://").or_else(|| {
                origin.strip_prefix("http://").filter(|_| {
                    origin.starts_with("http://localhost:")
                        || origin.starts_with("http://127.0.0.1:")
                        || origin.starts_with("http://[::1]:")
                })
            });
            if authority.is_none_or(|s| {
                s.is_empty() || s.chars().any(|c| c.is_whitespace() || "/?#@\\".contains(c))
            }) {
                anyhow::bail!("public origin must be an HTTPS origin without a path");
            }
        }
        if self.video_worker.is_some()
            && (!self.codex_home.as_ref().is_some_and(|p| p.is_absolute())
                || !self
                    .video_worker
                    .as_ref()
                    .is_some_and(|p| p.is_absolute() && p.is_file()))
        {
            anyhow::bail!(
                "video requires an absolute --codex-home and an existing absolute --video-worker file"
            );
        }
        Ok(())
    }

    pub fn executable(&self) -> PathBuf {
        if let Some(bin) = &self.codex_bin {
            return bin.clone();
        }
        // The Windows desktop app may install Codex without adding it to PATH.
        if cfg!(windows)
            && let Some(local) = std::env::var_os("LOCALAPPDATA")
        {
            let bin = PathBuf::from(local).join("Programs/OpenAI/Codex/bin/codex.exe");
            if bin.is_file() {
                return bin;
            }
        }
        PathBuf::from("codex")
    }
}
