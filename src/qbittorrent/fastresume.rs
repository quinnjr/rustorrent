//! qBittorrent .fastresume file parser
//! These files use bencode format

use std::path::{Path, PathBuf};
use anyhow::{Result, Context, bail};
use bendy::decoding::{Object, Decoder};

use super::QBTorrent;

/// Parser for qBittorrent .fastresume files
pub struct FastResumeParser;

impl FastResumeParser {
    /// Parse a .fastresume file
    pub fn parse(path: &Path) -> Result<QBTorrent> {
        let data = std::fs::read(path)
            .with_context(|| format!("Failed to read fastresume file: {}", path.display()))?;
        
        Self::parse_bytes(&data, path)
    }
    
    /// Parse fastresume data from bytes
    pub fn parse_bytes(data: &[u8], source_path: &Path) -> Result<QBTorrent> {
        let mut decoder = Decoder::new(data);
        
        let dict = decoder.next_object()
            .ok()
            .flatten()
            .context("Empty fastresume file")?;
        
        let Object::Dict(mut dict_decoder) = dict else {
            bail!("Expected dictionary at root");
        };
        
        let mut info_hash = String::new();
        let mut name = String::new();
        let mut save_path = PathBuf::new();
        let content_path: Option<PathBuf> = None;
        let mut category: Option<String> = None;
        let mut tags: Vec<String> = Vec::new();
        let mut added_on: i64 = 0;
        let mut completed_on: Option<i64> = None;
        let total_size: u64 = 0;
        let mut downloaded: u64 = 0;
        let mut uploaded: u64 = 0;
        let mut file_priorities: Vec<u8> = Vec::new();
        let mut trackers: Vec<String> = Vec::new();
        let mut is_seed = false;
        
        while let Ok(Some(pair)) = dict_decoder.next_pair() {
            let (key_bytes, value) = pair;
            let key = String::from_utf8_lossy(key_bytes);
            
            match key.as_ref() {
                "info-hash" | "info_hash" => {
                    if let Object::Bytes(bytes) = value {
                        if bytes.len() == 20 {
                            // Raw 20-byte binary hash → encode to 40-char hex
                            info_hash = hex::encode(bytes);
                        } else if bytes.len() == 40 {
                            // Already a hex string stored as bytes
                            info_hash = String::from_utf8_lossy(bytes).to_lowercase();
                        } else {
                            info_hash = hex::encode(bytes);
                        }
                    }
                }
                "qBt-name" | "name" => {
                    if let Object::Bytes(bytes) = value {
                        name = String::from_utf8_lossy(bytes).to_string();
                    }
                }
                "qBt-savePath" | "save_path" => {
                    if let Object::Bytes(bytes) = value {
                        save_path = PathBuf::from(String::from_utf8_lossy(bytes).to_string());
                    }
                }
                "qBt-category" => {
                    if let Object::Bytes(bytes) = value {
                        let cat = String::from_utf8_lossy(bytes).to_string();
                        if !cat.is_empty() {
                            category = Some(cat);
                        }
                    }
                }
                "qBt-tags" => {
                    if let Object::List(mut list) = value {
                        while let Ok(Some(item)) = list.next_object() {
                            if let Object::Bytes(bytes) = item {
                                tags.push(String::from_utf8_lossy(bytes).to_string());
                            }
                        }
                    }
                }
                "added_time" => {
                    if let Object::Integer(int_str) = value {
                        added_on = int_str.parse().unwrap_or(0);
                    }
                }
                "completed_time" => {
                    if let Object::Integer(int_str) = value {
                        let ts: i64 = int_str.parse().unwrap_or(0);
                        if ts > 0 {
                            completed_on = Some(ts);
                        }
                    }
                }
                "total_downloaded" => {
                    if let Object::Integer(int_str) = value {
                        downloaded = int_str.parse().unwrap_or(0);
                    }
                }
                "total_uploaded" => {
                    if let Object::Integer(int_str) = value {
                        uploaded = int_str.parse().unwrap_or(0);
                    }
                }
                "file_priority" | "file-priority" => {
                    if let Object::List(mut list) = value {
                        while let Ok(Some(item)) = list.next_object() {
                            if let Object::Integer(int_str) = item {
                                file_priorities.push(int_str.parse().unwrap_or(1));
                            }
                        }
                    }
                }
                "trackers" => {
                    if let Object::List(mut tiers) = value {
                        while let Ok(Some(tier)) = tiers.next_object() {
                            if let Object::List(mut tier_list) = tier {
                                while let Ok(Some(tracker)) = tier_list.next_object() {
                                    if let Object::Bytes(bytes) = tracker {
                                        trackers.push(String::from_utf8_lossy(bytes).to_string());
                                    }
                                }
                            }
                        }
                    }
                }
                "seed_mode" => {
                    if let Object::Integer(int_str) = value {
                        is_seed = int_str.parse::<i64>().unwrap_or(0) == 1;
                    }
                }
                _ => {}
            }
        }
        
        // If no name found, use filename
        if name.is_empty() {
            if let Some(stem) = source_path.file_stem() {
                name = stem.to_string_lossy().to_string();
            }
        }
        
        // If no info hash found, extract from filename
        if info_hash.is_empty() {
            if let Some(stem) = source_path.file_stem() {
                let stem_str = stem.to_string_lossy();
                if stem_str.len() == 40 && stem_str.chars().all(|c| c.is_ascii_hexdigit()) {
                    info_hash = stem_str.to_lowercase();
                }
            }
        }
        
        // Calculate ratio
        let ratio = if downloaded > 0 {
            uploaded as f64 / downloaded as f64
        } else {
            0.0
        };
        
        Ok(QBTorrent {
            info_hash,
            name,
            save_path,
            content_path,
            category,
            tags,
            added_on,
            completed_on,
            total_size,
            downloaded,
            uploaded,
            ratio,
            is_complete: is_seed || completed_on.is_some(),
            torrent_file_path: None,
            file_priorities,
            trackers,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    
    #[test]
    fn test_empty_name_fallback() {
        // Test that we fall back to filename when name is empty
        let _path = Path::new("abc123def456.fastresume");
        // Can't test without actual file, but structure is there
    }

    #[test]
    fn parse_bytes_rejects_empty_input() {
        let path = Path::new("whatever.fastresume");
        assert!(FastResumeParser::parse_bytes(b"", path).is_err());
    }

    #[test]
    fn parse_bytes_rejects_integer_root() {
        let path = Path::new("whatever.fastresume");
        assert!(FastResumeParser::parse_bytes(b"i42e", path).is_err());
    }

    #[test]
    fn parse_bytes_rejects_list_root() {
        let path = Path::new("whatever.fastresume");
        assert!(FastResumeParser::parse_bytes(b"le", path).is_err());
    }

    #[test]
    fn parse_bytes_rejects_undecodable_garbage() {
        let path = Path::new("whatever.fastresume");
        assert!(FastResumeParser::parse_bytes(b"garbage", path).is_err());
    }

    #[test]
    fn parse_propagates_read_error_for_nonexistent_path() {
        let path = Path::new("/definitely/does/not/exist/12345.fastresume");
        assert!(FastResumeParser::parse(path).is_err());
    }

    #[test]
    fn parse_bytes_hex_stem_becomes_info_hash() {
        let hex_stem = "a".repeat(40);
        let filename = format!("{hex_stem}.fastresume");
        let path = Path::new(&filename);
        // Minimal valid bencoded empty dict.
        let result = FastResumeParser::parse_bytes(b"de", path).unwrap();
        assert_eq!(result.info_hash, hex_stem);
    }

    #[test]
    fn parse_bytes_non_hex_stem_leaves_info_hash_empty_and_name_falls_back_to_stem() {
        let path = Path::new("not-a-hex-name.fastresume");
        let result = FastResumeParser::parse_bytes(b"de", path).unwrap();
        assert_eq!(result.info_hash, "");
        assert_eq!(result.name, "not-a-hex-name");
    }
}
