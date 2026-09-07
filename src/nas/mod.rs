//! NAS connectivity and storage management module
//! Supports SMB/CIFS, NFS, and network paths

mod storage;
mod connection;

pub use storage::StorageType;

use std::path::PathBuf;
use serde::{Deserialize, Serialize};

/// Configuration for a NAS storage target
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NasConfig {
    /// Display name
    pub name: String,
    /// Storage type
    pub storage_type: StorageType,
    /// Host address or IP
    pub host: String,
    /// Share name (for SMB) or export path (for NFS)
    pub share: String,
    /// Username (optional)
    pub username: Option<String>,
    /// Password (stored encrypted in config)
    #[serde(skip_serializing)]
    pub password: Option<String>,
    /// Mount point / local path
    pub mount_point: PathBuf,
    /// Auto-mount on startup
    pub auto_mount: bool,
    /// Default save directory on NAS
    pub default_save_path: PathBuf,
}

impl Default for NasConfig {
    fn default() -> Self {
        Self {
            name: "NAS Storage".to_string(),
            storage_type: StorageType::Smb,
            host: String::new(),
            share: String::new(),
            username: None,
            password: None,
            mount_point: PathBuf::new(),
            auto_mount: false,
            default_save_path: PathBuf::from("Downloads"),
        }
    }
}

impl NasConfig {
    /// Get the full UNC/network path
    pub fn network_path(&self) -> String {
        match self.storage_type {
            StorageType::Smb => format!("//{}/{}", self.host, self.share),
            StorageType::Nfs => format!("{}:{}", self.host, self.share),
            StorageType::Local => self.mount_point.display().to_string(),
            StorageType::WebDav => format!("https://{}/{}", self.host, self.share),
        }
    }
    
    /// Get the full save path
    pub fn full_save_path(&self) -> PathBuf {
        self.mount_point.join(&self.default_save_path)
    }
    
    /// Validate the configuration
    pub fn validate(&self) -> Result<(), String> {
        if self.name.is_empty() {
            return Err("Name cannot be empty".to_string());
        }
        
        if self.storage_type != StorageType::Local {
            if self.host.is_empty() {
                return Err("Host address is required".to_string());
            }
            if self.share.is_empty() {
                return Err("Share name is required".to_string());
            }
        }
        
        if self.mount_point.as_os_str().is_empty() {
            return Err("Mount point is required".to_string());
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_remote_config() -> NasConfig {
        NasConfig {
            name: "My NAS".to_string(),
            storage_type: StorageType::Smb,
            host: "192.168.1.10".to_string(),
            share: "downloads".to_string(),
            username: None,
            password: None,
            mount_point: PathBuf::from("/mnt/nas"),
            auto_mount: false,
            default_save_path: PathBuf::from("Downloads"),
        }
    }

    #[test]
    fn validate_rejects_empty_name() {
        let config = NasConfig {
            name: String::new(),
            ..valid_remote_config()
        };
        assert_eq!(config.validate(), Err("Name cannot be empty".to_string()));
    }

    #[test]
    fn validate_rejects_empty_host_for_non_local() {
        let config = NasConfig {
            host: String::new(),
            ..valid_remote_config()
        };
        assert_eq!(
            config.validate(),
            Err("Host address is required".to_string())
        );
    }

    #[test]
    fn validate_rejects_empty_share_for_non_local() {
        let config = NasConfig {
            share: String::new(),
            ..valid_remote_config()
        };
        assert_eq!(
            config.validate(),
            Err("Share name is required".to_string())
        );
    }

    #[test]
    fn validate_rejects_empty_mount_point() {
        let config = NasConfig {
            mount_point: PathBuf::new(),
            ..valid_remote_config()
        };
        assert_eq!(
            config.validate(),
            Err("Mount point is required".to_string())
        );
    }

    #[test]
    fn validate_local_storage_type_ok_with_empty_host_and_share() {
        let config = NasConfig {
            storage_type: StorageType::Local,
            host: String::new(),
            share: String::new(),
            mount_point: PathBuf::from("/mnt/local"),
            ..valid_remote_config()
        };
        assert!(config.validate().is_ok());
    }
}
