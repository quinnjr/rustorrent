//! NAS connection management

use std::path::PathBuf;
use std::process::Command;
use anyhow::{Result, Context, bail};
use serde::{Deserialize, Serialize};

use super::{NasConfig, StorageType};

/// Connection status
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[derive(Default)]
pub enum NasStatus {
    /// Not connected
    #[default]
    Disconnected,
    /// Attempting to connect
    Connecting,
    /// Connected and ready
    Connected,
    /// Connection failed
    Error,
    /// Mount point exists but not verified
    Unknown,
}


impl std::fmt::Display for NasStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disconnected => write!(f, "Disconnected"),
            Self::Connecting => write!(f, "Connecting..."),
            Self::Connected => write!(f, "Connected"),
            Self::Error => write!(f, "Error"),
            Self::Unknown => write!(f, "Unknown"),
        }
    }
}

/// Connection configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionConfig {
    /// Connection timeout in seconds
    pub timeout: u32,
    /// Retry attempts
    pub retry_count: u32,
    /// Retry delay in seconds
    pub retry_delay: u32,
    /// Use kerberos authentication (SMB)
    pub use_kerberos: bool,
    /// SMB version to use
    pub smb_version: Option<String>,
    /// Additional mount options
    pub mount_options: Vec<String>,
}

impl Default for ConnectionConfig {
    fn default() -> Self {
        Self {
            timeout: 30,
            retry_count: 3,
            retry_delay: 5,
            use_kerberos: false,
            smb_version: None,
            mount_options: Vec::new(),
        }
    }
}

/// NAS connection handler
pub struct NasConnection {
    pub config: NasConfig,
    pub status: NasStatus,
    pub connection_config: ConnectionConfig,
    pub error_message: Option<String>,
}

impl NasConnection {
    /// Create a new NAS connection
    pub fn new(config: NasConfig) -> Self {
        Self {
            config,
            status: NasStatus::Disconnected,
            connection_config: ConnectionConfig::default(),
            error_message: None,
        }
    }
    
    /// Check if the mount point is accessible
    pub fn check_accessibility(&mut self) -> bool {
        let path = &self.config.mount_point;
        
        if !path.exists() {
            self.status = NasStatus::Disconnected;
            return false;
        }
        
        // Try to list directory to verify access
        match std::fs::read_dir(path) {
            Ok(_) => {
                self.status = NasStatus::Connected;
                self.error_message = None;
                true
            }
            Err(e) => {
                self.status = NasStatus::Error;
                self.error_message = Some(format!("Cannot access mount point: {}", e));
                false
            }
        }
    }
    
    /// Mount the NAS share (Unix)
    #[cfg(unix)]
    pub fn mount(&mut self) -> Result<()> {
        self.status = NasStatus::Connecting;
        
        // Ensure mount point exists
        if !self.config.mount_point.exists() {
            std::fs::create_dir_all(&self.config.mount_point)
                .context("Failed to create mount point")?;
        }
        
        let result = match self.config.storage_type {
            StorageType::Smb => self.mount_smb(),
            StorageType::Nfs => self.mount_nfs(),
            StorageType::Local => {
                self.status = NasStatus::Connected;
                return Ok(());
            }
            StorageType::WebDav => self.mount_webdav(),
        };
        
        match result {
            Ok(_) => {
                self.status = NasStatus::Connected;
                self.error_message = None;
                Ok(())
            }
            Err(e) => {
                self.status = NasStatus::Error;
                self.error_message = Some(e.to_string());
                Err(e)
            }
        }
    }
    
    /// Mount SMB share
    #[cfg(unix)]
    fn mount_smb(&self) -> Result<()> {
        let mut cmd = Command::new("mount");
        
        #[cfg(target_os = "linux")]
        {
            cmd.arg("-t").arg("cifs");
        }
        
        #[cfg(target_os = "macos")]
        {
            cmd.arg("-t").arg("smbfs");
        }
        
        let unc_path = format!("//{}/{}", self.config.host, self.config.share);
        cmd.arg(&unc_path);
        cmd.arg(&self.config.mount_point);
        
        // Build options
        let mut options = Vec::new();
        
        if let Some(ref user) = self.config.username {
            options.push(format!("username={}", user));
        }
        
        if let Some(ref pass) = self.config.password {
            options.push(format!("password={}", pass));
        }
        
        if let Some(ref smb_ver) = self.connection_config.smb_version {
            options.push(format!("vers={}", smb_ver));
        }
        
        for opt in &self.connection_config.mount_options {
            options.push(opt.clone());
        }
        
        if !options.is_empty() {
            cmd.arg("-o").arg(options.join(","));
        }
        
        let output = cmd.output().context("Failed to execute mount command")?;
        
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("Mount failed: {}", stderr);
        }
        
