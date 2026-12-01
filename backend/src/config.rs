use std::{net::SocketAddr, path::PathBuf};

use anyhow::{Result, ensure};
use clap::{Parser, ValueEnum};
use serde::Serialize;
use url::Url;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum LogFormat {
    #[default]
    Json,
    Pretty,
    Compact,
}

#[derive(Clone, Debug, Parser)]
pub struct Config {
    #[arg(long, env = "BINBIN_DATA_DIR", default_value = "/data", global = true)]
    pub data_dir: PathBuf,
    #[arg(
        long,
        env = "BINBIN_BIND",
        default_value = "0.0.0.0:8080",
        global = true
    )]
    pub bind: SocketAddr,
    #[arg(
        long,
        env = "BINBIN_PUBLIC_URL",
        default_value = "http://localhost:8080",
        global = true
    )]
    pub public_url: Url,
    #[arg(
        long,
        env = "BINBIN_STATIC_DIR",
        default_value = "/app/frontend",
        global = true
    )]
    pub static_dir: PathBuf,
    #[arg(long, env = "BINBIN_MAX_FILE_BYTES", default_value_t = 1 << 30, global = true)]
    pub max_file_bytes: u64,
    #[arg(
        long,
        env = "BINBIN_MAX_ENTRIES",
        default_value_t = 1000,
        global = true
    )]
    pub max_entries: usize,
    #[arg(long, env = "BINBIN_MAX_PASTE_BYTES", default_value_t = 1 << 20, global = true)]
    pub max_paste_bytes: usize,
    #[arg(
        long,
        env = "BINBIN_LOG_FORMAT",
        value_enum,
        default_value_t = LogFormat::Json,
        global = true
    )]
    pub log_format: LogFormat,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub max_file_bytes: u64,
    pub max_entries: usize,
    pub max_paste_bytes: usize,
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            matches!(self.public_url.scheme(), "http" | "https")
                && self.public_url.host().is_some()
                && self.public_url.username().is_empty()
                && self.public_url.password().is_none()
                && self.public_url.path() == "/"
                && self.public_url.query().is_none()
                && self.public_url.fragment().is_none(),
            "BINBIN_PUBLIC_URL must be an HTTP(S) origin"
        );
        ensure!(
            (1..=4_000_000_000).contains(&self.max_file_bytes),
            "BINBIN_MAX_FILE_BYTES must be between 1 and 4000000000"
        );
        ensure!(
            (1..=10_000).contains(&self.max_entries),
            "BINBIN_MAX_ENTRIES must be between 1 and 10000"
        );
        ensure!(
            (1..=16_777_216).contains(&self.max_paste_bytes),
            "BINBIN_MAX_PASTE_BYTES must be between 1 and 16777216"
        );
        Ok(())
    }

    pub fn limits(&self) -> Limits {
        Limits {
            max_file_bytes: self.max_file_bytes,
            max_entries: self.max_entries,
            max_paste_bytes: self.max_paste_bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_config() -> Config {
        Config {
            data_dir: PathBuf::from("/tmp/binbin"),
            bind: "127.0.0.1:8080".parse().unwrap(),
            public_url: "https://binbin.example".parse().unwrap(),
            static_dir: PathBuf::from("/tmp/static"),
            max_file_bytes: 1 << 20,
            max_entries: 100,
            max_paste_bytes: 1024,
            log_format: LogFormat::Json,
        }
    }

    #[test]
    fn validates_public_url_origin_and_limits() {
        assert!(sample_config().validate().is_ok());

        for bad_url in [
            "ftp://binbin.example",
            "https://user@binbin.example",
            "https://user:pass@binbin.example",
            "https://binbin.example/subpath",
            "https://binbin.example/?a=1",
            "https://binbin.example/#frag",
        ] {
            let mut config = sample_config();
            config.public_url = bad_url.parse().unwrap();
            assert!(config.validate().is_err(), "expected error for {bad_url}");
        }

        let mut config = sample_config();
        config.max_file_bytes = 0;
        assert!(config.validate().is_err());
        config.max_file_bytes = 4_000_000_001;
        assert!(config.validate().is_err());
        config.max_file_bytes = 4_000_000_000;
        assert!(config.validate().is_ok());

        config.max_entries = 0;
        assert!(config.validate().is_err());
        config.max_entries = 10_001;
        assert!(config.validate().is_err());
        config.max_entries = 10_000;
        assert!(config.validate().is_ok());

        config.max_paste_bytes = 0;
        assert!(config.validate().is_err());
        config.max_paste_bytes = 16_777_217;
        assert!(config.validate().is_err());
        config.max_paste_bytes = 16_777_216;
        assert!(config.validate().is_ok());
    }
}
