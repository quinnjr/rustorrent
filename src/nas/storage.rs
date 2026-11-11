//! Storage location types and management

use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};
use anyhow::{Result, Context};

/// Type of storage
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StorageType {
    /// Local disk storage
    #[default]
    Local,
    /// SMB/CIFS (Windows file sharing)
    Smb,
    /// NFS (Network File System)
    Nfs,
    /// WebDAV
    WebDav,
}

impl std::fmt::Display for StorageType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local => write!(f, "Local"),
            Self::Smb => write!(f, "SMB/CIFS"),
            Self::Nfs => write!(f, "NFS"),
            Self::WebDav => write!(f, "WebDAV"),
        }
    }
}

/// A storage location for saving torrents
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageLocation {
    /// Unique identifier
    pub id: String,
    /// Display name
    pub name: String,
    /// Storage type
    pub storage_type: StorageType,
    /// Base path for this location
    pub path: PathBuf,
    /// Available space in bytes
    pub available_space: Option<u64>,
    /// Total space in bytes
    pub total_space: Option<u64>,
    /// Is currently accessible
    pub is_available: bool,
    /// Last checked timestamp
    pub last_checked: Option<i64>,
}

impl StorageLocation {
    /// Create a new storage location
    pub fn new(name: impl Into<String>, path: impl Into<PathBuf>, storage_type: StorageType) -> Self {
        Self {
            id: uuid_simple(),
            name: name.into(),
            storage_type,
            path: path.into(),
            available_space: None,
            total_space: None,
            is_available: false,
            last_checked: None,
        }
    }
    
    /// Create a local storage location
    pub fn local(name: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self::new(name, path, StorageType::Local)
    }
    
    /// Check if the storage is available and update stats
    pub fn check_availability(&mut self) -> bool {
        self.last_checked = Some(chrono::Utc::now().timestamp());
        
        if !self.path.exists() {
            self.is_available = false;
            return false;
        }
        
        // Try to get disk space info
        if let Ok(space) = get_disk_space(&self.path) {
            self.available_space = Some(space.available);
            self.total_space = Some(space.total);
            self.is_available = true;
        } else {
            self.is_available = self.path.is_dir();
        }
        
        self.is_available
    }
    
    /// Get usage percentage
    pub fn usage_percent(&self) -> Option<f64> {
        match (self.available_space, self.total_space) {
            (Some(available), Some(total)) if total > 0 => {
                Some(100.0 * (1.0 - (available as f64 / total as f64)))
            }
            _ => None,
        }
    }
    
    /// Check if there's enough space for a download
    pub fn has_space_for(&self, bytes: u64) -> bool {
        self.available_space.is_none_or(|available| available > bytes)
    }
    
    /// Get a subdirectory path
    pub fn subdir(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
    
    /// Create directory structure if needed
    pub fn ensure_dir(&self, subpath: &Path) -> Result<PathBuf> {
        let full_path = self.path.join(subpath);
        std::fs::create_dir_all(&full_path)
            .with_context(|| format!("Failed to create directory: {}", full_path.display()))?;
        Ok(full_path)
    }
}

/// Disk space information
#[derive(Debug)]
pub struct DiskSpace {
    pub total: u64,
    pub available: u64,
    pub used: u64,
}

/// Get disk space for a path
pub fn get_disk_space(path: &Path) -> Result<DiskSpace> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::mem::MaybeUninit;
        
        let path_str = path.to_string_lossy();
        let c_path = CString::new(path_str.as_ref())
            .context("Invalid path")?;
        
        unsafe {
            let mut stat: MaybeUninit<libc::statvfs> = MaybeUninit::uninit();
            if libc::statvfs(c_path.as_ptr(), stat.as_mut_ptr()) == 0 {
                let stat = stat.assume_init();
                let block_size = stat.f_frsize;
                let total = stat.f_blocks * block_size;
                let available = stat.f_bavail * block_size;
                let used = total - (stat.f_bfree * block_size);
                
                return Ok(DiskSpace { total, available, used });
            }
        }
        
        anyhow::bail!("Failed to get disk space")
    }
    
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        
        let path_wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        
        let mut free_bytes_available: u64 = 0;
        let mut total_bytes: u64 = 0;
        let mut total_free_bytes: u64 = 0;
        
        unsafe {
            if windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                windows::core::PCWSTR::from_raw(path_wide.as_ptr()),
                Some(&mut free_bytes_available as *mut _),
                Some(&mut total_bytes as *mut _),
                Some(&mut total_free_bytes as *mut _),
            ).is_ok() {
                return Ok(DiskSpace {
                    total: total_bytes,
                    available: free_bytes_available,
                    used: total_bytes - total_free_bytes,
                });
            }
        }
        
        anyhow::bail!("Failed to get disk space")
    }
    
    #[cfg(not(any(unix, windows)))]
    {
        anyhow::bail!("Disk space check not supported on this platform")
    }
}