        Ok(())
    }
    
    /// Mount NFS share
    #[cfg(unix)]
    fn mount_nfs(&self) -> Result<()> {
        let mut cmd = Command::new("mount");
        cmd.arg("-t").arg("nfs");
        
        let nfs_path = format!("{}:{}", self.config.host, self.config.share);
        cmd.arg(&nfs_path);
        cmd.arg(&self.config.mount_point);
        
        if !self.connection_config.mount_options.is_empty() {
            cmd.arg("-o").arg(self.connection_config.mount_options.join(","));
        }
        
        let output = cmd.output().context("Failed to execute mount command")?;
        
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("NFS mount failed: {}", stderr);
        }
        
        Ok(())
    }
    
    /// Mount WebDAV share
    #[cfg(unix)]
    fn mount_webdav(&self) -> Result<()> {
        let mut cmd = Command::new("mount");
        
        #[cfg(target_os = "linux")]
        {
            cmd.arg("-t").arg("davfs");
        }
        
        let url = format!("https://{}/{}", self.config.host, self.config.share);
        cmd.arg(&url);
        cmd.arg(&self.config.mount_point);
        
        let output = cmd.output().context("Failed to execute mount command")?;
        
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("WebDAV mount failed: {}", stderr);
        }
        
        Ok(())
    }
    
    /// Unmount the NAS share
    #[cfg(unix)]
    pub fn unmount(&mut self) -> Result<()> {
        if self.config.storage_type == StorageType::Local {
            return Ok(());
        }
        
        let output = Command::new("umount")
            .arg(&self.config.mount_point)
            .output()
            .context("Failed to execute umount command")?;
        
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("Unmount failed: {}", stderr);
        }
        
        self.status = NasStatus::Disconnected;
        Ok(())
    }
    
    /// Windows mount implementation
    #[cfg(windows)]
    pub fn mount(&mut self) -> Result<()> {
        self.status = NasStatus::Connecting;
        
        if self.config.storage_type == StorageType::Local {
            self.status = NasStatus::Connected;
            return Ok(());
        }
        
        let unc_path = format!("\\\\{}\\{}", self.config.host, self.config.share);
        
        let mut cmd = Command::new("net");
        cmd.arg("use")
            .arg(&self.config.mount_point)
            .arg(&unc_path);
        
        if let Some(ref user) = self.config.username {
            cmd.arg(format!("/user:{}", user));
        }
        
        if let Some(ref pass) = self.config.password {
            cmd.arg(pass);
        }
        
        let output = cmd.output().context("Failed to execute net use command")?;
        
        if output.status.success() {
            self.status = NasStatus::Connected;
            self.error_message = None;
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            self.status = NasStatus::Error;
            self.error_message = Some(stderr.to_string());
            bail!("Failed to map network drive: {}", stderr)
        }
    }
    
    #[cfg(windows)]
    pub fn unmount(&mut self) -> Result<()> {
        if self.config.storage_type == StorageType::Local {
            return Ok(());
        }
        
        let output = Command::new("net")
            .arg("use")
            .arg(&self.config.mount_point)
            .arg("/delete")
            .output()
            .context("Failed to execute net use command")?;
        
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("Failed to disconnect network drive: {}", stderr);
        }
        
        self.status = NasStatus::Disconnected;
        Ok(())
    }
    
    /// Test connection without mounting
    pub fn test_connection(&self) -> Result<()> {
        match self.config.storage_type {
            StorageType::Local => {
                if self.config.mount_point.exists() {
                    Ok(())
                } else {
                    bail!("Local path does not exist")
                }
            }
            StorageType::Smb | StorageType::Nfs | StorageType::WebDav => {
                // Try to ping the host
                let output = Command::new("ping")
                    .arg("-c").arg("1")
                    .arg("-W").arg("3")
                    .arg(&self.config.host)
                    .output()
                    .context("Failed to ping host")?;
                
                if output.status.success() {
                    Ok(())
                } else {
                    bail!("Host {} is not reachable", self.config.host)
                }
            }
        }
    }
    
    /// Get the full path to save downloads
    pub fn save_path(&self) -> PathBuf {
        self.config.full_save_path()
    }
    
    /// Check if storage is ready for downloads
    pub fn is_ready(&self) -> bool {
        self.status == NasStatus::Connected &&
            self.config.mount_point.exists() &&
            self.config.mount_point.is_dir()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn local_config(mount_point: PathBuf) -> NasConfig {
        NasConfig {
            name: "Test NAS".to_string(),
            storage_type: StorageType::Local,
            host: String::new(),
            share: String::new(),
            username: None,
            password: None,
            mount_point,
            auto_mount: false,
            default_save_path: PathBuf::from("Downloads"),
        }
    }

    #[test]
    fn test_check_accessibility_nonexistent_mount_point() {
        let mut conn = NasConnection::new(local_config(PathBuf::from(
            "/definitely/does/not/exist/12345",
        )));

        assert!(!conn.check_accessibility());
        assert_eq!(conn.status, NasStatus::Disconnected);
        assert!(!conn.is_ready());
    }

    #[test]
    fn test_check_accessibility_regular_file_as_mount_point() {
        let temp_dir = TempDir::new().unwrap();
        let file_path = temp_dir.path().join("not_a_dir");
        std::fs::write(&file_path, b"hello").unwrap();

        let mut conn = NasConnection::new(local_config(file_path));

        assert!(!conn.check_accessibility());
        assert_eq!(conn.status, NasStatus::Error);
        assert!(conn.error_message.is_some());
        assert!(!conn.is_ready());
    }

    #[test]
    fn test_check_accessibility_real_directory() {
        let temp_dir = TempDir::new().unwrap();
        let mut conn = NasConnection::new(local_config(temp_dir.path().to_path_buf()));

        assert!(conn.check_accessibility());
        assert_eq!(conn.status, NasStatus::Connected);
        assert!(conn.is_ready());
    }

    #[test]
    fn test_test_connection_local_fails_when_missing_succeeds_when_present() {
        let missing = NasConnection::new(local_config(PathBuf::from(
            "/definitely/does/not/exist/98765",
        )));
        assert!(missing.test_connection().is_err());

        let temp_dir = TempDir::new().unwrap();
        let present = NasConnection::new(local_config(temp_dir.path().to_path_buf()));
        assert!(present.test_connection().is_ok());
    }
}