/// Generate a simple UUID
fn uuid_simple() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        rng.r#gen::<u32>(),
        rng.r#gen::<u16>(),
        rng.r#gen::<u16>(),
        rng.r#gen::<u16>(),
        rng.r#gen::<u64>() & 0xffffffffffff
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    
    mod storage_type {
        use super::*;
        
        #[test]
        fn test_storage_type_default() {
            let storage_type = StorageType::default();
            assert_eq!(storage_type, StorageType::Local);
        }
        
        #[test]
        fn test_storage_type_display() {
            assert_eq!(format!("{}", StorageType::Local), "Local");
            assert_eq!(format!("{}", StorageType::Smb), "SMB/CIFS");
            assert_eq!(format!("{}", StorageType::Nfs), "NFS");
            assert_eq!(format!("{}", StorageType::WebDav), "WebDAV");
        }
        
        #[test]
        fn test_storage_type_equality() {
            assert_eq!(StorageType::Local, StorageType::Local);
            assert_eq!(StorageType::Smb, StorageType::Smb);
            assert_ne!(StorageType::Local, StorageType::Smb);
        }
        
        #[test]
        fn test_storage_type_serialization() {
            let types = vec![
                StorageType::Local,
                StorageType::Smb,
                StorageType::Nfs,
                StorageType::WebDav,
            ];
            
            for storage_type in types {
                let json = serde_json::to_string(&storage_type).unwrap();
                let deserialized: StorageType = serde_json::from_str(&json).unwrap();
                assert_eq!(storage_type, deserialized);
            }
        }
    }
    
    mod storage_location {
        use super::*;
        
        #[test]
        fn test_storage_location_new() {
            let location = StorageLocation::new("Test Storage", "/test/path", StorageType::Local);
            
            assert_eq!(location.name, "Test Storage");
            assert_eq!(location.path, PathBuf::from("/test/path"));
            assert_eq!(location.storage_type, StorageType::Local);
            assert!(!location.is_available);
            assert!(location.available_space.is_none());
            assert!(location.total_space.is_none());
        }
        
        #[test]
        fn test_storage_location_local() {
            let location = StorageLocation::local("Local Storage", "/home/user/downloads");
            
            assert_eq!(location.storage_type, StorageType::Local);
            assert_eq!(location.name, "Local Storage");
        }
        
        #[test]
        fn test_storage_location_unique_id() {
            let loc1 = StorageLocation::local("Storage 1", "/path1");
            let loc2 = StorageLocation::local("Storage 2", "/path2");
            
            // IDs should be unique
            assert_ne!(loc1.id, loc2.id);
        }
        
        #[test]
        fn test_check_availability_nonexistent() {
            let mut location = StorageLocation::local("Test", "/nonexistent/path/12345");
            
            let available = location.check_availability();
            
            assert!(!available);
            assert!(!location.is_available);
            assert!(location.last_checked.is_some());
        }
        
        #[test]
        fn test_check_availability_existing() {
            let temp_dir = TempDir::new().unwrap();
            let mut location = StorageLocation::local("Test", temp_dir.path());
            
            let available = location.check_availability();
            
            assert!(available);
            assert!(location.is_available);
            assert!(location.last_checked.is_some());
        }
        
        #[test]
        fn test_usage_percent_none() {
            let location = StorageLocation::local("Test", "/test");
            
            assert!(location.usage_percent().is_none());
        }
        
        #[test]
        fn test_usage_percent_calculation() {
            let mut location = StorageLocation::local("Test", "/test");
            location.total_space = Some(100);
            location.available_space = Some(25);
            
            let usage = location.usage_percent().unwrap();
            assert!((usage - 75.0).abs() < 0.001);
        }
        
        #[test]
        fn test_usage_percent_full() {
            let mut location = StorageLocation::local("Test", "/test");
            location.total_space = Some(1000);
            location.available_space = Some(0);
            
            let usage = location.usage_percent().unwrap();
            assert!((usage - 100.0).abs() < 0.001);
        }
        
        #[test]
        fn test_usage_percent_empty() {
            let mut location = StorageLocation::local("Test", "/test");
            location.total_space = Some(1000);
            location.available_space = Some(1000);
            
            let usage = location.usage_percent().unwrap();
            assert!((usage - 0.0).abs() < 0.001);
        }
        
        #[test]
        fn test_usage_percent_zero_total() {
            let mut location = StorageLocation::local("Test", "/test");
            location.total_space = Some(0);
            location.available_space = Some(0);
            
            // Should not panic, returns None for zero total
            assert!(location.usage_percent().is_none());
        }
        
        #[test]
        fn test_has_space_for_unknown() {
            let location = StorageLocation::local("Test", "/test");
            
            // When space is unknown, assume we have space
            assert!(location.has_space_for(1024 * 1024 * 1024));
        }
        
        #[test]
        fn test_has_space_for_sufficient() {
            let mut location = StorageLocation::local("Test", "/test");
            location.available_space = Some(1024 * 1024 * 1024); // 1 GB
            
            assert!(location.has_space_for(512 * 1024 * 1024)); // 512 MB
        }
        
        #[test]
        fn test_has_space_for_insufficient() {
            let mut location = StorageLocation::local("Test", "/test");
            location.available_space = Some(100 * 1024 * 1024); // 100 MB
            
            assert!(!location.has_space_for(200 * 1024 * 1024)); // 200 MB
        }
        
        #[test]
        fn test_subdir() {
            let location = StorageLocation::local("Test", "/downloads");
            
            let subdir = location.subdir("movies");
            assert_eq!(subdir, PathBuf::from("/downloads/movies"));
        }
        
        #[test]
        fn test_subdir_nested() {
            let location = StorageLocation::local("Test", "/downloads");
            
            let subdir = location.subdir("movies/2024/action");
            assert_eq!(subdir, PathBuf::from("/downloads/movies/2024/action"));
        }
        
        #[test]
        fn test_ensure_dir() {
            let temp_dir = TempDir::new().unwrap();
            let location = StorageLocation::local("Test", temp_dir.path());
            
            let result = location.ensure_dir(Path::new("subdir/nested"));
            
            assert!(result.is_ok());
            let created_path = result.unwrap();
            assert!(created_path.exists());
            assert!(created_path.is_dir());
        }
        
        #[test]
        fn test_ensure_dir_already_exists() {
            let temp_dir = TempDir::new().unwrap();
            let location = StorageLocation::local("Test", temp_dir.path());

            // Create twice - should not fail
            location.ensure_dir(Path::new("existing")).unwrap();
            let result = location.ensure_dir(Path::new("existing"));

            assert!(result.is_ok());
        }

        #[test]
        fn test_ensure_dir_blocked_by_regular_file() {
            let temp_dir = TempDir::new().unwrap();
            let location = StorageLocation::local("Test", temp_dir.path());

            // Create a regular file where a directory component is expected.
            std::fs::write(temp_dir.path().join("blocker"), b"not a directory").unwrap();

            let result = location.ensure_dir(Path::new("blocker/nested"));

            assert!(result.is_err());
        }
        
        #[test]
        fn test_storage_location_serialization() {
            let mut location = StorageLocation::new(
                "Test Storage",
                "/test/path",
                StorageType::Smb
            );
            location.is_available = true;
            location.available_space = Some(1024);
            location.total_space = Some(2048);
            
            let json = serde_json::to_string(&location).unwrap();
            let deserialized: StorageLocation = serde_json::from_str(&json).unwrap();
            
            assert_eq!(location.id, deserialized.id);
            assert_eq!(location.name, deserialized.name);
            assert_eq!(location.storage_type, deserialized.storage_type);
            assert_eq!(location.available_space, deserialized.available_space);
        }
    }
    
    mod disk_space {
        use super::*;
        
        #[test]
        fn test_get_disk_space_existing_path() {
            let temp_dir = TempDir::new().unwrap();
            let result = get_disk_space(temp_dir.path());
            
            // Should succeed for existing path
            assert!(result.is_ok());
            
            let space = result.unwrap();
            assert!(space.total > 0);
            assert!(space.available <= space.total);
        }
        
        #[test]
        fn test_get_disk_space_nonexistent() {
            let result = get_disk_space(Path::new("/definitely/does/not/exist/12345"));
            
            // Should fail for non-existent path
            assert!(result.is_err());
        }
        
        #[test]
        #[cfg(unix)]
        fn test_get_disk_space_interior_nul_byte() {
            use std::os::unix::ffi::OsStrExt;
            let bad_path = std::ffi::OsStr::from_bytes(b"/tmp/has\0nul");
            let result = get_disk_space(Path::new(bad_path));

            assert!(result.is_err());
        }

        #[test]
        fn test_disk_space_struct() {
            let space = DiskSpace {
                total: 1000,
                available: 300,
                used: 700,
            };
            
            assert_eq!(space.total, 1000);
            assert_eq!(space.available, 300);
            assert_eq!(space.used, 700);
        }
    }
    
    mod uuid {
        use super::*;
        
        #[test]
        fn test_uuid_format() {
            let id = uuid_simple();
            
            // Should have correct format: 8-4-4-4-12
            let parts: Vec<&str> = id.split('-').collect();
            assert_eq!(parts.len(), 5);
            assert_eq!(parts[0].len(), 8);
            assert_eq!(parts[1].len(), 4);
            assert_eq!(parts[2].len(), 4);
            assert_eq!(parts[3].len(), 4);
            assert_eq!(parts[4].len(), 12);
        }
        
        #[test]
        fn test_uuid_uniqueness() {
            let ids: Vec<String> = (0..100).map(|_| uuid_simple()).collect();
            
            // All IDs should be unique
            let unique: std::collections::HashSet<_> = ids.iter().collect();
            assert_eq!(unique.len(), ids.len());
        }
        
        #[test]
        fn test_uuid_hex_chars_only() {
            let id = uuid_simple();
            
            for c in id.chars() {
                assert!(c.is_ascii_hexdigit() || c == '-');
            }
        }
    }
}
